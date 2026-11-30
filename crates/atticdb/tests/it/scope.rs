//! Scoped tokens (design 0013): every store route for each role, over loopback TCP.

use crate::support::{
    serve_scoped, sim_engine, team, Dir, Running, ALICE, READER, SANDBOX, TOKEN_A, WIDE,
};
use atticdb_tape::SimDisk;
use serde_json::{json, Value};

/// What a sandbox token must never see. Every record outside its scope holds 1 of these.
const OUTSIDE: [&str; 8] =
    ["SECRET", "user/", "team/", "repo/", "kb/", "run-43", "hidden-s", "repo-r"];

/// A server for tenant `a` with the [`team`] tokens, and the records of [`seed`].
struct Store {
    running: Running,
    _dir: Dir,
}

impl Store {
    fn start() -> Self {
        let dir = Dir::new();
        let running = serve_scoped(sim_engine(&SimDisk::new(4), |_| {}), &dir, &team());
        let store = Self { running, _dir: dir };
        store.seed();
        store
    }

    fn call(&self, token: &str, method: &str, target: &str, body: Option<&Value>) -> (u16, Value) {
        self.running.vias[0].call(Some("127.0.0.1"), Some(token), method, target, body)
    }

    fn get(&self, token: &str, target: &str) -> (u16, Value) {
        self.call(token, "GET", target, None)
    }

    fn post(&self, token: &str, path: &str, body: &Value) -> (u16, Value) {
        self.call(token, "POST", path, Some(body))
    }

    /// Facts under every top folder and 3 sessions, written with the owner token. Each holds
    /// `zebra`. Those outside the sandbox's scope hold `SECRET` too.
    fn seed(&self) {
        let facts = [
            ("user/alice/style", "alice SECRET zebra"),
            ("user/bob/style", "bob SECRET zebra"),
            ("team/deploy", "team SECRET zebra"),
            ("repo/r/tests", "repo SECRET zebra"),
            ("kb/x", "kb SECRET zebra"),
            ("sandbox/run-42/task", "task zebra"),
            ("sandbox/run-43/task", "other SECRET zebra"),
        ];
        for (key, content) in facts {
            let (status, body) = self.post(TOKEN_A, "/v1/facts/put", &put(key, content, key));
            assert_eq!(status, 200, "{key}: {body}");
        }
        let turns = [
            ("copilot", "repo-r", "note SECRET zebra"),
            ("copilot", "hidden-s", "hidden SECRET zebra"),
            ("harness", "run-42", "run zebra"),
        ];
        for (agent, session, content) in turns {
            let body = append(agent, session, content, &format!("seed {session}"));
            let (status, body) = self.post(TOKEN_A, "/v1/append", &body);
            assert_eq!(status, 200, "{session}: {body}");
        }
    }
}

fn put(key: &str, content: &str, idem: &str) -> Value {
    json!({"key": key, "content": content, "idem_key": idem})
}

fn append(agent: &str, session: &str, content: &str, idem: &str) -> Value {
    json!({"agent": agent, "session": session, "idem_key": idem,
           "turns": [{"role": "user", "content": content}]})
}

fn query(text: &str) -> String {
    text.replace('/', "%2F")
}

/// 1 write: its name, the token, the path, the body, and what a refusal's message names. `None`
/// for a write that commits.
type Case<'a> = (&'a str, &'a str, &'a str, Value, Option<&'a [&'a str]>);

