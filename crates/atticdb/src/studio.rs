//! `atticdb studio`: a read-only web page on loopback. A small HTTP bridge serves the page and
//! forwards an allowlist of read routes to the store. The tenant token stays in this process.
//!
//! Each run binds a random port on 127.0.0.1 and makes a 32-hex secret. The page reads the
//! secret from the URL fragment, which browsers never send, and returns it in the
//! `X-Atticdb-Studio` header. A page on another origin cannot send that header without a CORS
//! answer, and there is none. The exact `Host` check blocks DNS rebinding.
//!
//! With `--allow-forget`, 3 write routes are added. `POST /api/forget` forwards each item as
//! `POST /v1/forget`. `POST /api/fact` writes 1 fact revision as `POST /v1/facts/put`, on the
//! LSN the page read. `POST /api/pause` flips 1 pause switch as `POST /v1/pause`. Nothing else
//! writes, and without the flag studio is read-only.

use crate::api;
use crate::client::{Store, StoreFlags, StoreKind};
use crate::config::Token;
use crate::connect::Harness;
use crate::http::{self, ClientResponse, Head, Limits, Response, ServerConn};
use crate::launch::Launch;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::hint::black_box;
use std::io::{self, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Most open connections. Past it a new one gets 503 `busy`.
const MAX_CONNECTIONS: usize = 16;
/// Time for a whole request head, from accept.
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);
/// Time for 1 store read, connect included, and for 1 block.
const DEADLINE: Duration = Duration::from_secs(10);

/// On every response, the connection's own errors included.
const HEADERS: &[(&str, &str)] = &[
    (
        "Content-Security-Policy",
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
         connect-src 'self'; worker-src 'none'; base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'",
    ),
    ("X-Content-Type-Options", "nosniff"),
    ("Referrer-Policy", "no-referrer"),
    ("Cache-Control", "no-store"),
    ("Cross-Origin-Resource-Policy", "same-origin"),
];

/// The page files, served without the secret. They hold no data.
const PAGES: [(&str, &str, &str); 4] = [
    ("/", "text/html; charset=utf-8", include_str!("../studio/index.html")),
    ("/graph.js", "text/javascript; charset=utf-8", include_str!("../studio/graph.js")),
    ("/app.js", "text/javascript; charset=utf-8", include_str!("../studio/app.js")),
    ("/app.css", "text/css; charset=utf-8", include_str!("../studio/app.css")),
];

/// Read routes forwarded to the store, at the same path without `/api`. Never a write route.
const READS: [&str; 10] = [
    "/api/v1/sessions",
    "/api/v1/records",
    "/api/v1/window",
    "/api/v1/search",
    "/api/v1/facts/list",
    "/api/v1/facts/get",
    "/api/v1/facts/history",
    "/api/v1/stats",
    "/api/v1/pause",
    "/api/metrics",
];

/// A write route, registered only with `--allow-forget`.
const FORGET: &str = "/api/forget";
/// The other write routes, a fact edit and a pause switch. Registered with [`FORGET`] by the
/// same flag.
const EDIT: &str = "/api/fact";
const PAUSE: &str = "/api/pause";
/// The agent every studio edit and pause switch is written as.
const EDIT_AGENT: &str = "studio";
/// Most body bytes of a write. Every other request has no body.
const WRITE_BODY_BYTES: u64 = 64 << 10;
/// Most sessions in 1 forget. A fact key goes alone.
const MAX_FORGET_SESSIONS: usize = 100;

