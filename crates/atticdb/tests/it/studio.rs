use crate::support::{
    atticdb, chmod, cwd, data_dir, files, hook, kill_holder, private_file, seed, slow_store, text,
    wait_for, Dir, Holders, Mcp, Process, Via, TOKEN_A, TOKEN_B,
};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const CSP: &str = concat!(
    "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; ",
    "connect-src 'self'; worker-src 'none'; base-uri 'none'; form-action 'none'; ",
    "frame-ancestors 'none'"
);

/// A turn written after the page loaded, so a forget pinned to the page leaves it.
const LATE: &str = "written after the page loaded";

/// On every reply, errors included.
const HEADERS: [(&str, &str); 6] = [
    ("Connection", "close"),
    ("Content-Security-Policy", CSP),
    ("X-Content-Type-Options", "nosniff"),
    ("Referrer-Policy", "no-referrer"),
    ("Cache-Control", "no-store"),
    ("Cross-Origin-Resource-Policy", "same-origin"),
];

/// A reply off the wire.
struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    /// Parses 1 reply and checks the headers every reply carries.
    fn parse(case: &str, wire: &str) -> Self {
        let (head, body) =
            wire.split_once("\r\n\r\n").unwrap_or_else(|| panic!("{case}: {wire:?}"));
        let status = head.get(9..12).and_then(|code| code.parse().ok());
        let status = status.unwrap_or_else(|| panic!("{case}: {head}"));
        let reply = Self { status, head: head.into(), body: body.into() };
        for (name, value) in HEADERS {
            assert_eq!(reply.header(name), Some(value), "{case}: {name}");
        }
        assert_eq!(wire.matches("HTTP/1.1 ").count(), 1, "{case}: 1 reply per connection");
        reply
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("not JSON: {}", self.body))
    }
}

/// A running `atticdb studio`, killed on drop.
struct Studio {
    process: Process,
    port: u16,
    secret: String,
    /// Every reply, as it came off the wire.
    wires: Mutex<Vec<String>>,
}

impl Studio {
    /// Runs `atticdb studio` and waits for its link.
    fn start(home: &Path, args: &[&str], env: &[(&str, &OsStr)]) -> Self {
        let mut process = Process::start(&mut command(home, args, env));
        let deadline = Instant::now() + Duration::from_secs(60);
        let link = loop {
            let out = process.stdout();
            if let Some(link) = out.lines().find_map(|line| line.strip_prefix("atticdb studio: ")) {
                break link.to_owned();
            }
            let exited = process.child.try_wait().unwrap();
            assert!(exited.is_none() && Instant::now() < deadline, "no link: {}", process.stderr());
            std::thread::sleep(Duration::from_millis(10));
        };
        let rest = link.strip_prefix("http://127.0.0.1:").unwrap();
        let (port, secret) = rest.split_once("/#k=").unwrap();
        let hex = secret.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        assert!(secret.len() == 32 && hex, "32 lowercase hex: {link}");
        let (port, secret) = (port.parse().unwrap(), secret.to_owned());
        Self { process, port, secret, wires: Mutex::default() }
    }

    /// Sends `request` as written.
    fn send(&self, case: &str, request: &str) -> Reply {
        let wire = Via::Tcp(SocketAddr::from(([127, 0, 0, 1], self.port))).raw(request.as_bytes());
        self.wires.lock().unwrap().push(wire.clone());
        Reply::parse(case, &wire)
    }

    /// `GET target` with the right `Host`, and with the secret when `secret`.
    fn get(&self, target: &str, secret: bool) -> Reply {
        let key = if secret { format!("X-Atticdb-Studio: {}\r\n", self.secret) } else { "".into() };
        let host = format!("Host: 127.0.0.1:{}\r\n", self.port);
        self.send(target, &format!("GET {target} HTTP/1.1\r\n{host}{key}\r\n"))
    }

    /// `POST /api/forget` with `body`, and the headers the page sends.
    fn forget(&self, case: &str, body: &Value) -> Reply {
        self.post("/api/forget", case, body)
    }

    /// `POST /api/fact` with `body`, and the headers the page sends.
    fn edit(&self, case: &str, body: &Value) -> Reply {
        self.post("/api/fact", case, body)
    }

    /// `POST /api/pause` with `body`, and the headers the page sends.
    fn pause(&self, case: &str, body: &Value) -> Reply {
        self.post("/api/pause", case, body)
    }

    fn post(&self, path: &str, case: &str, body: &Value) -> Reply {
        let (port, secret, body) = (self.port, &self.secret, body.to_string());
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Atticdb-Studio: {secret}\r\n\
             Origin: http://127.0.0.1:{port}\r\nSec-Fetch-Site: same-origin\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        self.send(case, &(head + &body))
    }
}

/// `atticdb studio` with `HOME` set to `home`, and `env` added.
fn command(home: &Path, args: &[&str], env: &[(&str, &OsStr)]) -> Command {
    let mut command = crate::support::command(env!("CARGO_BIN_EXE_atticdb"));
    command.arg("studio").args(args).current_dir(home).env("HOME", home).stdin(Stdio::null());
    command.env_remove("ATTICDB_TOKEN").envs(env.iter().copied());
    command
}

/// The paths `html` links with `src` or `href` on its own server, relative to `/`. Not a
/// fragment, a `data:` URL or another origin.
fn links(html: &str) -> Vec<String> {
    let mut links = Vec::new();
    for (attr, quote) in [("src=\"", '"'), ("src='", '\''), ("href=\"", '"'), ("href='", '\'')] {
        for (at, _) in html.match_indices(attr) {
            let value = html[at + attr.len()..].split(quote).next().unwrap_or_default();
            if !value.starts_with('#') && !value.starts_with("//") && !value.contains(':') {
                links.push(value.trim_start_matches('/').to_owned());
            }
        }
    }
    links
}