/// Each write route for each role: allowed, or 403 `out_of_scope` naming the token and the
/// patterns it may write, with nothing written.
#[test]
fn each_role_writes_only_its_scope() {
    let store = Store::start();
    let lsn = |key: &str| store.get(TOKEN_A, &format!("/v1/facts/get?key={}", query(key))).1;
    let lsn = |key: &str| lsn(key)["fact"]["lsn"].as_u64().unwrap();
    let (bob_lsn, repo_lsn) = (lsn("user/bob/style"), lsn("repo/r/tests"));
    let (_, own) = store.post(ALICE, "/v1/append", &append("copilot", "repo-r", "mine", "own"));
    let own = own["first_lsn"].as_u64().unwrap();
    let forget = |selector: Value, idem: &str| {
        let mut body = selector;
        body["idem_key"] = json!(idem);
        body
    };
    let pause = |idem: &str| json!({"all": true, "paused": true, "idem_key": idem});
    let session = json!({"session": {"agent": "copilot", "session": "repo-r"}});
    let sandbox_session = json!({"session": {"agent": "sandbox", "session": "run-42"}});
    let cases: Vec<Case> = vec![
        ("alice appends", ALICE, "/v1/append", append("copilot", "repo-r", "hi", "a1"), None),
        ("alice puts her key", ALICE, "/v1/facts/put", put("user/alice/editor", "vim", "a2"), None),
        ("alice puts a team key", ALICE, "/v1/facts/put", put("team/oncall", "alice", "a3"), None),
        ("alice puts a kb key", ALICE, "/v1/facts/put", put("kb/deploys", "x", "a4"), None),
        (
            "alice puts bob's key",
            ALICE,
            "/v1/facts/put",
            put("user/bob/editor", "emacs", "a5"),
            Some(&["token alice", "user/bob/editor", "user/alice/*, repo/*, team/*, kb/*"]),
        ),
        (
            "alice deletes bob's key",
            ALICE,
            "/v1/facts/delete",
            json!({"key": "user/bob/style", "idem_key": "a6"}),
            Some(&["user/bob/style"]),
        ),
        (
            "alice swaps bob's key",
            ALICE,
            "/v1/facts/put",
            json!({"key": "user/bob/style", "content": "x", "idem_key": "a7", "if_lsn": bob_lsn}),
            Some(&["user/bob/style"]),
        ),
        (
            "alice swaps a repo key",
            ALICE,
            "/v1/facts/put",
            json!({"key": "repo/r/tests", "content": "y", "idem_key": "a8", "if_lsn": repo_lsn}),
            None,
        ),
        (
            "alice saves a file ref",
            ALICE,
            "/v1/facts/put",
            put("file/home/alice/a.png", "a picture", "a9"),
            Some(&["file/home/alice/a.png"]),
        ),
        (
            "alice forgets her key",
            ALICE,
            "/v1/forget",
            forget(json!({"key": "user/alice/editor"}), "a10"),
            None,
        ),
        (
            "alice forgets bob's key",
            ALICE,
            "/v1/forget",
            forget(json!({"key": "user/bob/style"}), "a11"),
            Some(&["user/bob/style"]),
        ),
        (
            "alice forgets a session",
            ALICE,
            "/v1/forget",
            forget(session.clone(), "a12"),
            Some(&["may not forget a session", "owner token"]),
        ),
        (
            "alice forgets her own turn by LSN",
            ALICE,
            "/v1/forget",
            forget(json!({"lsns": [own]}), "a13"),
            Some(&["may not forget by LSN"]),
        ),
        ("alice pauses", ALICE, "/v1/pause", pause("a14"), Some(&["pause", "owner token"])),
        (
            "reader appends",
            READER,
            "/v1/append",
            append("copilot", "repo-r", "hi", "r1"),
            Some(&["token reader may not append", "It only reads"]),
        ),
        (
            "reader puts",
            READER,
            "/v1/facts/put",
            put("team/x", "x", "r2"),
            Some(&["may not write facts"]),
        ),
        (
            "reader forgets",
            READER,
            "/v1/forget",
            forget(json!({"key": "team/deploy"}), "r3"),
            Some(&["may not write facts or forget"]),
        ),
        ("reader pauses", READER, "/v1/pause", pause("r4"), Some(&["pause"])),
        ("sandbox appends", SANDBOX, "/v1/append", append("", "run-42", "hi", "s1"), None),
        (
            "sandbox appends as itself",
            SANDBOX,
            "/v1/append",
            append("sandbox", "run-42", "again", "s2"),
            None,
        ),
        (
            "sandbox appends as another agent",
            SANDBOX,
            "/v1/append",
            append("copilot", "run-42", "hi", "s3"),
            Some(&["token run-42 may not write as agent copilot", "writes as sandbox"]),
        ),
        (
            "sandbox appends to another session",
            SANDBOX,
            "/v1/append",
            append("sandbox", "repo-r", "hi", "s4"),
            Some(&["session repo-r", "appends to sessions run-42"]),
        ),
        (
            "sandbox puts its key",
            SANDBOX,
            "/v1/facts/put",
            put("sandbox/run-42/out", "done", "s5"),
            None,
        ),
        (
            "sandbox puts another run's key",
            SANDBOX,
            "/v1/facts/put",
            put("sandbox/run-43/out", "x", "s6"),
            Some(&["sandbox/run-43/out", "sandbox/run-42/*"]),
        ),
        (
            "sandbox puts a repo key",
            SANDBOX,
            "/v1/facts/put",
            put("repo/r/tests", "x", "s7"),
            Some(&["repo/r/tests"]),
        ),
        (
            "sandbox forgets its session",
            SANDBOX,
            "/v1/forget",
            forget(sandbox_session, "s8"),
            Some(&["may not forget a session"]),
        ),
        ("owner forgets by LSN", TOKEN_A, "/v1/forget", forget(json!({"lsns": [own]}), "o1"), None),
        ("owner puts bob's key", TOKEN_A, "/v1/facts/put", put("user/bob/x", "x", "o2"), None),
        ("owner forgets a session", TOKEN_A, "/v1/forget", forget(session, "o3"), None),
    ];
    for (case, token, path, body, refused) in cases {
        let (status, reply) = store.post(token, path, &body);
        let Some(named) = refused else {
            assert_eq!((status, &reply["outcome"]), (200, &json!("committed")), "{case}: {reply}");
            continue;
        };
        assert_eq!(status, 403, "{case}: {reply}");
        let error = (&reply["outcome"], &reply["error"]);
        assert_eq!(error, (&json!("not_committed"), &json!("out_of_scope")), "{case}: {reply}");
        let scope = [(ALICE, "alice"), (READER, "reader"), (SANDBOX, "run-42")]
            .into_iter()
            .find_map(|(known, name)| (known == token).then_some(name));
        assert_eq!(reply["scope"], json!(scope), "{case}: {reply}");
        let message = reply["message"].as_str().unwrap();
        for part in named {
            assert!(message.contains(part), "{case}: {part:?} in {message}");
        }
    }
    // Nothing refused was written. Allowed writes got the pinned agent.
    let fact = |key: &str| store.get(TOKEN_A, &format!("/v1/facts/get?key={}", query(key))).1;
    assert_eq!(fact("user/bob/style")["fact"]["content"], "bob SECRET zebra");
    assert_eq!(fact("user/bob/editor")["fact"], Value::Null);
    assert_eq!(fact("sandbox/run-43/out")["fact"], Value::Null);
    assert_eq!(fact("repo/r/tests")["fact"]["content"], "y", "alice's swap");
    assert_eq!(fact("sandbox/run-42/out")["fact"]["agent"], "sandbox", "an empty agent is pinned");
    let window = store.get(TOKEN_A, "/v1/window?agent=sandbox&session=run-42&last=10").1;
    let contents: Vec<&Value> =
        window["turns"].as_array().unwrap().iter().map(|t| &t["content"]).collect();
    assert_eq!(contents, [&json!("hi"), &json!("again")], "both sandbox appends, as sandbox");
    let window = store.get(TOKEN_A, "/v1/window?agent=copilot&session=run-42&last=10").1;
    assert_eq!(window["turns"], json!([]), "nothing as copilot");
    let (status, pauses) = store.get(TOKEN_A, "/v1/pause");
    assert_eq!((status, &pauses["all"]), (200, &Value::Null), "no pause was set");
}