/// Where a request that passed the checks goes.
enum Route {
    /// A page file: its content type and text.
    Page(&'static str, &'static str),
    /// A store read, by its path in [`READS`].
    Read(&'static str),
    /// `/api/block`.
    Block,
    /// `/api/info`.
    Info,
    /// `POST /api/forget`, only with `--allow-forget`.
    Forget,
    /// `POST /api/fact`, only with `--allow-forget`.
    Edit,
    /// `POST /api/pause`, only with `--allow-forget`.
    Pause,
}

struct Studio {
    /// Held only while connecting, which may start the home server.
    launch: Mutex<Launch>,
    token: Token,
    kind: StoreKind,
    tenant: Option<String>,
    home: Option<PathBuf>,
    secret: String,
    /// `127.0.0.1:<port>`, the only `Host` accepted.
    host: String,
    /// `http://127.0.0.1:<port>`, the only `Origin` accepted.
    origin: String,
    /// `--allow-forget`: registers `POST /api/forget`, `POST /api/fact` and `POST /api/pause`.
    forget: bool,
}

/// Runs `atticdb studio` until it is killed. Returns exit code 1 when it cannot start.
pub fn start(mut flags: HashMap<String, String>) -> u8 {
    let open = flags.remove("--no-open").is_none();
    let forget = flags.remove("--allow-forget").is_some();
    let Err(message) = run(flags, open, forget);
    let _ = writeln!(io::stderr(), "atticdb: {message}");
    1
}

fn run(mut flags: HashMap<String, String>, open: bool, forget: bool) -> Result<Infallible, String> {
    let Store { launch, token, kind, tenant, home } = StoreFlags::take(&mut flags)?.open(true)?;
    let launch = Mutex::new(launch);
    probe(&launch)?;
    let listener = crate::listen::bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
    let listener = listener.map_err(|error| error.to_string())?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let secret = crate::random_hex(16);
    let secret = secret.map_err(crate::platform::no_random)?;
    let url = format!("http://127.0.0.1:{port}/#k={secret}");
    // 1 write, so a reader never sees half of a line.
    let mut stdout = io::stdout();
    let on = if forget {
        "atticdb studio: forget, fact edits and pause switches are on (--allow-forget).\n"
    } else {
        ""
    };
    let lines = format!("atticdb studio: {url}\n{on}Press Ctrl-C to stop.\n");
    let _ = stdout.write_all(lines.as_bytes()).and_then(|()| stdout.flush());
    if open {
        if let Err(error) = open_page(&url) {
            not_opened(&error);
        }
    }
    let (host, origin) = (format!("127.0.0.1:{port}"), format!("http://127.0.0.1:{port}"));
    let studio = Studio { launch, token, kind, tenant, home, secret, host, origin, forget };
    serve(listener, Arc::new(studio))
}

/// `GET /healthz` once, without the token. Fails unless the store answers 200.
fn probe(launch: &Mutex<Launch>) -> Result<(), String> {
    let reply = get(launch, "/healthz", None, Instant::now() + DEADLINE);
    let reply = reply.map_err(|error| format!("cannot reach the store: {error}"))?;
    if reply.status == 200 {
        return Ok(());
    }
    let health: Value = serde_json::from_slice(&reply.body).unwrap_or_default();
    let status = health["status"].as_str().map(|text| format!(" {text:?}")).unwrap_or_default();
    Err(format!("the store answered /healthz with {}{status}", reply.status))
}

/// Sends 1 `GET` to the store by `deadline`, connect included.
fn get(
    launch: &Mutex<Launch>,
    target: &str,
    token: Option<&Token>,
    deadline: Instant,
) -> io::Result<ClientResponse> {
    // The lock is held only while connecting. The exchange runs outside it.
    let (mut stream, host) = {
        let mut launch = launch.lock().unwrap_or_else(PoisonError::into_inner);
        launch.connect(deadline)?
    };
    let auth = token.map(|token| format!("Bearer {}", token.expose()));
    let mut headers = vec![("Host", host.as_str())];
    headers.extend(auth.as_deref().map(|auth| ("Authorization", auth)));
    http::exchange(&mut *stream, "GET", target, &headers, &[], deadline, api::MAX_RESPONSE_BYTES)
}

/// Why a [`post`] got no answer.
enum Lost {
    /// Connect failed, so nothing was sent.
    NotSent(io::Error),
    /// The request may have been sent.
    Unknown(io::Error),
}

/// Sends 1 `POST` of a JSON `body` to the store with the token, by `deadline`.
fn post(
    launch: &Mutex<Launch>,
    target: &str,
    token: &Token,
    body: &[u8],
    deadline: Instant,
) -> Result<ClientResponse, Lost> {
    let (mut stream, host) = {
        let mut launch = launch.lock().unwrap_or_else(PoisonError::into_inner);
        launch.connect(deadline).map_err(Lost::NotSent)?
    };
    let auth = format!("Bearer {}", token.expose());
    let headers = [
        ("Host", host.as_str()),
        ("Authorization", auth.as_str()),
        ("Content-Type", "application/json"),
    ];
    let max = api::MAX_RESPONSE_BYTES;
    http::exchange(&mut *stream, "POST", target, &headers, body, deadline, max)
        .map_err(Lost::Unknown)
}

/// Writes a 0600 redirect page to `url` in the home directory and opens it in the browser.
/// The secret is never in a process argument, where `ps` would show it.
#[cfg(unix)]
fn open_page(url: &str) -> Result<(), String> {
    let dir = crate::home::dir()?;
    crate::listen::owned_dir(&dir, 0o077)?;
    let page = dir.join("studio.html");
    let hex = crate::random_hex(8).map_err(crate::platform::no_random)?;
    let tmp = dir.join(format!(".studio.html.{hex}"));
    let html = format!(
        "<!doctype html>\n<meta charset=\"utf-8\">\n<title>AtticDB studio</title>\n\
         <meta http-equiv=\"refresh\" content=\"0;url={url}\">\n\
         <a href=\"{url}\">Open AtticDB studio</a>\n"
    );
    let mut options = std::fs::OpenOptions::new();
    let written = options.write(true).create_new(true).mode(0o600).open(&tmp);
    let written = written.and_then(|mut file| file.write_all(html.as_bytes()));
    if let Err(error) = written.and_then(|()| std::fs::rename(&tmp, &page)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {error}", page.display()));
    }
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let mut command = Command::new(program);
    command
        .arg(&page)
        // The browser it starts gets this environment, and a token there may be live.
        .env_remove(crate::client::TOKEN_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own process group, so Ctrl-C here does not stop a browser it starts.
        .process_group(0);
    // Tests put a fake opener on PATH, which may still be busy from its write.
    let mut child = crate::spawn(&mut command).map_err(|error| format!("{program}: {error}"))?;
    // Snap browsers, Ubuntu's default, cannot read hidden folders such as ~/.local/share.
    // xdg-open still exits 0, so only the browser shows the error.
    if cfg!(target_os = "linux") {
        let hint = "atticdb studio: if the browser shows an error, open the link above.";
        let _ = writeln!(io::stderr(), "{hint}");
    }
    let reap = move || match child.wait() {
        Ok(status) if !status.success() => not_opened(&format!("{program} exited: {status}")),
        _ => {}
    };
    let _ = std::thread::Builder::new().name("atticdb-open".into()).spawn(reap);
    Ok(())
}

/// Writes the redirect page as on Unix, then opens it with `explorer.exe`. No shell parses
/// the path, so a `&` or `^` in it stays literal. `cmd /C start` would parse them.
#[cfg(windows)]
fn open_page(url: &str) -> Result<(), String> {
    let dir = crate::home::dir()?;
    crate::listen::owned_dir(&dir, 0o077)?;
    let page = dir.join("studio.html");
    let hex = crate::random_hex(8).map_err(crate::platform::no_random)?;
    let tmp = dir.join(format!(".studio.html.{hex}"));
    let html = format!(
        "<!doctype html>\n<meta charset=\"utf-8\">\n<title>AtticDB studio</title>\n\
         <meta http-equiv=\"refresh\" content=\"0;url={url}\">\n\
         <a href=\"{url}\">Open AtticDB studio</a>\n"
    );
    let written = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp);
    let written = written.and_then(|mut file| file.write_all(html.as_bytes()));
    if let Err(error) = written.and_then(|()| std::fs::rename(&tmp, &page)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {error}", page.display()));
    }
    let mut command = Command::new(crate::platform::system_program("explorer.exe"));
    command
        .arg(&page)
        // The browser it starts gets this environment, and a token there may be live.
        .env_remove(crate::client::TOKEN_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::platform::no_window(&mut command);
    let mut child = crate::spawn(&mut command).map_err(|error| format!("explorer: {error}"))?;
    // explorer.exe exits 1 even when it opened the page, so its status tells nothing.
    let reap = move || drop(child.wait());
    let _ = std::thread::Builder::new().name("atticdb-open".into()).spawn(reap);
    Ok(())
}

fn not_opened(why: &str) {
    let _ = writeln!(io::stderr(), "atticdb studio: cannot open a browser ({why}). Open the link.");
}

/// Accepts connections until the process is killed, 1 thread each.
fn serve(listener: TcpListener, studio: Arc<Studio>) -> ! {
    let open = Arc::new(AtomicUsize::new(0));
    loop {
        let Ok((stream, _)) = listener.accept() else {
            // Such as running out of file descriptors. Back off instead of spinning.
            std::thread::sleep(Duration::from_millis(10));
            continue;
        };
        // Only this thread adds, so the count never passes the cap.
        if open.load(Ordering::Acquire) >= MAX_CONNECTIONS {
            busy(stream);
            continue;
        }
        // A response is written as a head and a body, so do not hold the body back.
        let _ = stream.set_nodelay(true);
        open.fetch_add(1, Ordering::AcqRel);
        let (slot, studio) = (Slot(open.clone()), studio.clone());
        // When the spawn fails, the slot and the stream are dropped with the closure.
        let _ = std::thread::Builder::new().name("atticdb-studio".into()).spawn(move || {
            let _slot = slot;
            studio.connection(stream);
        });
    }
}

/// An open connection, counted until dropped.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Answers 503 `busy` on accept without reading, and closes without lingering.
fn busy(mut stream: TcpStream) {
    let deadline = Instant::now() + Duration::from_secs(1);
    let _ = http::write_response(&mut stream, &error(503, "busy"), true, deadline);
    let _ = stream.shutdown(Shutdown::Both);
}

impl Studio {
    /// Serves 1 request, then closes. The head must arrive within 5 s, and bodies are refused.
    fn connection(&self, stream: TcpStream) {
        let limits = Limits {
            head_timeout: HEAD_TIMEOUT,
            body_bytes: if self.forget { WRITE_BODY_BYTES } else { 0 },
            max_requests: 1,
            headers: HEADERS,
            ..Limits::default()
        };
        let mut conn = ServerConn::new(stream, limits);
        let Some((request, route)) = conn.next_request(|head| self.check(head)) else { return };
        let started = Instant::now();
        let response = match route {
            Route::Page(content_type, text) => answer(200, content_type, text.as_bytes().to_vec()),
            Route::Info => json(200, &self.info()),
            Route::Block => self.block(&request.head.target),
            Route::Read(path) => self.read(path, &request.head.target),
            Route::Forget => self.forget(request.body),
            Route::Edit => self.edit(request.body),
            Route::Pause => self.pause(request.body),
        };
        let _ = conn.respond(&response);
        // Only allowlisted paths get here, so the line holds no query and no secret.
        if response.status >= 500 {
            let (method, path) = (&request.head.method, request.head.path());
            let (status, ms) = (response.status, started.elapsed().as_secs_f64() * 1000.0);
            let _ = writeln!(io::stderr(), "atticdb studio: {method} {path} {status} {ms:.3}ms");
        }
    }

    /// In order: `Host`, `Origin`, the method, `Sec-Fetch-Site` for a write, then the secret for
    /// `/api/` and `Content-Type` for a write. Returns the route, or the error to answer.
    fn check(&self, head: &Head) -> Result<Route, Response> {
        let path = head.path();
        // Only with --allow-forget. Without it, the write paths are paths like any other.
        let write = self.forget && [FORGET, EDIT, PAUSE].contains(&path);
        let own = self.origin.as_bytes();
        let mut origins = head.headers("origin");
        let origin = if write && head.method == "POST" {
            // A write needs exactly 1 `Origin`, the studio's own.
            matches!((origins.next(), origins.next()), (Some(origin), None) if origin == own)
        } else {
            origins.all(|origin| origin == own)
        };
        if head.header("host") != Some(self.host.as_bytes()) || !origin {
            return Err(error(403, "forbidden"));
        }
        if head.method != if write { "POST" } else { "GET" } {
            return Err(error(405, "method_not_allowed"));
        }
        if write && !head.headers("sec-fetch-site").all(|site| site == b"same-origin") {
            return Err(error(403, "forbidden"));
        }
        if let Some(&(_, content_type, text)) = PAGES.iter().find(|(page, ..)| *page == path) {
            return Ok(Route::Page(content_type, text));
        }
        if !path.starts_with("/api/") {
            return Err(error(404, "not_found"));
        }
        if !self.authorized(head) {
            return Err(error(401, "unauthorized"));
        }
        if write {
            // A type a form can't send, so a browser must ask first, and the studio never answers.
            let mut types = head.headers("content-type");
            let json = matches!((types.next(), types.next()), (Some(b"application/json"), None));
            return match (json, path) {
                (false, _) => Err(error(415, "unsupported_media_type")),
                (true, FORGET) => Ok(Route::Forget),
                (true, EDIT) => Ok(Route::Edit),
                (true, _) => Ok(Route::Pause),
            };
        }
        match path {
            "/api/info" => Ok(Route::Info),
            "/api/block" => Ok(Route::Block),
            _ => READS.into_iter().find(|read| *read == path).map(Route::Read).ok_or_else(|| {
                // `/api/v1/append` and every other write end here.
                error(404, "not_found")
            }),
        }
    }

    /// Whether exactly 1 `X-Atticdb-Studio` header holds the secret. After an exact length
    /// check, all 32 bytes are compared in constant time.
    fn authorized(&self, head: &Head) -> bool {
        let mut values = head.headers("x-atticdb-studio");
        let (Some(value), None) = (values.next(), values.next()) else { return false };
        let secret = self.secret.as_bytes();
        if value.len() != secret.len() {
            return false;
        }
        // `black_box` keeps the compiler from turning this into an early exit.
        let diff = value.iter().zip(secret).fold(0, |diff, (a, b)| black_box(diff | (a ^ b)));
        diff == 0
    }

    fn info(&self) -> Value {
        let store = match self.kind {
            StoreKind::Home => "home",
            StoreKind::DataDir => "data_dir",
            StoreKind::Url => "url",
        };
        let home = self.home.as_ref().map(|home| home.to_string_lossy());
        let version = crate::VERSION;
        let (tenant, forget) = (&self.tenant, self.forget);
        let apps = Harness::ALL.map(|app| json!({"agent": app.agent(), "title": app.title()}));
        let shell = json!({"agent": crate::client::DEFAULT_AGENT, "title": "Shell verbs"});
        let apps: Vec<Value> = apps.into_iter().chain([shell]).collect();
        json!({"version": version, "tenant": tenant, "store": store, "home": home,
               "forget": forget, "apps": apps})
    }

    /// `POST /api/pause`: sends 1 switch as `POST /v1/pause` with the token, as `studio`. 1
    /// stderr line, with no agent name: `pause every app`, or `pause 1 app`, and the outcome.
    fn pause(&self, body: Vec<u8>) -> Response {
        let mut switch = match pause_body(&body) {
            Ok(switch) => switch,
            Err(message) => {
                let _ = writeln!(io::stderr(), "atticdb studio: pause refused (400)");
                return json(400, &json!({"error": "invalid_input", "message": message}));
            }
        };
        drop(body);
        let what = if switch.get("all").is_some() { "every app" } else { "1 app" };
        let verb = if switch["paused"] == true { "pause" } else { "resume" };
        switch["by"] = json!(EDIT_AGENT);
        let body = switch.to_string().into_bytes();
        let deadline = Instant::now() + DEADLINE;
        let result = write_result(post(&self.launch, "/v1/pause", &self.token, &body, deadline));
        let outcome = result["outcome"].as_str().unwrap_or("unknown").replace('_', " ");
        let why = result["error"].as_str().map(|error| format!(" ({error})")).unwrap_or_default();
        let _ = writeln!(io::stderr(), "atticdb studio: {verb} {what}: {outcome}{why}");
        json(200, &result)
    }

    /// `POST /api/forget`: sends each item, in order, as `POST /v1/forget` with the token. It
    /// stops at the first item not committed and marks the rest `not_sent`. 1 stderr line,
    /// with counts only.
    fn forget(&self, body: Vec<u8>) -> Response {
        let items = match forgets(&body) {
            Ok(items) => items,
            Err(message) => {
                let _ = writeln!(io::stderr(), "atticdb studio: forget refused (400)");
                return json(400, &json!({"error": "invalid_input", "message": message}));
            }
        };
        drop(body);
        let mut results = Vec::with_capacity(items.len());
        let mut stopped = false;
        for item in &items {
            if stopped {
                results.push(json!({"outcome": "not_sent"}));
                continue;
            }
            let body = item.to_string().into_bytes();
            let reply =
                post(&self.launch, "/v1/forget", &self.token, &body, Instant::now() + DEADLINE);
            let result = write_result(reply);
            stopped = result["outcome"] != "committed";
            results.push(result);
        }
        let mut counts = [0; 4];
        for result in &results {
            let names = ["committed", "not_committed", "unknown", "not_sent"];
            let at = names.iter().position(|name| result["outcome"] == *name);
            counts[at.unwrap_or(2)] += 1;
        }
        let what = match (items[0].get("key").is_some(), items.len()) {
            (true, _) => "1 fact key".to_owned(),
            (false, 1) => "1 session".to_owned(),
            (false, many) => format!("{many} sessions"),
        };
        let [committed, not, unknown, unsent] = counts;
        let _ = writeln!(
            io::stderr(),
            "atticdb studio: forget {what}: {committed} committed, {not} not committed, \
             {unknown} unknown, {unsent} not sent"
        );
        json(200, &json!({"results": results}))
    }

    /// `POST /api/fact`: sends 1 fact revision as `POST /v1/facts/put` with the token, as agent
    /// `studio`. `if_lsn` makes it conditional, so a change since the page read the key is a
    /// conflict, never overwritten. Secrets in the content are redacted first, as on every
    /// write. The current meta is copied from the store, so the page never round-trips it: a
    /// browser reads a u64 past 2^53 as a rounded double. 1 stderr line, with the outcome only.
    fn edit(&self, body: Vec<u8>) -> Response {
        let mut fact = match edit_body(&body) {
            Ok(fact) => fact,
            Err(message) => {
                let _ = writeln!(io::stderr(), "atticdb studio: edit refused (400)");
                return json(400, &json!({"error": "invalid_input", "message": message}));
            }
        };
        drop(body);
        let hidden = crate::client::redact(&mut fact);
        let mut result = match self.current_meta(fact["key"].as_str().unwrap_or_default()) {
            Ok(meta) => {
                if !meta.is_null() {
                    fact["meta"] = meta;
                }
                let body = fact.to_string().into_bytes();
                drop(fact);
                let deadline = Instant::now() + DEADLINE;
                write_result(post(&self.launch, "/v1/facts/put", &self.token, &body, deadline))
            }
            Err(not_sent) => not_sent,
        };
        if result["outcome"] == "committed" && !hidden.is_empty() {
            result["redacted"] = json!(hidden);
        }
        let outcome = result["outcome"].as_str().unwrap_or("unknown").replace('_', " ");
        let why = result["error"].as_str().map(|error| format!(" ({error})")).unwrap_or_default();
        let _ = writeln!(io::stderr(), "atticdb studio: edit 1 fact key: {outcome}{why}");
        json(200, &result)
    }

    /// The meta of `key`'s current value, exactly as the store holds it, or null. When the
    /// value changed since the page read it, the put that follows conflicts, so a newer meta
    /// is never written. Fails with a `not_sent` result when the read fails.
    fn current_meta(&self, key: &str) -> Result<Value, Value> {
        let target = format!("/v1/facts/get?key={}", crate::client::encode(key));
        let not_sent = |error: &str, message: String| json!({"outcome": "not_sent", "error": error, "message": message});
        match get(&self.launch, &target, Some(&self.token), Instant::now() + DEADLINE) {
            Ok(reply) if reply.status == 200 => {
                match serde_json::from_slice::<Value>(&reply.body) {
                    Ok(mut body) => Ok(body["fact"]["meta"].take()),
                    Err(_) => Err(not_sent("bad_reply", "the store's fact was not JSON".into())),
                }
            }
            Ok(reply) if reply.status == 401 => {
                Err(not_sent("store_unauthorized", "the store refused the studio's token".into()))
            }
            Ok(reply) => {
                let message = format!("reading the fact answered {}", reply.status);
                Err(not_sent("store_read", message))
            }
            Err(failure) if failure.kind() == io::ErrorKind::TimedOut => {
                Err(not_sent("store_timeout", failure.to_string()))
            }
            Err(failure) => Err(not_sent("store_unreachable", failure.to_string())),
        }
    }

    /// Forwards `GET <target without /api>` with the token. The store's status and body come
    /// back unchanged, but a 401 becomes 502 `store_unauthorized`. So a 401 from the studio
    /// always means a wrong secret. 504 when the deadline passed, else 502 when the store failed.
    fn read(&self, path: &str, target: &str) -> Response {
        let Some(target) = target.strip_prefix("/api") else { return error(404, "not_found") };
        let content_type =
            if path == "/api/metrics" { "text/plain; version=0.0.4" } else { "application/json" };
        match get(&self.launch, target, Some(&self.token), Instant::now() + DEADLINE) {
            Ok(reply) if reply.status == 401 => {
                let message = "the store refused the studio's token";
                json(502, &json!({"error": "store_unauthorized", "message": message}))
            }
            Ok(reply) => answer(reply.status, content_type, reply.body),
            Err(failure) if failure.kind() == io::ErrorKind::TimedOut => {
                error(504, "store_timeout")
            }
            Err(failure) => {
                json(502, &json!({"error": "store_unreachable", "message": failure.to_string()}))
            }
        }
    }

    /// The chat-start block for `?repo=`, built by the hook's own code. The hook reads only
    /// the home, so this answers only when the studio uses the home too. `from` names the key
    /// prefixes the block read facts from, at most `facts_per_prefix` each. It is empty for
    /// the first-run hint and when there is no block.
    fn block(&self, target: &str) -> Response {
        if self.kind != StoreKind::Home {
            return error(404, "not_home");
        }
        let repo = api::params(target).and_then(|mut params| {
            let repo = params.remove("repo").filter(|repo| (1..=255).contains(&repo.len()));
            match (repo, params.is_empty()) {
                (Some(repo), true) => Ok(repo),
                _ => Err("pass only repo, 1 to 255 bytes".to_owned()),
            }
        });
        let repo = match repo {
            Ok(repo) => repo,
            Err(message) => {
                return json(400, &json!({"error": "invalid_input", "message": message}))
            }
        };
        match crate::hook::block_for(&repo, Instant::now() + DEADLINE) {
            Ok(block) => {
                let chars = block.as_ref().map_or(0, |block| block.chars().count());
                let (max, each) = (crate::hook::MAX_BLOCK, crate::hook::FACTS);
                let from = match &block {
                    Some(block) if *block != crate::hook::first_run(&repo) => {
                        crate::hook::prefixes(&repo).to_vec()
                    }
                    _ => vec![],
                };
                let reply = json!({"repo": repo, "block": block, "chars": chars, "max": max,
                                   "from": from, "facts_per_prefix": each});
                json(200, &reply)
            }
            Err(message) => json(502, &json!({"error": "store_unreachable", "message": message})),
        }
    }
}

/// Parses a forget: `"confirm": "hide"` and 1 to 100 session items, or 1 fact-key item alone.
/// Each item has a 32-hex `idem_key` and an `up_to_lsn` from 1. Returns the store's bodies.
fn forgets(body: &[u8]) -> Result<Vec<Value>, String> {
    let Ok(Value::Object(mut fields)) = serde_json::from_slice(body) else {
        return Err("body must be a JSON object".into());
    };
    if fields.remove("confirm") != Some(json!("hide")) {
        return Err("confirm must be \"hide\"".into());
    }
    let Some(Value::Array(items)) = fields.remove("forgets") else {
        return Err("forgets must be an array".into());
    };
    if !fields.is_empty() {
        return Err("pass only confirm and forgets".into());
    }
    if !(1..=MAX_FORGET_SESSIONS).contains(&items.len()) {
        return Err("forgets holds 1 to 100 items".into());
    }
    let items = items.into_iter().map(forget_item).collect::<Result<Vec<_>, _>>()?;
    if items.len() > 1 && items.iter().any(|item| item.get("key").is_some()) {
        return Err("forget 1 to 100 sessions, or 1 fact key alone".into());
    }
    Ok(items)
}

/// The retry key the page made: 32 lowercase hex.
fn retry_key(idem: Option<Value>) -> Result<String, String> {
    let hex =
        |key: &&str| key.len() == 32 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    match idem.as_ref().and_then(Value::as_str).filter(hex) {
        Some(idem) => Ok(idem.to_owned()),
        None => Err("idem_key must be 32 lowercase hex characters".into()),
    }
}

/// 1 item as the store's `POST /v1/forget` body.
fn forget_item(item: Value) -> Result<Value, String> {
    let Value::Object(mut fields) = item else { return Err("each item must be an object".into()) };
    let idem = retry_key(fields.remove("idem_key"))?;
    let up_to_lsn = fields.remove("up_to_lsn").and_then(|lsn| lsn.as_u64()).filter(|lsn| *lsn > 0);
    let Some(up_to_lsn) = up_to_lsn else {
        return Err("up_to_lsn must be a whole number from 1".into());
    };
    let (session, key) = (fields.remove("session"), fields.remove("key"));
    let mut body = match (session, key, fields.is_empty()) {
        (Some(Value::Object(session)), None, true) => {
            let names = (session.get("agent"), session.get("session"), session.len());
            let (Some(Value::String(agent)), Some(Value::String(name)), 2) = names else {
                return Err("session must be {agent, session}, 2 strings".into());
            };
            json!({"session": {"agent": agent, "session": name}})
        }
        (None, Some(Value::String(key)), true) if !key.is_empty() => json!({"key": key}),
        _ => return Err("each item needs idem_key, up_to_lsn, and session or key".into()),
    };
    body["idem_key"] = json!(idem);
    body["up_to_lsn"] = json!(up_to_lsn);
    Ok(body)
}

/// Parses an edit: `key`, `content`, `if_lsn` from 0 and a 32-hex `idem_key`. No `meta`: the
/// studio copies it from the store. Returns the store's `POST /v1/facts/put` body, as agent
/// `studio`.
fn edit_body(body: &[u8]) -> Result<Value, String> {
    let Ok(Value::Object(mut fields)) = serde_json::from_slice(body) else {
        return Err("body must be a JSON object".into());
    };
    let idem = retry_key(fields.remove("idem_key"))?;
    let if_lsn = fields.remove("if_lsn").and_then(|lsn| lsn.as_u64());
    let Some(if_lsn) = if_lsn else { return Err("if_lsn must be a whole number".into()) };
    let key = match fields.remove("key") {
        Some(Value::String(key)) if !key.is_empty() => key,
        _ => return Err("key must be a string of 1 or more bytes".into()),
    };
    let Some(Value::String(content)) = fields.remove("content") else {
        return Err("content must be a string".into());
    };
    if !fields.is_empty() {
        return Err("pass only key, content, if_lsn and idem_key".into());
    }
    Ok(json!({"key": key, "content": content, "agent": EDIT_AGENT, "idem_key": idem,
              "if_lsn": if_lsn}))
}

/// Parses a pause switch: `paused`, a 32-hex `idem_key`, and `agent` of 1 to 255 bytes or
/// `"all": true`. No `by`: the studio writes as `studio`. Returns the store's body without it.
fn pause_body(body: &[u8]) -> Result<Value, String> {
    let Ok(Value::Object(mut fields)) = serde_json::from_slice(body) else {
        return Err("body must be a JSON object".into());
    };
    let idem = retry_key(fields.remove("idem_key"))?;
    let Some(Value::Bool(paused)) = fields.remove("paused") else {
        return Err("paused must be true or false".into());
    };
    let mut switch = match (fields.remove("agent"), fields.remove("all")) {
        (Some(Value::String(agent)), None) if (1..=255).contains(&agent.len()) => {
            json!({"agent": agent})
        }
        (None, Some(Value::Bool(true))) => json!({"all": true}),
        _ => return Err("pass agent, 1 to 255 bytes, or all: true".into()),
    };
    if !fields.is_empty() {
        return Err("pass only agent or all, paused and idem_key".into());
    }
    switch["paused"] = json!(paused);
    switch["idem_key"] = json!(idem);
    Ok(switch)
}

/// What the page gets for 1 forwarded write: the store's body when it names an outcome.
/// Nothing sent is `not_sent`, and an answer that may have been lost is `unknown`.
fn write_result(reply: Result<ClientResponse, Lost>) -> Value {
    match reply {
        Ok(reply) if reply.status == 401 => {
            let message = "the store refused the studio's token";
            json!({"outcome": "not_committed", "error": "store_unauthorized", "message": message})
        }
        Ok(reply) => match serde_json::from_slice::<Value>(&reply.body) {
            Ok(body) if body["outcome"].as_str().and_then(crate::outcome::parse).is_some() => body,
            _ => {
                let message = format!("the store answered {} with no outcome", reply.status);
                json!({"outcome": "unknown", "error": "bad_reply", "message": message})
            }
        },
        Err(Lost::NotSent(failure)) => {
            let message = failure.to_string();
            json!({"outcome": "not_sent", "error": "store_unreachable", "message": message})
        }
        Err(Lost::Unknown(failure)) if failure.kind() == io::ErrorKind::TimedOut => {
            json!({"outcome": "unknown", "error": "store_timeout"})
        }
        Err(Lost::Unknown(failure)) => {
            let message = failure.to_string();
            json!({"outcome": "unknown", "error": "store_unreachable", "message": message})
        }
    }
}

/// A response with the browser headers.
fn answer(status: u16, content_type: &'static str, body: Vec<u8>) -> Response {
    Response { status, body, content_type, headers: http::owned(HEADERS), _held: None }
}

fn json(status: u16, body: &Value) -> Response {
    answer(status, "application/json", body.to_string().into_bytes())
}

/// `{"error": <error>}`.
fn error(status: u16, error: &str) -> Response {
    json(status, &json!({"error": error}))
}