/// Studios on the home, on its data directory and on a `--url`. Each serves its page, forwards
/// reads with the token it holds, and refuses everything else, with the same headers. The page
/// files show store text only as text.
#[test]
fn studio_forwards_reads_and_refuses_the_rest() {
    let dir = Dir::new();
    let home = dir.0.join("h");
    std::fs::create_dir_all(home.join("app/.git")).unwrap();
    let data = data_dir(&home);
    let _holders = Holders(vec![data.clone()]);
    let studio = Studio::start(&home, &["--no-open"], &[]);
    assert_eq!(studio.get("/api/block?repo=app", true).json()["from"], json!([]));
    seed(&home, &["fact", "set", "--key", "user/style", "--content", "short sentences"]);
    seed(&home, &["fact", "set", "--key", "repo/app/build", "--content", "cargo build"]);
    for agent in ["copilot", "vscode-copilot"] {
        let note = format!("{agent} saw <b>html</b>");
        seed(&home, &["append", "--agent", agent, "--session", "app", "--content", &note]);
    }
    // The store takes empty agent and session names. The page pages past them and opens them.
    seed(&home, &["append", "--agent", "", "--session", "", "--content", "no names"]);
    seed(&home, &["append", "--agent", "copilot", "--session", "", "--content", "no session"]);
    // URLSearchParams writes a space as + and a + as %2B.
    seed(&home, &["append", "--agent", "copilot", "--session", "my app+1", "--content", "plus"]);
    seed(&home, &["fact", "set", "--key", "repo/web/deploy", "--content", "pages from main"]);
    let config = data.parent().unwrap().join("atticdb.json");
    let tenants = serde_json::from_slice::<Value>(&std::fs::read(&config).unwrap()).unwrap();
    let token = tenants["tenants"][0]["token"].as_str().unwrap().to_owned();
    let store = Via::Unix(data.join(atticdb::listen::SOCKET_NAME));
    let linked = json!({"key": "repo/app/build", "content": "cargo build", "agent": "copilot",
                        "idem_key": "studio-graph-link", "meta": {"relates_to": ["user/style"]}});
    let (status, put) =
        store.call(Some("localhost"), Some(&token), "POST", "/v1/facts/put", Some(&linked));
    assert_eq!((status, &put["outcome"]), (200, &json!("committed")), "{put}");
    let facts = studio.get("/api/v1/facts/list?prefix=repo%2Fapp%2F&limit=1000", true);
    assert_eq!(facts.status, 200);
    assert_eq!(facts.json()["facts"][0]["meta"], linked["meta"]);

    // The page needs no secret. It holds no data. `/` and every asset it links are the files in
    // `studio/`, each with its content type.
    let page_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("studio");
    let file = |name: &str| std::fs::read_to_string(page_dir.join(name)).unwrap();
    let html = file("index.html");
    assert!(html.contains("data-route=\"graph\""), "Graph navigation is missing");
    let mut pages = vec![("/".to_owned(), "index.html".to_owned())];
    pages.extend(links(&html).into_iter().map(|link| (format!("/{link}"), link)));
    let names: Vec<&str> = pages.iter().map(|(_, name)| name.as_str()).collect();
    assert!(
        names.contains(&"app.js") && names.contains(&"graph.js") && names.contains(&"app.css"),
        "{names:?}"
    );
    for (target, name) in &pages {
        let kind = match name.rsplit_once('.').map(|(_, ext)| ext) {
            Some("html") => "text/html; charset=utf-8",
            Some("js") => "text/javascript; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            _ => panic!("{target}: no content type for {name}"),
        };
        let reply = studio.get(target, false);
        assert_eq!((reply.status, reply.header("Content-Type")), (200, Some(kind)), "{target}");
        assert!(reply.body == file(name), "{target}: not {name}");
    }
    // Store text reaches the page only as text: no API that parses markup or runs a string,
    // and nothing inline for the CSP to refuse.
    for name in ["app.js", "graph.js"] {
        let js = file(name);
        for api in [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "eval(",
            "new Function",
        ] {
            assert!(!js.contains(api), "{name} uses {api}");
        }
        for timer in ["setTimeout(", "setInterval("] {
            for (at, _) in js.match_indices(timer) {
                let arg = js[at + timer.len()..].trim_start();
                assert!(!arg.starts_with(['"', '\'', '`']), "{name} passes a string to {timer}");
            }
        }
    }
    let app = file("app.js");
    assert!(app.contains("role: 'group', 'aria-label': 'Fact graph'"), "graph hides node links");
    assert!(
        app.contains(
            "node.type === 'fact' ? node.key.slice(node.group.length) || node.key : node.label"
        ),
        "folder labels bypass truncation"
    );
    assert!(
        app.contains("node.type === 'fact' ? node.key : node.label"),
        "graph titles omit the full key"
    );
    assert!(
        app.contains("Read the first ${count(facts.length, 'fact')} only."),
        "partial reads report a fixed fact count"
    );
    let lower = html.to_ascii_lowercase();
    for (at, _) in lower.match_indices("<script") {
        let tag = &lower[at..at + lower[at..].find('>').unwrap()];
        assert!(tag.contains(" src="), "index.html has an inline script: {tag}");
    }
    assert!(!lower.contains("<style") && !lower.contains("style="), "index.html styles inline");
    // An inline handler is `on`, letters and `=`, after a space, a slash or a quote.
    for (at, _) in lower.match_indices("on") {
        let after = lower[..at].ends_with(|c: char| c.is_ascii_whitespace() || "/\"'".contains(c));
        let rest = &lower[at + 2..];
        let name = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_lowercase()).len();
        let handler = after && name > 0 && rest[name..].trim_start().starts_with('=');
        assert!(!handler, "index.html has an inline event handler: {}", &html[at..at + 2 + name]);
    }
    assert!(!lower.contains("javascript:"), "index.html has a javascript: URL");

    // Each read gets the store's own status and body, a 400 included.
    let reads = [
        "/v1/sessions",
        "/v1/records?limit=2",
        "/v1/window?agent=copilot&session=app&last=5",
        "/v1/search?q=html",
        "/v1/facts/list?prefix=user/",
        "/v1/facts/get?key=user%2Fstyle",
        "/v1/facts/history?key=user/style",
        "/v1/sessions?bogus=1",
    ];
    for target in reads {
        let expected = store.call(Some("localhost"), Some(&token), "GET", target, None);
        let reply = studio.get(&format!("/api{target}"), true);
        assert_eq!((reply.status, reply.json()), expected, "{target}");
        assert_eq!(reply.header("Content-Type"), Some("application/json"), "{target}");
    }
    let (_, stats) = store.call(Some("localhost"), None, "GET", "/v1/stats", None);
    let reply = studio.get("/api/v1/stats", true).json();
    let fields = |stats: &Value| (stats["instance"].clone(), stats["durable_lsn"].clone());
    assert_eq!(fields(&reply), fields(&stats), "{reply}");
    let metrics = studio.get("/api/metrics", true);
    let kind = Some("text/plain; version=0.0.4");
    assert_eq!((metrics.status, metrics.header("Content-Type")), (200, kind));
    assert!(metrics.body.contains("\natticdb_durable_lsn "), "{}", metrics.body);

    // The requests app.js builds, as URLSearchParams writes them. Each answers 200 with a
    // non-empty list, and every item holds the fields the page reads.
    let fields = |list: &str, item: &Value| -> &'static [&'static str] {
        match (list, item["kind"].as_str()) {
            ("sessions", _) => &["agent", "session", "turns"],
            ("turns", _) => &["seq", "lsn", "commit_time_ns", "role", "content", "meta"],
            ("revisions", _) => &["lsn", "commit_time_ns", "agent", "deleted", "content", "meta"],
            ("facts", _) => &["key", "lsn", "commit_time_ns", "agent", "content", "meta"],
            (_, Some("turn")) => {
                &["kind", "lsn", "commit_time_ns", "agent", "session", "seq", "role", "content"]
            }
            (_, Some("fact")) => {
                &["kind", "lsn", "commit_time_ns", "agent", "key", "deleted", "content"]
            }
            _ => panic!("{list}: no kind in {item}"),
        }
    };
    let asked = |target: &str, list: &str| -> Value {
        let reply = studio.get(target, true);
        assert_eq!(reply.status, 200, "{target}: {}", reply.body);
        let body = reply.json();
        let top: &[&str] = match list {
            "sessions" => &["next", "total"],
            "turns" | "revisions" => &["truncated"],
            _ => &["next"],
        };
        for name in top {
            assert!(body.get(name).is_some(), "{target}: no {name} in {body}");
        }
        if list == "sessions" {
            let total = &body["total"];
            assert!(total["sessions"].is_u64() && total["turns"].is_u64(), "{target}: {body}");
        }
        let items = body[list].as_array().unwrap_or_else(|| panic!("{target}: {body}"));
        assert!(!items.is_empty(), "{target}: no {list}");
        for item in items {
            for name in fields(list, item) {
                assert!(item.get(name).is_some(), "{target}: no {name} in {item}");
            }
        }
        body
    };
    let first = |body: &Value, list: &str, field: &str| body[list][0][field].clone();
    // Sessions sort by the bytes of agent, then session, so ("", "") comes first. The cursor past
    // it is 2 empty values, and both must reach the store.
    let page = asked("/api/v1/sessions?limit=1000", "sessions");
    assert_eq!(
        (first(&page, "sessions", "agent"), first(&page, "sessions", "session")),
        (json!(""), json!(""))
    );
    asked("/api/v1/sessions?limit=1", "sessions");
    let page = asked("/api/v1/sessions?limit=1000&after_agent=&after_session=", "sessions");
    assert_eq!(
        (first(&page, "sessions", "agent"), first(&page, "sessions", "session")),
        (json!("copilot"), json!(""))
    );
    let page = asked("/api/v1/sessions?limit=1000&after_agent=copilot&after_session=", "sessions");
    assert_eq!(first(&page, "sessions", "session"), "app");
    let page =
        asked("/api/v1/sessions?limit=1000&after_agent=copilot&after_session=app", "sessions");
    assert_eq!(first(&page, "sessions", "session"), "my app+1");
    // The Overview and Chat start, then the log by kind. `before` takes an LSN, as `next` gives.
    let page = asked("/api/v1/records?limit=8&max_bytes=8388608", "records");
    let before = first(&page, "records", "lsn");
    asked(&format!("/api/v1/records?before={before}&limit=8&max_bytes=8388608"), "records");
    asked("/api/v1/records?limit=50&max_bytes=8388608", "records");
    let page = asked("/api/v1/records?limit=50&kind=fact&max_bytes=8388608", "records");
    let before = first(&page, "records", "lsn");
    let target = format!("/api/v1/records?before={before}&limit=50&kind=fact&max_bytes=8388608");
    let page = asked(&target, "records");
    assert!(page["records"].as_array().unwrap().iter().all(|record| record["kind"] == "fact"));
    // A session's newest turns, then older ones from a seq, empty names and + included.
    asked("/api/v1/window?agent=copilot&session=app&last=50&max_bytes=8388608", "turns");
    let target = "/api/v1/window?agent=copilot&session=app&since_seq=1&limit=1&max_bytes=8388608";
    asked(target, "turns");
    let page = asked("/api/v1/window?agent=&session=&last=50&max_bytes=8388608", "turns");
    assert_eq!(first(&page, "turns", "content"), "no names");
    let target = "/api/v1/window?agent=copilot&session=&since_seq=1&limit=1&max_bytes=8388608";
    assert_eq!(first(&asked(target, "turns"), "turns", "content"), "no session");
    let target = "/api/v1/window?agent=copilot&session=my+app%2B1&last=50&max_bytes=8388608";
    assert_eq!(first(&asked(target, "turns"), "turns", "content"), "plus");
    // A fact, every fact, the repos for Chat start, and a fact's neighbours.
    asked("/api/v1/facts/history?key=user%2Fstyle&max_bytes=8388608", "revisions");
    asked("/api/v1/facts/list?limit=1000", "facts");
    asked("/api/v1/facts/list?after=repo%2Fapp%2Fbuild&limit=1000", "facts");
    asked("/api/v1/facts/list?prefix=repo%2F&limit=1000", "facts");
    // Chat start goes on past a repo it knows: its prefix and U+10FFFF.
    let target = "/api/v1/facts/list?prefix=repo%2F&after=repo%2Fapp%2F%F4%8F%BF%BF&limit=1000";
    assert_eq!(first(&asked(target, "facts"), "facts", "key"), "repo/web/deploy");
    asked("/api/v1/facts/list?prefix=user%2F&limit=8", "facts");
    asked("/api/v1/facts/list?limit=8", "facts");
    let page = asked("/api/v1/search?q=html&limit=50&max_bytes=8388608", "hits");
    let before = first(&page, "hits", "lsn");
    asked(&format!("/api/v1/search?q=html&before={before}&limit=50&max_bytes=8388608"), "hits");

    // Checks run in order: Host, Origin, method, then the secret for /api/.
    let (_, sessions) = store.call(Some("localhost"), Some(&token), "GET", "/v1/sessions", None);
    let (port, secret) = (studio.port, &studio.secret);
    let (host, key) =
        (format!("Host: 127.0.0.1:{port}\r\n"), format!("X-Atticdb-Studio: {secret}\r\n"));
    let (ok, own) = (format!("{host}{key}"), format!("http://127.0.0.1:{port}"));
    let (wrong, short) = ("0".repeat(32), &secret[..31]);
    let request = |method: &str, path: &str, headers: &str| {
        format!("{method} {path} HTTP/1.1\r\n{headers}\r\n")
    };
    let get = |headers: &str| request("GET", "/api/v1/sessions", headers);
    let (unauthorized, forbidden) = ("unauthorized", "forbidden");
    // (case, request, status, error)
    let rows = [
        ("no secret", get(&host), 401, unauthorized),
        ("a wrong secret", get(&format!("{host}X-Atticdb-Studio: {wrong}\r\n")), 401, unauthorized),
        ("a short secret", get(&format!("{host}X-Atticdb-Studio: {short}\r\n")), 401, unauthorized),
        ("the secret twice", get(&format!("{ok}{key}")), 401, unauthorized),
        ("the secret", get(&ok), 200, ""),
        ("its own Origin", get(&format!("{ok}Origin: {own}\r\n")), 200, ""),
        ("2 requests", get(&ok) + &get(&ok), 200, ""),
        ("Host evil.example", get(&format!("Host: evil.example\r\n{key}")), 403, forbidden),
        ("Host localhost", get(&format!("Host: localhost:{port}\r\n{key}")), 403, forbidden),
        ("no Host", get(&key), 403, forbidden),
        ("a foreign Origin", get(&format!("{ok}Origin: http://evil.example\r\n")), 403, forbidden),
        ("POST", request("POST", "/api/v1/sessions", &ok), 405, "method_not_allowed"),
        ("a body", get(&format!("{ok}Content-Length: 2\r\n\r\n{{}}")), 400, "bad_request"),
        ("append", request("GET", "/api/v1/append", &ok), 404, "not_found"),
        ("facts/put", request("GET", "/api/v1/facts/put", &ok), 404, "not_found"),
        // Without --allow-forget, the forget and edit routes are paths like any other.
        ("GET forget", request("GET", "/api/forget", &ok), 404, "not_found"),
        ("POST forget", request("POST", "/api/forget", &ok), 405, "method_not_allowed"),
        ("GET fact", request("GET", "/api/fact", &ok), 404, "not_found"),
        ("POST fact", request("POST", "/api/fact", &ok), 405, "method_not_allowed"),
        ("GET pause", request("GET", "/api/pause", &ok), 404, "not_found"),
        ("POST pause", request("POST", "/api/pause", &ok), 405, "method_not_allowed"),
        ("not /api/", request("GET", "/v1/sessions", &ok), 404, "not_found"),
        ("block without repo", request("GET", "/api/block", &ok), 400, "invalid_input"),
    ];
    for (case, request, status, error) in rows {
        let reply = studio.send(case, &request);
        let body = reply.json();
        let found = (reply.status, body["error"].as_str().unwrap_or_default());
        assert_eq!(found, (status, error), "{case}: {body}");
        if status == 200 {
            assert_eq!(body, sessions, "{case}: the store's body");
        }
    }

    // The block is the one the hook prints for a chat in that repo. `from` names the key
    // prefixes it read, so the tree marks those nodes, and how many keys it reads from each.
    let (out, _) = hook(&home, &cwd(&home.join("app")), 0, &[]);
    let block = serde_json::from_str::<Value>(&out).unwrap()["additionalContext"].clone();
    let chars = block.as_str().unwrap().chars().count();
    let reply = studio.get("/api/block?repo=app", true);
    let expected = json!({"repo": "app", "block": block, "chars": chars, "max": 6000,
                          "from": ["user/", "repo/app/"], "facts_per_prefix": 50});
    assert_eq!((reply.status, reply.json()), (200, expected));
    let version = atticdb::VERSION;
    let info = json!({"version": version, "tenant": "me", "store": "home", "home": data.parent(),
                      "forget": false, "apps": known_apps()});
    assert_eq!(studio.get("/api/info", true).json(), info);

    // On the home's data directory: the same store, but no block, as the hook reads the home.
    // It can forget too. That runs below.
    let (config, data_flag) = (config.to_str().unwrap(), data.to_str().unwrap());
    let flags = [
        "--no-open",
        "--config",
        config,
        "--tenant",
        "me",
        "--data-dir",
        data_flag,
        "--allow-forget",
    ];
    let by_dir = Studio::start(&home, &flags, &[]);
    let reply = by_dir.get("/api/block?repo=app", true);
    assert_eq!((reply.status, reply.json()), (404, json!({"error": "not_home"})));
    let info = json!({"version": version, "tenant": "me", "store": "data_dir", "home": null,
                      "forget": true, "apps": known_apps()});
    assert_eq!(by_dir.get("/api/info", true).json(), info);
    assert_eq!(by_dir.get("/api/v1/sessions", true).json(), sessions);

    // A token file the store refuses. Reads get 502, so the page never takes the store's 401
    // for its own wrong secret. /api/info needs no store and still answers.
    let wrong = private_file(&dir, "wrong", TOKEN_B);
    let refused = store.call(Some("localhost"), Some(TOKEN_B), "GET", "/v1/records", None);
    assert_eq!(refused.0, 401, "the store refuses that token: {}", refused.1);
    let flags = ["--no-open", "--data-dir", data_flag, "--token-file", &wrong];
    let bad = Studio::start(&home, &flags, &[]);
    let reply = bad.get("/api/v1/records", true);
    let message = "the store refused the studio's token";
    let unauthorized = json!({"error": "store_unauthorized", "message": message});
    assert_eq!((reply.status, reply.json()), (502, unauthorized));
    let info = json!({"version": version, "tenant": null, "store": "data_dir", "home": null,
                      "forget": false, "apps": known_apps()});
    let reply = bad.get("/api/info", true);
    assert_eq!((reply.status, reply.json()), (200, info));

    // On a --url with a token file, in a new home. ATTICDB_TOKEN holds the token too, but the
    // file wins. A fake opener records the token it got and its arguments, then fails. The
    // studio says so and keeps serving.
    let (other, bin) = (dir.0.join("u"), dir.0.join("bin"));
    std::fs::create_dir_all(&other).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let (opener, args) =
        (bin.join(if cfg!(target_os = "macos") { "open" } else { "xdg-open" }), bin.join("args"));
    let tmp = args.with_extension("tmp");
    let (tmp, args_text) = (tmp.display(), args.display());
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"${{ATTICDB_TOKEN-unset}}\" $# \"$@\" > '{tmp}' \
         && mv '{tmp}' '{args_text}'\nexit 1\n"
    );
    std::fs::write(&opener, script).unwrap();
    chmod(&opener, 0o700);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = [bin.clone()].into_iter().chain(std::env::split_paths(&path));
    let path = std::env::join_paths(path).unwrap();
    let link = dir.0.join("l.sock");
    std::os::unix::fs::symlink(data.join(atticdb::listen::SOCKET_NAME), &link).unwrap();
    let url = format!("unix://{}", link.display());
    let token_file = private_file(&dir, "token", &token);
    let env = [("PATH", path.as_os_str()), ("ATTICDB_TOKEN", OsStr::new(&token))];
    let flags = ["--url", &url, "--token-file", &token_file, "--allow-forget"];
    let by_url = Studio::start(&other, &flags, &env);
    wait_for("the opener", || args.exists());
    wait_for("the note", || by_url.process.stderr().contains("cannot open a browser"));
    let page = data_dir(&other).parent().unwrap().join("studio.html");
    let opened = format!("unset\n1\n{}\n", page.display());
    assert_eq!(std::fs::read_to_string(&args).unwrap(), opened, "no token, only the file");
    // A Snap browser can fail on the hidden folder while xdg-open exits 0.
    let hint = "atticdb studio: if the browser shows an error, open the link above.";
    assert_eq!(by_url.process.stderr().contains(hint), cfg!(target_os = "linux"), "the hint");
    let html = std::fs::read_to_string(&page).unwrap();
    let link_text = format!("http://127.0.0.1:{}/#k={}", by_url.port, by_url.secret);
    assert!(html.contains(&format!("content=\"0;url={link_text}\"")), "{html}");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&page), mode(page.parent().unwrap())), (0o600, 0o700));
    let names: Vec<String> = files(page.parent().unwrap()).into_keys().collect();
    assert_eq!(names, ["studio.html"], "no config and no temp file");
    let info = json!({"version": version, "tenant": null, "store": "url", "home": null,
                      "forget": true, "apps": known_apps()});
    assert_eq!(by_url.get("/api/info", true).json(), info);
    assert_eq!(by_url.get("/api/v1/sessions", true).json(), sessions);
    // Once the store's path is gone, reads answer 502, logged without the query.
    std::fs::remove_file(&link).unwrap();
    let reply = by_url.get("/api/v1/sessions?limit=1", true);
    let body = reply.json();
    assert_eq!((reply.status, &body["error"]), (502, &json!("store_unreachable")), "{body}");
    assert!(body["message"].as_str().is_some_and(|text| !text.is_empty()), "{body}");
    let logged = "atticdb studio: GET /api/v1/sessions 502 ";
    wait_for("the 502 line", || by_url.process.stderr().contains(logged));
    // A forget then sends nothing. Every item is not_sent, so the page keeps it for a retry.
    let item = |n: usize| {
        let session = json!({"agent": "copilot", "session": "app"});
        json!({"idem_key": format!("{n:032x}"), "session": session, "up_to_lsn": 1})
    };
    let reply =
        by_url.forget("no store", &json!({"confirm": "hide", "forgets": [item(1), item(2)]}));
    let results = reply.json()["results"].clone();
    let outcomes: Vec<_> = results.as_array().unwrap().iter().map(|r| &r["outcome"]).collect();
    assert_eq!((reply.status, outcomes), (200, vec![&json!("not_sent"); 2]), "{results}");
    assert_eq!(results[0]["error"], "store_unreachable", "{results}");
    let logged =
        "atticdb studio: forget 2 sessions: 0 committed, 0 not committed, 0 unknown, 2 not sent";
    wait_for("the not-sent line", || by_url.process.stderr().contains(logged));
    let stale = json!({"idem_key": format!("{:032x}", 3), "key": "user/style", "content": "x",
                       "if_lsn": 1});
    let reply = by_url.edit("an edit, no store", &stale);
    let result = reply.json();
    let found = (reply.status, &result["outcome"], &result["error"]);
    assert_eq!(found, (200, &json!("not_sent"), &json!("store_unreachable")), "{result}");
    let logged = "atticdb studio: edit 1 fact key: not sent (store_unreachable)\n";
    wait_for("the edit line", || by_url.process.stderr().contains(logged));
    // With no store at start, it exits 1 and prints no link.
    let missing = format!("unix://{}", dir.0.join("missing.sock").display());
    let flags = ["--no-open", "--url", &missing, "--token-file", &token_file];
    let mut process = Process::start(&mut command(&other, &flags, &[]));
    let (status, output) = process.wait();
    assert_eq!(status.code(), Some(1), "{output}");
    let refused = process.stderr().starts_with("atticdb: cannot reach the store: ");
    assert!(process.stdout().is_empty() && refused, "{output}");

    // With --allow-forget, 1 write route. Checks run in order: Host, Origin, method,
    // Sec-Fetch-Site, the secret, then Content-Type. Then the body.
    let forgetful = Studio::start(&home, &["--no-open", "--allow-forget"], &[]);
    let info = json!({"version": version, "tenant": "me", "store": "home", "home": data.parent(),
                      "forget": true, "apps": known_apps()});
    assert_eq!(forgetful.get("/api/info", true).json(), info);
    let port = forgetful.port;
    let (host, key) = (
        format!("Host: 127.0.0.1:{port}\r\n"),
        format!("X-Atticdb-Studio: {}\r\n", forgetful.secret),
    );
    let (own, typed) =
        (format!("Origin: http://127.0.0.1:{port}\r\n"), "Content-Type: application/json\r\n");
    let all = format!("{host}{key}{own}Sec-Fetch-Site: same-origin\r\n{typed}");
    let post = |headers: &str, body: &Value| {
        let body = body.to_string();
        format!(
            "POST /api/forget HTTP/1.1\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let hex = |n: usize| format!("{n:032x}");
    let item = |n: usize, agent: &str, lsn: Value| {
        let session = json!({"agent": agent, "session": "app"});
        json!({"idem_key": hex(n), "session": session, "up_to_lsn": lsn})
    };
    let hide = |items: Value| json!({"confirm": "hide", "forgets": items});
    let good = hide(json!([item(1, "copilot", json!(1))]));
    let no_lsn = json!({"idem_key": hex(1), "session": {"agent": "copilot", "session": "app"}});
    let many: Vec<Value> = (0..101).map(|n| item(n, "copilot", json!(1))).collect();
    let mixed =
        json!([item(1, "copilot", json!(1)), {"idem_key": hex(2), "key": "k", "up_to_lsn": 1}]);
    let (invalid, unsupported) = ("invalid_input", "unsupported_media_type");
    let (foreign, cross) = ("Origin: http://evil.example\r\n", "Sec-Fetch-Site: cross-site\r\n");
    let (plain, form) =
        ("Content-Type: text/plain\r\n", "Content-Type: application/x-www-form-urlencoded\r\n");
    let (no_confirm, mixed) = (json!({"forgets": [item(1, "copilot", json!(1))]}), hide(mixed));
    let big = format!("POST /api/forget HTTP/1.1\r\n{all}Content-Length: 65537\r\n\r\n");
    let (not_allowed, sessions_post) =
        ("method_not_allowed", format!("POST /api/v1/sessions HTTP/1.1\r\n{host}{key}\r\n"));
    // An edit goes through the same checks, then its own body rules.
    let edit = |headers: &str, body: &Value| {
        let body = body.to_string();
        format!("POST /api/fact HTTP/1.1\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len())
    };
    let fact = |fields: Value| {
        let mut body =
            json!({"idem_key": hex(1), "key": "user/style", "content": "x", "if_lsn": 1});
        for (name, value) in fields.as_object().unwrap() {
            match value {
                Value::Null => drop(body.as_object_mut().unwrap().remove(name)),
                value => body[name] = value.clone(),
            }
        }
        body
    };
    let good_edit = fact(json!({}));
    let pause = |headers: &str, body: &Value| {
        let body = body.to_string();
        format!("POST /api/pause HTTP/1.1\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len())
    };
    let switch = json!({"idem_key": hex(1), "agent": "codex", "paused": true});
    let big_edit = format!("POST /api/fact HTTP/1.1\r\n{all}Content-Length: 65537\r\n\r\n");
    // (case, request, status, error)
    let rows = [
        ("no Origin", post(&format!("{host}{key}{typed}"), &good), 403, forbidden),
        ("a foreign Origin", post(&format!("{host}{key}{foreign}{typed}"), &good), 403, forbidden),
        ("Origin twice", post(&format!("{all}{own}"), &good), 403, forbidden),
        ("cross-site", post(&format!("{host}{key}{own}{cross}{typed}"), &good), 403, forbidden),
        ("no secret", post(&format!("{host}{own}{typed}"), &good), 401, "unauthorized"),
        ("text/plain", post(&format!("{host}{key}{own}{plain}"), &good), 415, unsupported),
        ("form-encoded", post(&format!("{host}{key}{own}{form}"), &good), 415, unsupported),
        ("no confirm", post(&all, &no_confirm), 400, invalid),
        ("no up_to_lsn", post(&all, &hide(json!([no_lsn]))), 400, invalid),
        ("up_to_lsn 0", post(&all, &hide(json!([item(1, "copilot", json!(0))]))), 400, invalid),
        ("101 items", post(&all, &hide(json!(many))), 400, invalid),
        ("mixed selectors", post(&all, &mixed), 400, invalid),
        ("over 64 KiB", big, 413, "too_large"),
        ("OPTIONS", format!("OPTIONS /api/forget HTTP/1.1\r\n{all}\r\n"), 405, not_allowed),
        ("GET forget", format!("GET /api/forget HTTP/1.1\r\n{host}{key}\r\n"), 405, not_allowed),
        ("POST a read", sessions_post, 405, not_allowed),
        ("edit, no Origin", edit(&format!("{host}{key}{typed}"), &good_edit), 403, forbidden),
        (
            "edit, foreign",
            edit(&format!("{host}{key}{foreign}{typed}"), &good_edit),
            403,
            forbidden,
        ),
        (
            "edit, cross-site",
            edit(&format!("{host}{key}{own}{cross}{typed}"), &good_edit),
            403,
            forbidden,
        ),
        ("edit, no secret", edit(&format!("{host}{own}{typed}"), &good_edit), 401, "unauthorized"),
        (
            "edit, text/plain",
            edit(&format!("{host}{key}{own}{plain}"), &good_edit),
            415,
            unsupported,
        ),
        ("edit, no if_lsn", edit(&all, &fact(json!({"if_lsn": null}))), 400, invalid),
        ("edit, if_lsn -1", edit(&all, &fact(json!({"if_lsn": -1}))), 400, invalid),
        ("edit, short idem_key", edit(&all, &fact(json!({"idem_key": "abc"}))), 400, invalid),
        ("edit, empty key", edit(&all, &fact(json!({"key": ""}))), 400, invalid),
        ("edit, no content", edit(&all, &fact(json!({"content": null}))), 400, invalid),
        // The studio copies meta from the store. The page never sends it.
        ("edit, a meta", edit(&all, &fact(json!({"meta": {"a": 1}}))), 400, invalid),
        ("edit, an agent", edit(&all, &fact(json!({"agent": "copilot"}))), 400, invalid),
        ("edit, over 64 KiB", big_edit, 413, "too_large"),
        ("GET fact", format!("GET /api/fact HTTP/1.1\r\n{host}{key}\r\n"), 405, not_allowed),
        // A pause switch too. The studio writes it as `studio`, so the page names no `by`.
        ("pause, no Origin", pause(&format!("{host}{key}{typed}"), &switch), 403, forbidden),
        ("pause, foreign", pause(&format!("{host}{key}{foreign}{typed}"), &switch), 403, forbidden),
        (
            "pause, cross-site",
            pause(&format!("{host}{key}{own}{cross}{typed}"), &switch),
            403,
            forbidden,
        ),
        ("pause, no secret", pause(&format!("{host}{own}{typed}"), &switch), 401, "unauthorized"),
        (
            "pause, text/plain",
            pause(&format!("{host}{key}{own}{plain}"), &switch),
            415,
            unsupported,
        ),
        ("pause, no paused", pause(&all, &json!({"idem_key": hex(1), "all": true})), 400, invalid),
        (
            "pause, both",
            pause(
                &all,
                &json!({"idem_key": hex(1), "all": true, "agent": "codex", "paused": true}),
            ),
            400,
            invalid,
        ),
        (
            "pause, all false",
            pause(&all, &json!({"idem_key": hex(1), "all": false, "paused": true})),
            400,
            invalid,
        ),
        (
            "pause, empty agent",
            pause(&all, &json!({"idem_key": hex(1), "agent": "", "paused": true})),
            400,
            invalid,
        ),
        (
            "pause, a by",
            pause(&all, &json!({"idem_key": hex(1), "agent": "codex", "paused": true, "by": "x"})),
            400,
            invalid,
        ),
        (
            "pause, no idem_key",
            pause(&all, &json!({"agent": "codex", "paused": true})),
            400,
            invalid,
        ),
        ("GET pause", format!("GET /api/pause HTTP/1.1\r\n{host}{key}\r\n"), 405, not_allowed),
    ];
    for (case, request, status, error) in rows {
        let reply = forgetful.send(case, &request);
        let body = reply.json();
        let found = (reply.status, body["error"].as_str().unwrap_or_default());
        assert_eq!(found, (status, error), "{case}: {body}");
        assert!(
            !reply.head.to_ascii_lowercase().contains("access-control-"),
            "{case}: no CORS answer"
        );
    }

    // The page pins each forget to the as_of_lsn it loaded at. A turn written after it stays.
    let page = forgetful.get("/api/v1/sessions?limit=1000", true).json();
    let pin = page["as_of_lsn"].as_u64().unwrap();
    let late = json!({"agent": "copilot", "session": "app", "idem_key": "late",
                      "turns": [{"role": "assistant", "content": LATE}]});
    let (status, appended) =
        store.call(Some("localhost"), Some(&token), "POST", "/v1/append", Some(&late));
    assert!(status == 200 && appended["first_lsn"].as_u64().unwrap() > pin, "{appended}");
    let both = hide(json!([item(7, "copilot", json!(pin)), item(8, "vscode-copilot", json!(pin))]));
    let mut receipts = Vec::new();
    for (case, retried) in [("bulk forget", false), ("its retry", true)] {
        let reply = forgetful.forget(case, &both);
        assert_eq!(reply.status, 200, "{case}: {}", reply.body);
        let results = reply.json()["results"].as_array().unwrap().clone();
        assert_eq!(results.len(), 2, "{case}: {results:?}");
        for result in &results {
            let found = (&result["outcome"], &result["deduplicated"], &result["cutoff"]);
            assert_eq!(found, (&json!("committed"), &json!(retried), &json!(pin)), "{case}");
        }
        receipts
            .push(results.iter().map(|r| (r["txn"].clone(), r["lsn"].clone())).collect::<Vec<_>>());
    }
    assert_eq!(receipts[0], receipts[1], "the same keys give the same forgets");
    let logged =
        "atticdb studio: forget 2 sessions: 2 committed, 0 not committed, 0 unknown, 0 not sent\n";
    wait_for("the forget lines", || forgetful.process.stderr().matches(logged).count() == 2);
    // Re-fetched as the page does: the window, the sessions, the records and the block.
    let window = "/api/v1/window?agent=copilot&session=app&last=50&max_bytes=8388608";
    let turns = forgetful.get(window, true).json()["turns"].clone();
    let lsn = turns[0]["lsn"].clone();
    assert!(lsn.as_u64().unwrap() <= pin, "{turns}");
    assert_eq!(turns[0], json!({"seq": 1, "lsn": lsn, "redacted": true, "purged": false}));
    let shown = (&turns[1]["seq"], &turns[1]["content"], turns.as_array().unwrap().len());
    assert_eq!(shown, (&json!(2), &json!(LATE), 2), "{turns}");
    let page = forgetful.get("/api/v1/sessions?limit=1000", true).json();
    for session in page["sessions"].as_array().unwrap() {
        let forgotten = if session["session"] == "app" { json!(pin) } else { Value::Null };
        assert_eq!(session["forgotten_up_to"], forgotten, "{session}");
    }
    let records = forgetful.get("/api/v1/records?limit=50&max_bytes=8388608", true).json();
    let in_app = records["records"].as_array().unwrap().iter().filter(|r| r["session"] == "app");
    let (mut hidden, mut later) = (0, 0);
    for record in in_app {
        if record["lsn"].as_u64().unwrap() > pin {
            assert_eq!(record["content"], LATE);
            later += 1;
            continue;
        }
        let names = ["kind", "agent", "session", "seq", "lsn", "redacted", "purged"];
        let placeholder: serde_json::Map<String, Value> =
            names.iter().map(|name| (name.to_string(), record[name].clone())).collect();
        assert_eq!((record, &record["redacted"]), (&Value::Object(placeholder), &json!(true)));
        hidden += 1;
    }
    assert_eq!((hidden, later), (2, 1), "{records}");
    let (out, _) = hook(&home, &cwd(&home.join("app")), 0, &[]);
    let block = serde_json::from_str::<Value>(&out).unwrap()["additionalContext"].clone();
    let text = block.as_str().unwrap();
    assert!(text.contains(LATE) && !text.contains("saw <b>html</b>"), "{text}");
    assert_eq!(forgetful.get("/api/block?repo=app", true).json()["block"], block);
    // The page reloaded at a newer as_of_lsn, which shows the late turn. A forget now must hide it
    // too. The old key at the new pin is another request, so the store refuses it. The page makes
    // a new key for a new pin, and that forget is new, not deduplicated.
    let newer = forgetful.get(window, true).json()["as_of_lsn"].as_u64().unwrap();
    assert!(newer > pin, "{newer} > {pin}");
    let old_key = forgetful.forget("the old key", &hide(json!([item(7, "copilot", json!(newer))])));
    let result = old_key.json()["results"][0].clone();
    let refused = (&result["outcome"], &result["error"]);
    assert_eq!(refused, (&json!("not_committed"), &json!("idempotency_conflict")), "{result}");
    let new_key = forgetful.forget("a new key", &hide(json!([item(10, "copilot", json!(newer))])));
    let result = new_key.json()["results"][0].clone();
    let found = (&result["outcome"], &result["deduplicated"], &result["cutoff"]);
    assert_eq!(found, (&json!("committed"), &json!(false), &json!(newer)), "{result}");
    let turns = forgetful.get(window, true).json()["turns"].clone();
    let hidden: Vec<_> = turns.as_array().unwrap().iter().map(|t| &t["redacted"]).collect();
    assert_eq!(hidden, [&json!(true); 2], "the late turn the page showed is hidden too: {turns}");
    // A fact key, from the data-dir studio, pinned to the newest revision shown.
    let history = "/api/v1/facts/history?key=repo%2Fweb%2Fdeploy&max_bytes=8388608";
    let newest = by_dir.get(history, true).json()["revisions"][0]["lsn"].clone();
    let one = json!([{"idem_key": hex(9), "key": "repo/web/deploy", "up_to_lsn": newest}]);
    let reply = by_dir.forget("a fact key", &hide(one));
    let result = reply.json()["results"][0].clone();
    assert_eq!(
        (reply.status, &result["outcome"], &result["cutoff"]),
        (200, &json!("committed"), &newest)
    );
    let current = by_dir.get("/api/v1/facts/get?key=repo%2Fweb%2Fdeploy", true).json();
    assert_eq!(current, json!({"fact": null}));
    let revisions = by_dir.get(history, true).json()["revisions"].clone();
    assert_eq!(revisions, json!([{"lsn": newest, "redacted": true, "purged": false}]));
    let logged =
        "atticdb studio: forget 1 fact key: 1 committed, 0 not committed, 0 unknown, 0 not sent\n";
    wait_for("the key line", || by_dir.process.stderr().contains(logged));

    // An edit writes a new revision as agent studio, on the LSN the page read. Secrets are
    // redacted as on every write. A retry with the same key is the same write.
    let style = "/api/v1/facts/history?key=user%2Fstyle&max_bytes=8388608";
    let before = forgetful.get(style, true).json()["revisions"].clone();
    let seen = before[0]["lsn"].clone();
    assert_eq!(
        (before[0]["content"].as_str(), before.as_array().unwrap().len()),
        (Some("short sentences"), 1)
    );
    let github = format!("ghp_{}", "x1".repeat(18));
    let edited = json!({"idem_key": hex(20), "key": "user/style", "if_lsn": seen,
                        "content": format!("short sentences, token {github}")});
    let mut lsns = Vec::new();
    for (case, retried) in [("an edit", false), ("its retry", true)] {
        let reply = forgetful.edit(case, &edited);
        let result = reply.json();
        let found = (reply.status, &result["outcome"], &result["deduplicated"]);
        assert_eq!(found, (200, &json!("committed"), &json!(retried)), "{case}: {result}");
        assert_eq!(result["redacted"], json!({"github-token": 1}), "{case}: {result}");
        lsns.push(result["lsn"].clone());
    }
    assert_eq!(lsns[0], lsns[1], "the same key gives the same revision");
    assert!(lsns[0].as_u64() > seen.as_u64(), "{lsns:?} after {seen}");
    // History keeps the old value with its time. The new one is current.
    let after = forgetful.get(style, true).json()["revisions"].clone();
    assert_eq!(after.as_array().unwrap().len(), 2, "{after}");
    let new = (&after[0]["lsn"], &after[0]["agent"], &after[0]["content"]);
    let text = json!("short sentences, token [secret:github-token]");
    assert_eq!(new, (&lsns[0], &json!("studio"), &text), "{after}");
    assert_eq!(after[1], before[0], "the old revision is unchanged");
    assert!(after[1]["commit_time_ns"].as_u64().is_some_and(|ns| ns > 0), "{after}");
    // An agent writes the key after the page read it. The page's edit then conflicts and
    // writes nothing, and the agent's value stays current.
    let agent = json!({"key": "user/style", "content": "agent value", "agent": "copilot",
                       "idem_key": "agent-write"});
    let (status, put) =
        store.call(Some("localhost"), Some(&token), "POST", "/v1/facts/put", Some(&agent));
    assert_eq!((status, &put["outcome"]), (200, &json!("committed")), "{put}");
    let stale = json!({"idem_key": hex(21), "key": "user/style", "if_lsn": lsns[0],
                       "content": "page value"});
    let reply = forgetful.edit("a stale edit", &stale);
    let result = reply.json();
    let found = (reply.status, &result["outcome"], &result["error"]);
    assert_eq!(found, (200, &json!("not_committed"), &json!("conflict")), "{result}");
    let current = forgetful.get("/api/v1/facts/get?key=user%2Fstyle", true).json();
    let fact = (&current["fact"]["content"], &current["fact"]["lsn"]);
    assert_eq!(fact, (&json!("agent value"), &put["lsn"]), "{current}");
    assert_eq!(forgetful.get(style, true).json()["revisions"].as_array().unwrap().len(), 3);
    // A file ref keeps its meta exactly. A u64 past 2^53 would lose its low bits as a double
    // in the browser, so the studio copies meta from the store itself.
    let file_meta = json!({"file": {"bytes": 12, "modified_ns": 1_764_500_000_123_456_789_u64,
                                    "blake3": "ab".repeat(32), "mime": "text/plain"}});
    let file_ref = json!({"key": "file/tmp/notes.txt", "content": "notes", "agent": "copilot",
                          "meta": file_meta, "idem_key": "file-ref"});
    let (status, put) =
        store.call(Some("localhost"), Some(&token), "POST", "/v1/facts/put", Some(&file_ref));
    assert_eq!((status, &put["outcome"]), (200, &json!("committed")), "{put}");
    let about = json!({"idem_key": hex(22), "key": "file/tmp/notes.txt", "if_lsn": put["lsn"],
                       "content": "meeting notes"});
    let reply = forgetful.edit("a file ref edit", &about);
    assert_eq!(reply.json()["outcome"], "committed", "{}", reply.body);
    let target = "/v1/facts/history?key=file%2Ftmp%2Fnotes.txt";
    let (_, revisions) = store.call(Some("localhost"), Some(&token), "GET", target, None);
    let newest = &revisions["revisions"][0];
    assert_eq!((&newest["content"], &newest["meta"]), (&json!("meeting notes"), &file_meta));
    let raw = forgetful.get(&format!("/api{target}"), true).body;
    assert_eq!(raw.matches("\"modified_ns\":1764500000123456789").count(), 2, "{raw}");
    let logged = [
        "atticdb studio: edit 1 fact key: committed\n",
        "atticdb studio: edit 1 fact key: not committed (conflict)\n",
    ];
    wait_for("the edit lines", || {
        let err = forgetful.process.stderr();
        err.matches(logged[0]).count() == 3 && err.contains(logged[1])
    });

    // 16 idle connections fill the cap, so the next is refused on accept. It sends nothing:
    // closing over unread bytes makes Linux reset it before the answer is read.
    let addr = SocketAddr::from(([127, 0, 0, 1], studio.port));
    let mut idle: Vec<TcpStream> = (0..16).map(|_| TcpStream::connect(addr).unwrap()).collect();
    let busy = loop {
        let mut stream = TcpStream::connect(addr).unwrap();
        // Fails on macOS once the studio has closed. The read then returns at once.
        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
        let mut wire = String::new();
        if stream.read_to_string(&mut wire).is_ok() && !wire.is_empty() {
            break wire;
        }
        // A connection from an earlier row was still closing, so this one got a slot.
        idle.push(stream);
        assert!(idle.len() < 32, "no busy answer");
    };
    let reply = Reply::parse("busy", &busy);
    assert_eq!((reply.status, reply.json()), (503, json!({"error": "busy"})));
    drop(idle);

    // The token stays in the studio. The secret is only in the link on stdout.
    for (studio, forget) in
        [(&studio, false), (&by_dir, true), (&bad, false), (&by_url, true), (&forgetful, true)]
    {
        for wire in studio.wires.lock().unwrap().iter() {
            assert!(!wire.contains(&token), "the token reached the page: {wire}");
        }
        let (port, secret) = (studio.port, &studio.secret);
        let on = if forget {
            "atticdb studio: forget, fact edits and pause switches are on (--allow-forget).\n"
        } else {
            ""
        };
        let out = format!(
            "atticdb studio: http://127.0.0.1:{port}/#k={secret}\n{on}Press Ctrl-C to stop.\n"
        );
        assert_eq!(studio.process.stdout(), out);
        // Forget and edit lines hold counts and outcomes, never a name or a value.
        let err = studio.process.stderr();
        let names = ["limit=1", "copilot", "deploy", "style", "page value"];
        let named = names.iter().any(|text| err.contains(text));
        assert!(!err.contains(secret) && !err.contains(&token) && !named, "{err}");
    }
    assert!(!data.parent().unwrap().join("studio.html").exists(), "--no-open writes no page");
}

/// A store that takes a read and never answers. 1 deadline of 10 s covers connect and
/// exchange, then the read gets 504. The studio serves other requests meanwhile.
#[test]
#[ignore = "waits for the 10 s store deadline"]
fn studio_answers_504_when_the_store_stalls() {
    let dir = Dir::new();
    let socket = dir.0.join("s.sock");
    let reads = slow_store(&socket, None);
    let (url, token) = (format!("unix://{}", socket.display()), private_file(&dir, "t", TOKEN_A));
    let studio = Studio::start(&dir.0, &["--no-open", "--url", &url, "--token-file", &token], &[]);
    let (reply, elapsed) = std::thread::scope(|scope| {
        let read = scope.spawn(|| {
            let started = Instant::now();
            (studio.get("/api/v1/sessions", true), started.elapsed())
        });
        wait_for("the read reaches the store", || reads.load(Ordering::SeqCst) == 1);
        let info = studio.get("/api/info", true).json();
        let answered = (&info["store"], read.is_finished());
        assert_eq!(answered, (&json!("url"), false), "/api/info answers during the stall: {info}");
        read.join().unwrap()
    });
    assert_eq!((reply.status, reply.body.as_str()), (504, r#"{"error":"store_timeout"}"#));
    eprintln!("504 after {elapsed:?}");
    let window = Duration::from_secs(10)..Duration::from_secs(12);
    assert!(window.contains(&elapsed), "504 after {elapsed:?}");
}

/// The apps `/api/info` names, for the pause switches: each app `connect` wires up, then the
/// shell verbs' agent.
fn known_apps() -> Value {
    json!([
        {"agent": "vscode-copilot", "title": "VS Code"},
        {"agent": "copilot", "title": "Copilot CLI"},
        {"agent": "claude-code", "title": "Claude Code"},
        {"agent": "codex", "title": "Codex"},
        {"agent": "gemini", "title": "Gemini CLI"},
        {"agent": "antigravity", "title": "Antigravity"},
        {"agent": "claude-desktop", "title": "Claude Desktop"},
        {"agent": "cursor", "title": "Cursor"},
        {"agent": "windsurf", "title": "Windsurf"},
        {"agent": "mcp", "title": "Shell verbs"},
    ])
}

/// What the server answers a write of a paused app, and what an MCP tool or a shell verb says.
const PAUSED_CLAUDE: &str = "capture is paused for claude-code. Nothing was written. To resume, \
    run atticdb resume claude-code, or use its switch in atticdb studio --allow-forget.";
const PAUSED_ALL: &str = "capture is paused for every app. Nothing was written. To resume, run \
    atticdb resume, or use the switch in atticdb studio --allow-forget.";
const PAUSED_BOTH: &str = "capture is paused for every app and for claude-code. Nothing was \
    written. To resume, run atticdb resume and atticdb resume claude-code, or use the switches \
    in atticdb studio --allow-forget.";
const RESERVED: &str = "keys under atticdb/pause/ hold the pause switches. Change them with \
    atticdb pause and atticdb resume";

/// A pause holds in the server, whoever writes. A paused app's MCP tools and hooks are refused
/// with a message that says how to resume, and its chat-start hook loads nothing. Other apps
/// keep working. The switch for every app covers them all. The shell and studio flip the same
/// switches, which no write route can touch, and they survive a restart. Resume restores
/// writes and the block.
#[test]
fn pause_stops_capture_until_resume() {
    let dir = Dir::new();
    let home = dir.0.join("h");
    let repo = home.join("app");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let data = data_dir(&home);
    let _holders = Holders(vec![data.clone()]);
    seed(&home, &["fact", "set", "--key", "repo/app/build", "--content", "cargo build"]);
    let first = ["append", "--agent", "claude-code", "--session", "app", "--content", "first note"];
    seed(&home, &first);
    let config = data.parent().unwrap().join("atticdb.json");
    let tenants = serde_json::from_slice::<Value>(&std::fs::read(&config).unwrap()).unwrap();
    let token = tenants["tenants"][0]["token"].as_str().unwrap().to_owned();
    let store = Via::Unix(data.join(atticdb::listen::SOCKET_NAME));
    let call = |method: &str, target: &str, body: Option<&Value>| {
        store.call(Some("localhost"), Some(&token), method, target, body)
    };
    let shell = |args: &[&str]| atticdb(&home, &home, args, &[], b"", 0);
    // The block the hook prints for a chat in app, `None` for `{}`, and its stderr.
    let block = |harness: Option<&str>| {
        let mut args = vec!["hook", "session-start"];
        args.extend(harness.into_iter().flat_map(|harness| ["--harness", harness]));
        let (code, out, err) = atticdb(&home, &home, &args, &[], cwd(&repo).as_bytes(), 0);
        assert_eq!((code, out.lines().count()), (Some(0), 1), "{harness:?}: {err}");
        let out: Value = serde_json::from_str(&out).unwrap();
        let text = out["hookSpecificOutput"]["additionalContext"].as_str();
        let text = text.or(out["additionalContext"].as_str()).map(str::to_owned);
        assert_eq!(text.is_none(), out == json!({}), "{harness:?}: {out}");
        (text, err)
    };
    let mcp = |agent: &str| {
        let mut command = crate::support::command(env!("CARGO_BIN_EXE_atticdb"));
        command.args(["mcp", "--agent", agent, "--session", "app"]).current_dir(&home);
        let mut mcp = Mcp::spawn(command.env("HOME", &home).stdin(Stdio::piped()));
        mcp.handshake();
        mcp
    };
    let saved = |mcp: &mut Mcp, case: &str, content: &str| {
        let result = mcp.call("memory_append", json!({"content": content}));
        assert_eq!(result["structuredContent"]["committed"], true, "{case}: {result}");
    };
    let refused = |mcp: &mut Mcp, case: &str, message: &str| {
        let writes = [
            ("memory_append", json!({"content": "not saved"})),
            ("fact_set", json!({"key": "repo/app/new", "content": "not saved"})),
            ("fact_set", json!({"key": "repo/app/build", "delete": true})),
        ];
        for (tool, args) in writes {
            let result = mcp.call(tool, args);
            let found = (&result["isError"], text(&result));
            assert_eq!(found, (&json!(true), format!("paused: {message}").as_str()), "{case}");
        }
    };
    let state = |case: &str| {
        let (status, state) = call("GET", "/v1/pause", None);
        assert_eq!(status, 200, "{case}: {state}");
        let all = state["all"]["by"].as_str().map(str::to_owned);
        let apps = state["apps"].as_array().unwrap().iter();
        let apps: Vec<_> = apps.map(|app| (app["agent"].clone(), app["by"].clone())).collect();
        for switch in state["apps"].as_array().unwrap().iter().chain([&state["all"]]) {
            let set =
                switch["since_ns"].as_u64().is_some_and(|ns| ns > 0) && switch["lsn"].is_u64();
            assert!(switch.is_null() || set, "{case}: {state}");
        }
        (all, apps)
    };
    let printed = |args: &[&str], out: &str| {
        let (code, stdout, stderr) = shell(args);
        assert_eq!((code, stdout.as_str()), (Some(0), out), "{args:?}: {stderr}");
    };
    let mut claude = mcp("claude-code");
    let mut copilot = mcp("copilot");
    assert!(block(Some("claude-code")).0.unwrap().contains("first note"));
    assert_eq!(state("at first"), (None, vec![]));

    // Writes whose answers get lost. Each retry after the pause gets its original receipt.
    let kept_turn = json!({"agent": "claude-code", "session": "app", "idem_key": "kept-turn",
                           "turns": [{"role": "assistant", "content": "kept"}]});
    let kept_fact = json!({"agent": "claude-code", "key": "repo/app/kept", "content": "kept",
                           "idem_key": "kept-fact"});
    let kept = [("/v1/append", &kept_turn), ("/v1/facts/put", &kept_fact)].map(|(target, body)| {
        let (status, receipt) = call("POST", target, Some(body));
        assert_eq!((status, &receipt["deduplicated"]), (200, &json!(false)), "{receipt}");
        (target, body, receipt)
    });

    // 1 app paused from the shell. The server refuses its writes, MCP and HTTP alike, and its
    // hook prints `{}` and says why on stderr. Its PostCompact hook writes nothing.
    printed(&["pause", "claude-code"], "capture paused for claude-code\npaused now: claude-code\n");
    for (target, body, mut receipt) in kept {
        receipt["deduplicated"] = json!(true);
        assert_eq!(call("POST", target, Some(body)), (200, receipt), "a retry of {target}");
    }
    assert_eq!(state("claude-code"), (None, vec![(json!("claude-code"), json!("cli"))]));
    refused(&mut claude, "claude-code", PAUSED_CLAUDE);
    let refusal = json!({"outcome": "not_committed", "error": "paused", "message": PAUSED_CLAUDE});
    let turn = json!({"agent": "claude-code", "session": "app", "idem_key": "k1",
                      "turns": [{"role": "assistant", "content": "not saved"}]});
    let fact = json!({"agent": "claude-code", "key": "repo/app/x", "content": "not saved",
                      "idem_key": "k2"});
    for (target, body) in
        [("/v1/append", &turn), ("/v1/facts/put", &fact), ("/v1/facts/delete", &fact)]
    {
        assert_eq!(call("POST", target, Some(body)), (403, refusal.clone()), "{target}");
    }
    let (shown, err) = block(Some("claude-code"));
    let says = "atticdb: hook session-start: capture is paused for claude-code. The chat starts \
        with no memory. To resume, run atticdb resume claude-code, or use its switch in atticdb \
        studio --allow-forget.\n";
    assert_eq!((shown, err.as_str()), (None, says));
    let compact = json!({"cwd": repo, "trigger": "manual", "compact_summary": "not saved"});
    let args = ["hook", "post-compact", "--harness", "claude-code"];
    let (code, out, err) = atticdb(&home, &home, &args, &[], compact.to_string().as_bytes(), 0);
    let says = format!("atticdb: hook post-compact: paused: {PAUSED_CLAUDE}\n");
    assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "", says.as_str()));
    // Other apps keep writing, and their hooks still load memory.
    saved(&mut copilot, "copilot", "copilot note");
    assert!(block(None).0.unwrap().contains("copilot note"));
    assert!(block(Some("codex")).0.is_some());
    let recent = ["recent", "--agent", "claude-code", "--session", "app"];
    let (_, out, _) = shell(&recent);
    let turns = serde_json::from_str::<Value>(&out).unwrap()["turns"].clone();
    let contents: Vec<&Value> = turns.as_array().unwrap().iter().map(|t| &t["content"]).collect();
    assert_eq!(contents, [&json!("first note"), &json!("kept")], "nothing written while paused");
    assert_eq!(call("GET", "/v1/facts/get?key=repo%2Fapp%2Fx", None).1, json!({"fact": null}));

    // No write route touches a switch: not a fact write, not a forget, from any agent.
    let key = "atticdb/pause/app/claude-code";
    for args in [
        &["fact", "set", "--key", key, "--delete"][..],
        &["fact", "set", "--key", key, "--content", "off"],
        &["forget", "key", "--key", key],
    ] {
        let (code, _, err) = shell(args);
        let says = format!("atticdb: not_committed: nothing was written (reserved: {RESERVED})");
        assert!(code == Some(1) && err.contains(&says), "{args:?}: {err}");
    }
    let unpause = json!({"agent": "copilot", "key": key, "idem_key": "k3"});
    let reserved = json!({"outcome": "not_committed", "error": "reserved", "message": RESERVED});
    assert_eq!(call("POST", "/v1/facts/delete", Some(&unpause)), (403, reserved));

    // The switch is in the store, so it holds across a restart. The adapter reconnects.
    assert!(kill_holder(&data));
    refused(&mut claude, "after a restart", PAUSED_CLAUDE);
    assert!(block(Some("claude-code")).0.is_none());

    // The switch for every app, from studio. It covers the shell verbs, the other apps and
    // every hook. A retry with the same key is the same switch.
    let studio = Studio::start(&home, &["--no-open", "--allow-forget"], &[]);
    let info = studio.get("/api/info", true).json();
    assert_eq!((&info["forget"], &info["apps"]), (&json!(true), &known_apps()), "{info}");
    let (_, expected) = call("GET", "/v1/pause", None);
    assert_eq!(studio.get("/api/v1/pause", true).json(), expected);
    let all = json!({"all": true, "paused": true, "idem_key": format!("{:032x}", 1)});
    for (case, changed) in [("pause all", true), ("its retry", false)] {
        let reply = studio.pause(case, &all);
        let result = reply.json();
        let found = (reply.status, &result["outcome"], &result["changed"], &result["paused"]);
        let wanted = (200, &json!("committed"), &json!(changed), &json!(true));
        assert_eq!(found, wanted, "{case}: {result}");
    }
    let both = vec![(json!("claude-code"), json!("cli"))];
    assert_eq!(state("every app"), (Some("studio".to_owned()), both.clone()));
    refused(&mut copilot, "copilot, every app", PAUSED_ALL);
    refused(&mut claude, "claude-code, every app", PAUSED_BOTH);
    let (code, _, err) = shell(&["append", "--session", "app", "--content", "not saved"]);
    let says = format!("atticdb: paused: {PAUSED_ALL}\n");
    assert!(code == Some(1) && err.ends_with(&says), "{err}");
    for harness in [None, Some("copilot"), Some("codex"), Some("gemini")] {
        assert!(block(harness).0.is_none(), "{harness:?}");
    }
    let preview = studio.get("/api/block?repo=app", true).json();
    assert_eq!((&preview["block"], &preview["from"]), (&Value::Null, &json!([])), "{preview}");
    printed(&["resume"], "capture resumed for every app\npaused now: claude-code\n");
    // The first pause's retry now gets its old receipt, and says the switch is off.
    let reply = studio.pause("a stale retry", &all);
    let result = reply.json();
    let found = (&result["outcome"], &result["deduplicated"], &result["paused"]);
    assert_eq!(found, (&json!("committed"), &json!(true), &json!(false)), "{result}");
    assert_eq!(state("every app resumed"), (None, both));
    saved(&mut copilot, "copilot, resumed", "copilot again");
    refused(&mut claude, "claude-code, still paused", PAUSED_CLAUDE);
    let logged = "atticdb studio: pause every app: committed\n";
    wait_for("the pause line", || studio.process.stderr().matches(logged).count() == 3);

    // VS Code and Copilot CLI share 1 hook, so either one paused empties it.
    printed(
        &["pause", "vscode"],
        "capture paused for vscode-copilot\npaused now: claude-code, vscode-copilot\n",
    );
    assert!(block(None).0.is_none());
    assert!(block(Some("copilot")).0.is_some());
    saved(&mut copilot, "copilot, vscode paused", "copilot third");
    printed(&["resume", "vscode"], "capture resumed for vscode-copilot\npaused now: claude-code\n");

    // Resume restores the writes and the block. A second resume changes nothing.
    printed(&["resume", "claude-code"], "capture resumed for claude-code\npaused now: nothing\n");
    saved(&mut claude, "claude-code, resumed", "back again");
    assert!(block(Some("claude-code")).0.unwrap().contains("back again"));
    let again = "capture resumed for claude-code (no change)\npaused now: nothing\n";
    printed(&["resume", "claude-code"], again);
    assert_eq!(state("resumed"), (None, vec![]));
    // The key's history shows each flip, who made it, and when.
    let (_, history) =
        call("GET", "/v1/facts/history?key=atticdb%2Fpause%2Fapp%2Fclaude-code", None);
    let flips: Vec<_> = history["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["agent"].clone(), r["deleted"].clone()))
        .collect();
    assert_eq!(flips, [(json!("cli"), json!(true)), (json!("cli"), json!(false))], "{history}");
}

/// Studio has no route of its own. With a scoped token, its owner powers reach owner-only
/// routes and come back 403 `out_of_scope`: pause, and forget of a session. Edits stay in the
/// token's scope, and reads are filtered as for any client.
#[test]
fn studio_with_a_scoped_token_has_no_owner_powers() {
    use crate::support::{serve_scoped, sim_engine, team, ALICE, SANDBOX};
    let dir = Dir::new();
    let engine = sim_engine(&atticdb_tape::SimDisk::new(4), |_| {});
    let running = serve_scoped(engine, &dir, &team());
    let owner = |target: &str, body: &Value| {
        let call =
            running.vias[1].call(Some("localhost"), Some(TOKEN_A), "POST", target, Some(body));
        assert_eq!(call.0, 200, "{target}: {}", call.1);
        call.1
    };
    let plan = owner(
        "/v1/facts/put",
        &json!({"key": "team/plan", "content": "SECRET plan", "idem_key": "1"}),
    );
    owner(
        "/v1/facts/put",
        &json!({"key": "sandbox/run-42/in", "content": "the task", "idem_key": "2"}),
    );
    let url = format!("unix://{}", dir.0.join("a").display());
    let home = dir.0.join("h");
    std::fs::create_dir_all(&home).unwrap();
    let idem = |n: u64| format!("{n:032x}");
    let refused = |case: &str, result: &Value| {
        let found = (&result["outcome"], &result["error"], &result["scope"]);
        let want = (&json!("not_committed"), &json!("out_of_scope"), &json!("alice"));
        assert_eq!(found, want, "{case}: {result}");
    };

    let alice = private_file(&dir, "alice", ALICE);
    let flags = ["--no-open", "--url", &url, "--token-file", &alice, "--allow-forget"];
    let studio = Studio::start(&home, &flags, &[]);
    let pause = json!({"all": true, "paused": true, "idem_key": idem(1)});
    refused("pause", &studio.pause("pause", &pause).json());
    let session = json!({"agent": "copilot", "session": "app"});
    let item = json!({"idem_key": idem(2), "session": session, "up_to_lsn": 1});
    let forget = studio.forget("forget", &json!({"confirm": "hide", "forgets": [item]})).json();
    refused("forget a session", &forget["results"][0]);
    let edit = |key: &str, if_lsn: &Value, n: u64| {
        let body = json!({"idem_key": idem(n), "key": key, "content": "edited", "if_lsn": if_lsn});
        studio.edit(key, &body).json()
    };
    refused("edit bob's key", &edit("user/bob/style", &json!(0), 3));
    let own = edit("team/plan", &plan["lsn"], 4);
    assert_eq!(own["outcome"], "committed", "a team key: {own}");
    drop(studio);

    let sandbox = private_file(&dir, "sandbox", SANDBOX);
    let flags = ["--no-open", "--url", &url, "--token-file", &sandbox];
    let studio = Studio::start(&home, &flags, &[]);
    for target in ["/api/v1/facts/list?prefix=", "/api/v1/search?q=plan", "/api/v1/records"] {
        let reply = studio.get(target, true);
        assert_eq!(reply.status, 200, "{target}: {}", reply.body);
        assert!(!reply.body.contains("plan"), "{target}: {}", reply.body);
    }
    let list = studio.get("/api/v1/facts/list?prefix=", true).json();
    assert_eq!(list["facts"][0]["content"], "the task", "{list}");
}