/// A route a token can't use on any body is refused from the head alone. The server answers
/// before the body arrives, and never reads it.
#[test]
fn a_route_out_of_scope_is_refused_before_the_body() {
    let store = Store::start();
    for (token, path) in [(READER, "/v1/append"), (READER, "/v1/facts/put"), (ALICE, "/v1/pause")] {
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n\
             Content-Length: 4096\r\n\r\n"
        );
        let raw = store.running.vias[0].raw(head.as_bytes());
        assert!(raw.starts_with("HTTP/1.1 403 "), "{path}: {raw}");
        assert!(raw.contains(r#""error":"out_of_scope""#), "{path}: {raw}");
    }
}

/// Every read answers 200 with only what the token may read. Search, list, history, records,
/// sessions, windows and export all drop what's outside, so a sandbox can't tell it exists.
#[test]
fn reads_show_only_the_scope() {
    let store = Store::start();
    let reads = [
        "/v1/facts/list?limit=100",
        "/v1/facts/list?prefix=user%2F",
        "/v1/facts/get?key=user%2Falice%2Fstyle",
        "/v1/facts/get?key=sandbox%2Frun-42%2Ftask",
        "/v1/facts/history?key=team%2Fdeploy",
        "/v1/facts/history?key=sandbox%2Frun-43%2Ftask",
        "/v1/search?q=zebra&limit=100",
        "/v1/search?q=zebra&limit=100&order=relevance",
        "/v1/search?q=SECRET&limit=100",
        "/v1/records?limit=100",
        "/v1/sessions",
        "/v1/window?agent=copilot&session=hidden-s&last=10",
        "/v1/window?agent=harness&session=run-42&last=10",
        "/v1/export?format=markdown",
        "/v1/pause",
    ];
    let mut answers = Vec::new();
    for target in reads {
        let (status, body) = store.get(SANDBOX, target);
        assert_eq!(status, 200, "{target}: {body}");
        let text = body.to_string();
        for word in OUTSIDE {
            assert!(!text.contains(word), "{target} shows {word}: {text}");
        }
        answers.push(body);
    }
    let keys = |page: &Value| -> Vec<String> {
        let facts = page["facts"].as_array().unwrap();
        facts.iter().map(|fact| fact["key"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(keys(&answers[0]), ["sandbox/run-42/task"]);
    assert_eq!(answers[1], json!({"facts": [], "next": null}), "no readable key there");
    assert_eq!(answers[2]["fact"], Value::Null, "reads as missing");
    assert_eq!(answers[3]["fact"]["content"], "task zebra");
    assert_eq!(answers[4]["revisions"], json!([]));
    assert_eq!(answers[5]["revisions"], json!([]));
    let hits = |page: &Value| page["hits"].as_array().unwrap().len();
    assert_eq!([hits(&answers[6]), hits(&answers[7]), hits(&answers[8])], [2, 2, 0]);
    assert_eq!(answers[9]["records"].as_array().unwrap().len(), 2);
    let sessions = &answers[10];
    let pairs = json!([{"agent": "harness", "session": "run-42", "turns": 1,
                        "forgotten_up_to": null}]);
    assert_eq!(sessions["sessions"], pairs);
    assert_eq!(sessions["total"], json!({"sessions": 1, "turns": 1}), "totals count the scope");
    assert_eq!(answers[11]["turns"], json!([]), "a session outside reads as empty");
    assert_eq!(answers[12]["turns"][0]["content"], "run zebra");
    let chunks = answers[13]["chunks"].as_array().unwrap();
    let markdown: String = chunks.iter().map(|c| c["markdown"].as_str().unwrap()).collect();
    assert!(markdown.contains("task zebra") && markdown.contains("run zebra"), "{markdown}");
    assert_eq!(answers[14], json!({"all": null, "apps": []}), "pause state is open");

    // Members and read-only tokens read everything, as the owner does.
    for token in [TOKEN_A, ALICE, READER, WIDE] {
        let (_, search) = store.get(token, "/v1/search?q=zebra&limit=100");
        assert_eq!(hits(&search), 10, "{token}");
        let (_, sessions) = store.get(token, "/v1/sessions");
        assert_eq!(sessions["total"], json!({"sessions": 3, "turns": 3}), "{token}");
        let (_, list) = store.get(token, "/v1/facts/list?prefix=user%2F");
        assert_eq!(keys(&list), ["user/alice/style", "user/bob/style"], "{token}");
    }
}

/// A scoped token can't reach AtticDB's own keys, forget by LSN, set a pause switch, or change
/// its scope. `wide` may write every key and session, and still gets none of these.
#[test]
fn a_scoped_token_cannot_escalate() {
    let store = Store::start();
    let (_, mine) = store.post(WIDE, "/v1/append", &append("w", "w", "mine", "w0"));
    let mine = mine["first_lsn"].as_u64().unwrap();
    let (_, theirs) = store.get(TOKEN_A, "/v1/facts/get?key=team%2Fdeploy");
    let theirs = theirs["fact"]["lsn"].as_u64().unwrap();
    let cases = [
        ("/v1/facts/put", put("atticdb/scope/wide", "{\"write\": \"*\"}", "w1")),
        ("/v1/facts/put", put("atticdb/tokens", "x", "w2")),
        ("/v1/facts/put", put("atticdb/pause/all", "off", "w3")),
        ("/v1/facts/delete", json!({"key": "atticdb/pause/all", "idem_key": "w4"})),
        ("/v1/forget", json!({"key": "atticdb/pause/all", "idem_key": "w5"})),
        ("/v1/forget", json!({"lsns": [mine], "idem_key": "w6"})),
        ("/v1/forget", json!({"lsns": [theirs], "idem_key": "w7"})),
        ("/v1/forget", json!({"session": {"agent": "w", "session": "w"}, "idem_key": "w8"})),
        ("/v1/pause", json!({"all": true, "paused": true, "idem_key": "w9"})),
        ("/v1/pause", json!({"agent": "w", "paused": true, "idem_key": "w10"})),
    ];
    for (path, body) in &cases {
        let (status, reply) = store.post(WIDE, path, body);
        assert_eq!((status, &reply["outcome"]), (403, &json!("not_committed")), "{body}: {reply}");
        let error = reply["error"].as_str().unwrap();
        assert!(["out_of_scope", "reserved"].contains(&error), "{body}: {reply}");
    }
    // Nothing changed: the switches are off, the records are there, and the scope is the same.
    assert_eq!(store.get(TOKEN_A, "/v1/pause").1, json!({"all": null, "apps": []}));
    let (_, records) = store.get(TOKEN_A, "/v1/records?limit=100");
    assert_eq!(records["records"].as_array().unwrap().len(), 11);
    assert!(records.to_string().matches("\"redacted\":true").count() == 0, "{records}");
    let (_, list) = store.get(TOKEN_A, "/v1/facts/list?prefix=atticdb%2F");
    assert_eq!(list["facts"], json!([]));
    let (status, _) = store.post(WIDE, "/v1/facts/put", &put("atticdb/scope/wide", "x", "w11"));
    assert_eq!(status, 403, "still refused");
    // A route for scopes doesn't exist. The scope lives in the config file only.
    let (status, _) = store.post(WIDE, "/v1/scope", &json!({"write": {"keys": ["*"]}}));
    assert_eq!(status, 404);
}
