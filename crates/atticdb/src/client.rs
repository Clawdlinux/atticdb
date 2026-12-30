//! The client side of the server's HTTP memory API. It runs 9 operations:
//! `memory_append`, `memory_recent`, `memory_search`, `fact_set`, `fact_get`, `fact_list`,
//! `fact_history`, and the file refs `file_ref` and `file_get`, which are facts under
//! `file<path>`.
//! Each one checks its arguments, hides secrets in writes, sends the request with retries,
//! and shapes the result. The MCP adapter, the shell verbs and the session-start hook use it.
//! A hosted MCP session runs the same operations in-process, with no HTTP and no retries.
//! The studio uses it only to find the store and token, then sends its own reads.
//! `atticdb forget` uses it too, through [`forget_command`]. No tool forgets.

use crate::config::{read_token_file, Config, Token};
use crate::launch::{Launch, Url};
use crate::outcome::{self, Attempt, Merge, Outcome};
use crate::redact::{Counts, Redactor};
use crate::scope::Access;
use atticdb_core::Engine;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The environment variable that may hold the token.
pub const TOKEN_ENV: &str = "ATTICDB_TOKEN";
/// The agent of `atticdb mcp` without `--agent`, and of the shell verbs. The session-start
/// hook reads its notes too.
pub const DEFAULT_AGENT: &str = "mcp";
const FIRST_BACKOFF: Duration = Duration::from_millis(50);
const MAX_BACKOFF: Duration = Duration::from_secs(2);
/// Time kept for the request itself: no attempt connects or sends with less than this
/// left before the deadline.
const MIN_ATTEMPT: Duration = Duration::from_secs(2);
/// What `atticdb search --order newest` prints on stderr when it finds nothing.
const NO_HITS: &str = "No hits. Search matches every word. Try 1 or 2 words.";
/// Why a read failed when the server doesn't know a query parameter this client sent.
const OLDER_SERVER: &str = "the running AtticDB server is older than this client. Stop it and \
    the next call starts a new one. Run atticdb doctor for the pid.";
/// The first line of a `fact_set` refused because the key changed. The current value follows.
const CONFLICT: &str = "conflict: this fact changed, or you haven't read it in this chat yet. \
    Nothing was written. Its current value is below. Merge it with your change and call \
    fact_set again.";
/// Most fact keys a guarded client remembers an LSN for (D120).
const SEEN_CAP: usize = 10_000;
/// Why a write with an `op_id` was refused: the op_id already saved other content (D129).
const OP_ID_REUSED: &str = "not_committed: this op_id already saved different content. \
    Nothing was written. Use a new op_id for a new write.";
/// Most bytes in an `op_id`, as in a raw `idem_key`.
const OP_ID_MAX: usize = 128;
/// Ends a receipt's text when the server returned an earlier write's receipt.
const DEDUPLICATED: &str = " (deduplicated: it was already saved)";
/// What `atticdb forget` prints after its receipt line. Its usage says it too.
const FORGET_HIDES: &str =
    "Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge.";
/// What `atticdb forget` prints last.
const FORGET_LEAVES: &str = "Names, keys, LSNs, counts and sizes stay visible. See \
    https://github.com/Clawdlinux/atticdb/blob/main/docs/forget.md#what-a-forget-leaves-visible";

/// A store connection as 1 agent, with a default session.
pub(crate) struct Client {
    agent: String,
    /// The session of calls that name none. The MCP adapter sets it from the client's roots.
    pub(crate) session: String,
    transport: Transport,
    /// The LSN of each fact key this connection last read or wrote, 0 for no value. `None`
    /// keeps `fact_set` last-write-wins, as the shell verbs need. See [`Client::guard_facts`].
    seen: Option<Seen>,
}

/// The last seen LSN of at most [`SEEN_CAP`] fact keys. Past the cap the least recently used
/// key goes. A key not here sends `if_lsn` 0, so its next write conflicts once and the retry
/// commits (D107, D120).
#[derive(Default)]
struct Seen {
    /// Key to its LSN and the tick of its last use.
    lsns: HashMap<Arc<str>, (u64, u64)>,
    /// Keys by the tick of their last use, oldest first.
    order: BTreeMap<u64, Arc<str>>,
    tick: u64,
}

impl Seen {
    fn get(&self, key: &str) -> u64 {
        self.lsns.get(key).map_or(0, |(lsn, _)| *lsn)
    }

    fn insert(&mut self, key: &str, lsn: u64) {
        self.tick += 1;
        let key = match self.lsns.remove_entry(key) {
            Some((key, (_, used))) => {
                self.order.remove(&used);
                key
            }
            None => Arc::from(key),
        };
        self.order.insert(self.tick, key.clone());
        self.lsns.insert(key, (lsn, self.tick));
        if self.lsns.len() > SEEN_CAP {
            if let Some((_, oldest)) = self.order.pop_first() {
                self.lsns.remove(&oldest);
            }
        }
    }

    fn remove(&mut self, key: &str) {
        if let Some((_, used)) = self.lsns.remove(key) {
            self.order.remove(&used);
        }
    }
}

/// Where a client's requests go.
enum Transport {
    /// HTTP to a server found or started by `launch`. Calls retry until `retry_deadline`.
    Http { token: Token, launch: Box<Launch>, retry_deadline: Duration },
    /// The handlers `serve` would call, run in-process as `access`. Calls try once.
    Local { engine: Arc<Engine>, access: Access },
}

/// Runs one tool from a shell, with arguments from `--<name>` flags. Prints the tool's
/// `structuredContent` as one JSON line. A `--order newest` search with no hits and no next
/// page also prints a hint on stderr. Exits 0, 1 when nothing was written or a read failed, 2
/// for a bad flag, or 3 when a write's outcome is unknown.
pub fn command(tool: &str, mut flags: HashMap<String, String>) -> u8 {
    let mut args = json!({});
    let orders = ["relevance", "newest", "hybrid"];
    if flags.get("--order").is_some_and(|order| !orders.contains(&order.as_str())) {
        eprintln!("atticdb: --order must be relevance, newest or hybrid");
        return 2;
    }
    for name in ["content", "role", "key", "prefix", "after", "query", "path", "about", "order"] {
        if let Some(value) = flags.remove(&format!("--{name}")) {
            args[name] = json!(value);
        }
    }
    let numbers =
        [("--n", "n"), ("--limit", "limit"), ("--max-bytes", "max_bytes"), ("--before", "before")];
    for (flag, name) in numbers {
        match flags.remove(flag).map(|text| text.parse::<u64>()) {
            Some(Ok(number)) => args[name] = json!(number),
            Some(Err(_)) => {
                eprintln!("atticdb: {flag} must be a whole number");
                return 2;
            }
            None => {}
        }
    }
    // The shell prints whole hits as JSON with its original 64 KiB page.
    if tool == "memory_search" && args["max_bytes"].is_null() {
        args["max_bytes"] = json!(64 << 10);
    }
    if flags.remove("--delete").is_some() {
        args["delete"] = json!(true);
    }
    if flags.remove("--versions").is_some() {
        args["versions"] = json!(true);
    }
    // The MCP tool names its fields, so a missing flag is named here by its shell spelling.
    if let Some(flag) = required_flags(tool).iter().find(|flag| args.get(&flag[2..]).is_none()) {
        eprintln!("atticdb: {flag} is required");
        return 2;
    }
    if tool == "fact_set" && args.get("content").is_none() && args.get("delete").is_none() {
        eprintln!("atticdb: --content is required, or --delete to remove the key");
        return 2;
    }
    let result = match Client::new(flags) {
        Ok(mut client) => client.call(tool, &args).unwrap_or_default(),
        Err(message) => tool_error(message),
    };
    if result["isError"] != true {
        let output = &result["structuredContent"];
        println!("{output}");
        // Newest-first search ANDs its words, so a question finds nothing. Only the shell verb
        // says so. A ranked search keeps any word, so the hint would be wrong there.
        let none = output["hits"].as_array().is_some_and(Vec::is_empty);
        let newest = args["order"] == "newest";
        if tool == "memory_search" && newest && none && output["next"].is_null() {
            eprintln!("{NO_HITS}");
        }
        return 0;
    }
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    eprintln!("atticdb: {text}");
    if text.starts_with("unknown:") {
        3
    } else {
        1
    }
}

/// The flags a shell verb's tool needs, as the shell spells them. `fact_set` also needs
/// `--content` or `--delete`, which [`command`] checks itself.
fn required_flags(tool: &str) -> &'static [&'static str] {
    match tool {
        "memory_append" => &["--content"],
        "memory_search" => &["--query"],
        "fact_set" | "fact_get" | "fact_history" => &["--key"],
        "fact_list" => &["--prefix"],
        "file_ref" => &["--path", "--about"],
        "file_get" => &["--path"],
        _ => &[],
    }
}

/// Runs `atticdb forget <verb>`, where `verb` is `session`, `key`, `file` or `lsns`. `flags` holds
/// the store flags, `--retry-deadline`, `--up-to-lsn` and the verb's own flags. `session`
/// needs `--agent` and `--session`, with no default. `file` derives the key from the path as
/// `file save` does, so the ref of a deleted file can be forgotten too. On success it prints
/// 3 lines on stdout: the receipt, [`FORGET_HIDES`] and where the list of what stays visible
/// is. Exits as [`command`] does: 0, 1, 2 for a bad or missing flag, or 3.
pub fn forget_command(verb: &str, mut flags: HashMap<String, String>) -> u8 {
    let parsed = (|| {
        let mut take = |name: &str| flags.remove(name).ok_or(format!("forget {verb} needs {name}"));
        let (selector, named) = match verb {
            "session" => {
                let (agent, session) = (take("--agent")?, take("--session")?);
                let named = format!("session {agent}/{session}");
                (json!({"session": {"agent": agent, "session": session}}), named)
            }
            "key" => {
                let key = take("--key")?;
                (json!({"key": key}), format!("key {key}"))
            }
            "file" => {
                let path = resolve(&take("--path")?);
                (json!({"key": file_key(&path)?}), format!("file {}", path.display()))
            }
            "lsns" => {
                let lsns = take("--lsns")?;
                let lsns = lsns.split(',').map(|lsn| lsn.trim().parse::<u64>());
                let lsns = lsns.collect::<Result<Vec<u64>, _>>();
                let mut lsns = lsns.map_err(|_| "--lsns must be whole numbers, as 3,5")?;
                lsns.sort_unstable();
                lsns.dedup();
                let plural = if lsns.len() == 1 { "" } else { "s" };
                let named = format!("{} lsn{plural}", lsns.len());
                (json!({"lsns": lsns}), named)
            }
            _ => return Err(format!("unknown forget verb {verb}")),
        };
        let up_to = flags.remove("--up-to-lsn").map(|text| text.parse::<u64>());
        let up_to = up_to.transpose().map_err(|_| "--up-to-lsn must be a whole number")?;
        Ok::<_, String>((selector, named, up_to))
    })();
    let (mut body, named, up_to) = match parsed {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("atticdb: {message}");
            return 2;
        }
    };
    if let Some(up_to) = up_to {
        body["up_to_lsn"] = json!(up_to);
    }
    let result = match Client::new(flags) {
        Ok(mut client) => client.write("/v1/forget", body),
        Err(message) => tool_error(message),
    };
    if result["isError"] == true {
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        eprintln!("atticdb: {text}");
        return if text.starts_with("unknown:") { 3 } else { 1 };
    }
    let receipt = &result["structuredContent"];
    let first = match (&receipt["cutoff"], &receipt["txn"], &receipt["lsn"]) {
        (Value::Number(cutoff), Value::Number(txn), Value::Number(lsn)) => {
            format!("forgot {named} up to lsn {cutoff} (txn {txn}, lsn {lsn})")
        }
        _ => format!("forgot {named}, receipt unavailable"),
    };
    let again = if receipt["deduplicated"] == true { " (already done)" } else { "" };
    println!("{first}{again}\n{FORGET_HIDES}\n{FORGET_LEAVES}");
    0
}

/// Runs `atticdb pause` (`paused`) or `atticdb resume` for `app`, or for every app when
/// `None`. `app` is a name `connect` takes, such as `vscode`, or an agent name. `flags` holds
/// the store flags and `--retry-deadline`. Prints what changed, then what is paused now. Exits
/// as [`command`] does: 0, 1, or 3 when the switch may or may not have flipped.
pub fn pause_command(paused: bool, app: Option<&str>, flags: HashMap<String, String>) -> u8 {
    let agent = app.map(|app| crate::connect::Harness::parse(app).map_or(app, |h| h.agent()));
    let mut body = json!({"paused": paused, "by": "cli"});
    match agent {
        Some(agent) => body["agent"] = json!(agent),
        None => body["all"] = json!(true),
    }
    let mut client = match Client::new(flags) {
        Ok(client) => client,
        Err(message) => {
            eprintln!("atticdb: {message}");
            return 1;
        }
    };
    // A server older than pauses would answer the write with no outcome, which retries.
    if let Err(error) = structured(client.pauses()) {
        eprintln!("atticdb: {error}");
        return 1;
    }
    let result = client.write("/v1/pause", body);
    if result["isError"] == true {
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        eprintln!("atticdb: {text}");
        return if text.starts_with("unknown:") { 3 } else { 1 };
    }
    let verb = if paused { "paused" } else { "resumed" };
    let receipt = &result["structuredContent"];
    // A retry gets the first try's receipt, and the switch may have flipped after it.
    let since = " by an earlier try, but the switch may have changed since";
    let note = match (&receipt["changed"], &receipt["paused"]) {
        (Value::Bool(false), _) => " (no change)",
        (_, now) if *now != json!(paused) => since,
        _ => "",
    };
    println!("capture {verb} for {}{note}", agent.unwrap_or("every app"));
    match structured(client.pauses()) {
        Ok(state) => println!("paused now: {}", paused_now(&state)),
        Err(error) => eprintln!("atticdb: {error}"),
    }
    0
}

/// The switches that are on in a `GET /v1/pause` answer: `every app` first, then each agent.
/// `nothing` when none is.
fn paused_now(state: &Value) -> String {
    let all = (!state["all"].is_null()).then_some("every app");
    let apps = state["apps"].as_array().map(Vec::as_slice).unwrap_or_default();
    let apps = apps.iter().filter_map(|app| app["agent"].as_str());
    let names: Vec<&str> = all.into_iter().chain(apps).collect();
    if names.is_empty() {
        "nothing".into()
    } else {
        names.join(", ")
    }
}

/// Reads from and appends to the per-user home for code in this crate, such as the hooks.
pub(crate) struct HomeReader {
    client: Client,
    deadline: Instant,
}

impl HomeReader {
    /// Resolves the home `lookup` finds as `atticdb mcp` with no connection flags does,
    /// quietly ignoring `ATTICDB_TOKEN`. All calls together, connects and server starts
    /// included, end by `deadline`.
    pub(crate) fn in_home(
        session: &str,
        deadline: Instant,
        lookup: &crate::home::Lookup,
    ) -> Result<Self, String> {
        let flags = HashMap::from([("--session".into(), session.into())]);
        let client = Client::open(flags, false, lookup)?;
        Ok(Self { client, deadline })
    }

    /// A reader of `session` that runs each call in-process on `engine` as `access`.
    #[cfg(test)]
    pub(crate) fn local(engine: Arc<Engine>, access: Access, session: &str) -> Self {
        let mut client = Client::local(engine, access);
        session.clone_into(&mut client.session);
        Self { client, deadline: Instant::now() + Duration::from_secs(60) }
    }

    /// The session it reads, the repo it was opened for.
    pub(crate) fn session(&self) -> &str {
        &self.client.session
    }

    /// Runs the read tool `tool` as `agent`. Returns its `structuredContent`, or its error.
    /// With under 2 s left it sends nothing and fails at once.
    pub(crate) fn read(&mut self, agent: &str, tool: &str, args: &Value) -> Result<Value, String> {
        self.run(agent, tool, args)
    }

    /// The server discovery last trusted for this reader, if any. It is set by the first call
    /// that connects. So it needs no request of its own.
    pub(crate) fn found(&self) -> Option<&crate::launch::Found> {
        match &self.client.transport {
            Transport::Http { launch, .. } => launch.found(),
            Transport::Local { .. } => None,
        }
    }

    /// Appends 1 turn as `agent` by `memory_append`, which hides secrets first. Returns its
    /// `structuredContent`, or its error. The deadline is [`Self::read`]'s.
    pub(crate) fn append(&mut self, agent: &str, args: &Value) -> Result<Value, String> {
        self.run(agent, "memory_append", args)
    }

    /// Makes its `fact_set` write a key only at the LSN its reads last saw, 0 for no value, as
    /// `atticdb mcp` does (D107).
    pub(crate) fn guard_facts(&mut self) {
        self.client.guard_facts();
    }

    /// Sets 1 fact as `agent` by `fact_set`, which hides secrets first. Returns its
    /// `structuredContent`, or its error. The deadline is [`Self::read`]'s.
    pub(crate) fn set_fact(&mut self, agent: &str, args: &Value) -> Result<Value, String> {
        self.run(agent, "fact_set", args)
    }

    fn run(&mut self, agent: &str, tool: &str, args: &Value) -> Result<Value, String> {
        self.client.agent = agent.to_owned();
        // `retry` and every exchange in it end at now + `retry_deadline`.
        self.client.set_deadline(self.deadline);
        let result = self.client.call(tool, args).ok_or_else(|| format!("unknown tool {tool}"))?;
        structured(result)
    }

    /// The pause switches, as `GET /v1/pause` gives them. A server older than pauses has none.
    /// The deadline is [`Self::read`]'s.
    pub(crate) fn pauses(&mut self) -> Result<Value, String> {
        self.client.set_deadline(self.deadline);
        match structured(self.client.pauses()) {
            Err(error) if error == OLDER_SERVER => Ok(json!({"all": null, "apps": []})),
            state => state,
        }
    }

    /// `agent`'s turns in this reader's session from seq `since`, at most `limit`, oldest
    /// first, in the server's largest window. Returns `{turns, truncated}`, or the error. A
    /// window cut by bytes drops its newest turns. The deadline is [`Self::read`]'s.
    pub(crate) fn window(&mut self, agent: &str, since: u64, limit: u64) -> Result<Value, String> {
        self.client.set_deadline(self.deadline);
        let (agent, session) = (encode(agent), encode(&self.client.session));
        let max = crate::api::MAX_WINDOW_BYTES;
        let target = format!(
            "/v1/window?agent={agent}&session={session}&since_seq={since}&limit={limit}\
             &max_bytes={max}"
        );
        structured(self.client.read("hook", &target, "turns", turns))
    }

    /// The `forgotten_up_to` of `agent`'s session of this reader's name. It reads 1 sessions
    /// page from just below it: after the agent and the name less its last character. `None`
    /// when the session has none, the name is empty, or the page doesn't reach it.
    pub(crate) fn forgotten_up_to(&mut self, agent: &str) -> Result<Option<u64>, String> {
        self.client.set_deadline(self.deadline);
        let session = self.client.session.clone();
        let Some((cut, _)) = session.char_indices().last() else { return Ok(None) };
        let (after_agent, after_session) = (encode(agent), encode(&session[..cut]));
        let target = format!(
            "/v1/sessions?limit={}&after_agent={after_agent}&after_session={after_session}",
            crate::api::MAX_WINDOW_TURNS
        );
        let page = self.client.read("hook", &target, "sessions", |reply| {
            answer(String::new(), json!({"sessions": reply["sessions"]}))
        });
        let page = structured(page)?;
        let sessions = page["sessions"].as_array().map(Vec::as_slice).unwrap_or_default();
        let found = sessions.iter().find(|s| s["agent"] == agent && s["session"] == *session);
        Ok(found.and_then(|found| found["forgotten_up_to"].as_u64()))
    }

    /// The distinct non-empty session names of all agents, in byte order. It reads sessions
    /// pages of 1,000, follows `next`, and stops after 5 pages. Past 5 pages of 1,000
    /// (agent, session) pairs, the list can miss sessions held only by later agents. The
    /// deadline is [`Self::read`]'s.
    pub(crate) fn session_names(&mut self) -> Result<Vec<String>, String> {
        let (mut names, mut after) = (Vec::new(), String::new());
        for _ in 0..5 {
            self.client.set_deadline(self.deadline);
            let target = format!("/v1/sessions?limit={}{after}", crate::api::MAX_WINDOW_TURNS);
            let page = self.client.read("hook", &target, "sessions", |reply| {
                answer(String::new(), json!({"sessions": reply["sessions"], "next": reply["next"]}))
            });
            let page = structured(page)?;
            let sessions = page["sessions"].as_array().map(Vec::as_slice).unwrap_or_default();
            let found = sessions.iter().filter_map(|s| s["session"].as_str());
            names.extend(found.filter(|name| !name.is_empty()).map(str::to_owned));
            let next = &page["next"];
            let (Some(agent), Some(session)) = (next["agent"].as_str(), next["session"].as_str())
            else {
                break;
            };
            after = format!("&after_agent={}&after_session={}", encode(agent), encode(session));
        }
        names.sort_unstable();
        names.dedup();
        Ok(names)
    }
}

/// A tool result's `structuredContent`, or its error text.
fn structured(result: Value) -> Result<Value, String> {
    match result["content"][0]["text"].as_str() {
        Some(text) if result["isError"] == true => Err(text.to_owned()),
        _ => Ok(result["structuredContent"].clone()),
    }
}

/// Which store the connection flags chose.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StoreKind {
    /// The per-user home: no connection flags were given.
    Home,
    /// A data directory, from `--data-dir` or the config.
    DataDir,
    /// The server at `--url`.
    Url,
}

/// A store and its token, resolved from the connection flags.
#[derive(Debug)]
pub(crate) struct Store {
    pub(crate) launch: Launch,
    pub(crate) token: Token,
    pub(crate) kind: StoreKind,
    /// The tenant whose config entry gave the token. `None` for a token file or
    /// `ATTICDB_TOKEN`, since then the server alone knows the tenant.
    pub(crate) tenant: Option<String>,
    /// The home directory, when the home is used.
    pub(crate) home: Option<PathBuf>,
}

/// `--url`, `--data-dir`, `--config`, `--token-file` and `--tenant`, taken out of a
/// command's flags. Nothing on disk is touched yet.
#[derive(Debug)]
pub(crate) struct StoreFlags {
    url: Option<Url>,
    data_dir: Option<String>,
    config: Option<String>,
    token_file: Option<String>,
    tenant: Option<String>,
}

impl StoreFlags {
    /// Removes the connection flags from `flags`. Fails on a bad `--url`.
    pub(crate) fn take(flags: &mut HashMap<String, String>) -> Result<Self, String> {
        Ok(Self {
            url: flags.remove("--url").as_deref().map(Url::parse).transpose()?,
            data_dir: flags.remove("--data-dir"),
            config: flags.remove("--config"),
            token_file: flags.remove("--token-file"),
            tenant: flags.remove("--tenant"),
        })
    }

    /// Resolves the store and its token. With no connection flags, it uses the per-user
    /// home, creating it if missing, and ignores `ATTICDB_TOKEN`. With `note`, says so on
    /// stderr when that variable is set.
    pub(crate) fn open(self, note: bool) -> Result<Store, String> {
        self.open_in(note, &crate::home::Lookup::ENV)
    }

    /// [`Self::open`], with the home `lookup` finds.
    fn open_in(self, note: bool, lookup: &crate::home::Lookup) -> Result<Store, String> {
        let Self { url, data_dir, config, token_file, tenant } = self;
        // With no connection flags, use the per-user home and its token, never the
        // environment's.
        let flags = [&data_dir, &config, &token_file, &tenant];
        let given = url.is_some() || flags.iter().any(|flag| flag.is_some());
        let home = (!given).then(|| lookup.ensure()).transpose()?;
        if home.is_some() && std::env::var_os(TOKEN_ENV).is_some() && note {
            eprintln!(
                "atticdb: ignoring {TOKEN_ENV}: no --url, --data-dir or --config given, so the \
                 home's token is used"
            );
        }
        let env_token = std::env::var(TOKEN_ENV).ok().filter(|_| home.is_none());
        // Absolute, as a started server runs in `/`.
        let config_path = config.map(std::path::absolute).transpose();
        let config_path = config_path.map_err(|error| format!("--config: {error}"))?;
        let config_path = config_path.or_else(|| home.as_ref().map(|home| home.config.clone()));
        let config = config_path.as_deref().map(Config::load).transpose()?;
        // Absolute against this folder, as a started server runs in `/`.
        let unix_socket = config.as_ref().and_then(|config| config.unix_socket.as_deref());
        let unix_socket = unix_socket.map(std::path::absolute).transpose();
        let unix_socket = unix_socket.map_err(|error| format!("unix_socket: {error}"))?;
        let tenant = tenant.or_else(|| home.as_ref().map(|home| home.tenant.clone()));
        let (token, tenant) = match (token_file, env_token, tenant) {
            (Some(path), _, _) => (read_token_file(path.as_ref())?, None),
            (None, Some(text), _) => {
                (Token::new(text).map_err(|error| format!("{TOKEN_ENV}: {error}"))?, None)
            }
            (None, None, Some(name)) => {
                let entry = config.as_ref().and_then(|config| config.tenant(&name));
                let token = entry.map(|tenant| tenant.token.clone());
                (token.ok_or_else(|| format!("tenant {name:?} is not in the config"))?, Some(name))
            }
            _ => return Err(format!("set {TOKEN_ENV}, --token-file, or --config with --tenant")),
        };
        let kind = match (&url, &home) {
            (Some(_), _) => StoreKind::Url,
            (None, Some(_)) => StoreKind::Home,
            (None, None) => StoreKind::DataDir,
        };
        let home_dir = home.as_ref().map(|home| home.dir.clone());
        let data_dir = data_dir.map(PathBuf::from);
        let data_dir = data_dir.or(home.map(|home| home.data_dir));
        let data_dir = data_dir.or_else(|| config.and_then(|config| config.data_dir));
        let data_dir = data_dir.map(std::path::absolute).transpose().map_err(|e| e.to_string())?;
        // Someone who can write there could name a server of theirs in `LOCK`.
        #[cfg(windows)]
        if let Some(path) = &data_dir {
            crate::platform::check_in_profile(path, "data dir")?;
        }
        if url.is_none() && data_dir.is_none() {
            return Err("set --url, or --data-dir or a config with data_dir".into());
        }
        let launch =
            Launch::new(url, data_dir, config_path, unix_socket).with_home(home_dir.clone());
        #[cfg(windows)]
        let launch = launch.with_token(token.clone());
        Ok(Store { launch, token, kind, tenant, home: home_dir })
    }
}

impl Client {
    /// Opens the store the connection flags in `flags` name. It takes `--agent`, `--session`
    /// and `--retry-deadline` too.
    pub(crate) fn new(flags: HashMap<String, String>) -> Result<Self, String> {
        Self::open(flags, true, &crate::home::Lookup::ENV)
    }

    /// With `note`, says on stderr when the home is used and `ATTICDB_TOKEN` is ignored.
    fn open(
        mut flags: HashMap<String, String>,
        note: bool,
        lookup: &crate::home::Lookup,
    ) -> Result<Self, String> {
        let store = StoreFlags::take(&mut flags)?;
        let mut duration = |name: &str, default: u64| match flags.remove(name) {
            None => Ok(Duration::from_secs(default)),
            Some(text) => match text.strip_suffix("ms") {
                Some(ms) => ms.parse().map(Duration::from_millis).ok(),
                None => {
                    text.strip_suffix('s').and_then(|s| s.parse().ok()).map(Duration::from_secs)
                }
            }
            .ok_or(format!("{name} must be <n>s or <n>ms")),
        };
        // Checked before the store is opened, which may create the home.
        let retry_deadline = duration("--retry-deadline", 30)?;
        let Store { launch, token, .. } = store.open_in(note, lookup)?;
        let session = flags.remove("--session");
        Ok(Self {
            agent: flags.remove("--agent").unwrap_or_else(|| DEFAULT_AGENT.into()),
            // The repo of the current directory, as the session-start hook reads it, until
            // the MCP client's roots name one.
            session: session.unwrap_or_else(|| {
                let repo = std::env::current_dir().ok().and_then(|dir| crate::home::repo(&dir));
                repo.unwrap_or_else(|| "default".into())
            }),
            transport: Transport::Http { token, launch: Box::new(launch), retry_deadline },
            seen: None,
        })
    }

    /// A client that runs each call in-process on `engine` as `access`, with session
    /// `default`. Its agent is the token's pinned one, else `mcp`. Fact writes are not guarded
    /// until [`Client::guard_facts`].
    pub(crate) fn local(engine: Arc<Engine>, access: Access) -> Self {
        let pinned = access.grant.as_ref().and_then(|grant| grant.agent());
        Self {
            agent: pinned.unwrap_or(DEFAULT_AGENT).into(),
            session: "default".into(),
            transport: Transport::Local { engine, access },
            seen: None,
        }
    }

    /// Sets the agent that later calls write and read as. A token's pinned agent stays.
    pub(crate) fn set_agent(&mut self, agent: String) {
        if let Transport::Local { access, .. } = &self.transport {
            if access.grant.as_ref().is_some_and(|grant| grant.agent().is_some()) {
                return;
            }
        }
        self.agent = agent;
    }

    /// Makes `retry` and every exchange in it end by `deadline`. Local calls have none.
    fn set_deadline(&mut self, deadline: Instant) {
        if let Transport::Http { retry_deadline, .. } = &mut self.transport {
            *retry_deadline = deadline.saturating_duration_since(Instant::now());
        }
    }

    /// Makes `fact_set` write a key only at the LSN this connection last saw, 0 for a key it
    /// never read. A changed key is a conflict that shows the current value (D107).
    pub(crate) fn guard_facts(&mut self) {
        self.seen = Some(Seen::default());
    }

    /// Records `lsn` as the last seen revision of `key`, when facts are guarded. A key with
    /// no current value is dropped instead: a missing entry already means `if_lsn` 0. So reads
    /// of missing keys can't grow `seen`.
    fn remember(&mut self, key: &str, lsn: &Value) {
        if let Some(seen) = &mut self.seen {
            match lsn.as_u64().filter(|lsn| *lsn != 0) {
                Some(lsn) => seen.insert(key, lsn),
                None => seen.remove(key),
            }
        }
    }

    /// How many keys [`Client::remember`] holds.
    #[cfg(test)]
    pub(crate) fn seen_len(&self) -> usize {
        self.seen.as_ref().map_or(0, |seen| seen.lsns.len())
    }

    /// Runs the operation `name` with the arguments `args`. Returns its tool result:
    /// `content`, and `structuredContent` or `isError`. `None` for an unknown name.
    pub(crate) fn call(&mut self, name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "memory_append" => self.append(args),
            "memory_recent" => self.recent(args),
            "memory_search" => self.search(args),
            "fact_set" => self.fact_set(args),
            "fact_get" => self.fact_get(args),
            "fact_list" => self.fact_list(args),
            "fact_history" => self.fact_history(args),
            "file_ref" => self.file_ref(args),
            "file_get" => self.file_get(args),
            _ => return None,
        })
    }

    fn append(&mut self, args: &Value) -> Value {
        let turn = (|| {
            let content = string(args, "content")?.ok_or("content is required")?;
            let role = string(args, "role")?.unwrap_or_else(|| "assistant".into());
            let mut turn = json!({"role": role, "content": content});
            match &args["meta"] {
                Value::Null => {}
                meta @ Value::Object(_) => turn["meta"] = meta.clone(),
                _ => return Err("meta must be an object".to_owned()),
            }
            Ok((session_arg(args)?, turn, self.op_key("memory_append", args)?))
        })();
        let (session, mut turn, op_key) = match turn {
            Ok(turn) => turn,
            Err(message) => return tool_error(message),
        };
        let hidden = redact(&mut turn);
        let session = session.unwrap_or_else(|| self.session.clone());
        let body = json!({"agent": self.agent, "session": session, "turns": [turn]});
        reported(self.write_checked("/v1/append", body, op_key).0, hidden)
    }

    /// The retry key for the `op_id` in `args`, or `None` without one. An empty `op_id` is
    /// none, as a model may fill an optional field with "".
    ///
    /// The key is BLAKE3 over this client's agent, `tool` and the op_id, as 64 hex digits. The
    /// engine scopes retry keys by tenant and by session or fact key, not by agent. So the
    /// agent in the hash keeps 2 agents apart. A random key has 32 hex digits, so they never meet.
    fn op_key(&self, tool: &str, args: &Value) -> Result<Option<String>, String> {
        let Some(op_id) = string(args, "op_id")?.filter(|op_id| !op_id.is_empty()) else {
            return Ok(None);
        };
        if op_id.len() > OP_ID_MAX {
            return Err(format!("op_id must be at most {OP_ID_MAX} bytes"));
        }
        let mut hash = blake3::Hasher::new();
        hash.update(b"atticdb op_id v1");
        for part in [self.agent.as_str(), tool, &op_id] {
            hash.update(&(part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        Ok(Some(hash.finalize().to_hex().to_string()))
    }

    fn fact_set(&mut self, args: &Value) -> Value {
        self.set_fact(args, "fact_set")
    }

    /// `fact_set`, with the op_id key scoped to `tool`.
    fn set_fact(&mut self, args: &Value, tool: &str) -> Value {
        let body = (|| {
            let key = string(args, "key")?.ok_or("key is required")?;
            let mut body = json!({"key": key, "agent": self.agent});
            let delete = args["delete"] == true;
            match (string(args, "content")?, delete) {
                (Some(content), false) => body["content"] = json!(content),
                (None, true) => {}
                _ => return Err("pass exactly one of content or delete: true".to_owned()),
            }
            match &args["meta"] {
                Value::Null => {}
                meta @ Value::Object(_) if !delete => body["meta"] = meta.clone(),
                _ => return Err("meta must be an object, and only with content".into()),
            }
            Ok((key, body, delete, self.op_key(tool, args)?))
        })();
        let (key, mut body, delete, op_key) = match body {
            Ok(body) => body,
            Err(message) => return tool_error(message),
        };
        // The engine looks up the retry key before it checks if_lsn. So a retry of a committed
        // write gets its receipt, even when the key changed since.
        if let Some(seen) = &self.seen {
            body["if_lsn"] = json!(seen.get(&key));
        }
        let hidden = if delete { Counts::new() } else { redact(&mut body) };
        let target = if delete { "/v1/facts/delete" } else { "/v1/facts/put" };
        let (result, conflict) = self.write_checked(target, body, op_key);
        if conflict {
            return self.conflict(&key);
        }
        if result["structuredContent"]["committed"] == true {
            let lsn = if delete { json!(0) } else { result["structuredContent"]["lsn"].clone() };
            self.remember(&key, &lsn);
        }
        reported(result, hidden)
    }

    /// The error for a `fact_set` refused because `key` changed. Reading the key records its
    /// new LSN, so setting it again writes.
    fn conflict(&mut self, key: &str) -> Value {
        let mut text = vec![CONFLICT.to_owned()];
        let current = self.fact_get(&json!({"key": key}));
        if current["isError"] == true {
            let error = current["content"][0]["text"].as_str().unwrap_or_default();
            text.push(format!("The current value could not be read: {error}"));
        } else {
            text.push(current["content"][0]["text"].as_str().unwrap_or_default().to_owned());
            let fact = &current["structuredContent"]["fact"];
            if let Some(agent) = fact["agent"].as_str() {
                text.push(format!("by {agent}{}", at(&fact["commit_time_ns"])));
            }
        }
        tool_error(text.join("\n"))
    }

    fn fact_get(&mut self, args: &Value) -> Value {
        match read_key(args) {
            Ok(key) => {
                let target = format!("/v1/facts/get?key={}", encode(&key));
                let result = self.read("fact_get", &target, "fact", fact);
                if result["isError"] != true {
                    self.remember(&key, &result["structuredContent"]["fact"]["lsn"]);
                }
                result
            }
            Err(message) => tool_error(message),
        }
    }

    /// Reads a key's revisions, newest first, with who wrote each. `before` pages past the
    /// kept ones. It records no LSN: history is not the current value.
    fn fact_history(&mut self, args: &Value) -> Value {
        let target = (|| {
            let key = read_key(args)?;
            let max_bytes = number(args, "max_bytes", 64 << 10)?;
            let mut target =
                format!("/v1/facts/history?key={}&max_bytes={max_bytes}", encode(&key));
            if !args["before"].is_null() {
                target += &format!("&before={}", number(args, "before", 0)?);
            }
            Ok::<_, String>(target)
        })();
        match target {
            Ok(target) => self.read("fact_history", &target, "revisions", history),
            Err(message) => tool_error(message),
        }
    }

    fn fact_list(&mut self, args: &Value) -> Value {
        let result = self.list_facts(args);
        for fact in result["structuredContent"]["facts"].as_array().into_iter().flatten() {
            self.remember(fact["key"].as_str().unwrap_or_default(), &fact["lsn"]);
        }
        result
    }

    /// `fact_list` without recording LSNs, for a caller that shows only the keys. A key it
    /// lists still counts as unread for `fact_set` (D133).
    pub(crate) fn list_facts(&mut self, args: &Value) -> Value {
        let target = (|| {
            let prefix = string(args, "prefix")?.ok_or("prefix is required")?;
            let (limit, max_bytes) =
                (number(args, "limit", 50)?.min(200), number(args, "max_bytes", 64 << 10)?);
            let mut target = format!(
                "/v1/facts/list?prefix={}&limit={limit}&max_bytes={max_bytes}",
                encode(&prefix)
            );
            if let Some(after) = string(args, "after")? {
                target += &format!("&after={}", encode(&after));
            }
            Ok::<_, String>(target)
        })();
        match target {
            Ok(target) => self.read("fact_list", &target, "facts", facts),
            Err(message) => tool_error(message),
        }
    }

    /// Saves a reference to a local file as the fact `file<absolute path>`: `about` as content,
    /// and size, modified time, blake3 and MIME type as meta. Each revision is a version. The
    /// same bytes and about as the current ref write nothing.
    fn file_ref(&mut self, args: &Value) -> Value {
        let checked = (|| {
            let path = string(args, "path")?.ok_or("path is required")?;
            let about = string(args, "about")?.map(|about| about.trim().to_owned());
            let about = about.filter(|about| !about.is_empty()).ok_or("about is required")?;
            let path =
                std::fs::canonicalize(&path).map_err(|_| format!("path not found: {path}"))?;
            let (bytes, modified_ns) = stat(&path).ok_or("path must be a file")?;
            let key = file_key(&path)?;
            let blake3 = hash_file(&path)?;
            let meta = json!({"file": {"bytes": bytes, "modified_ns": modified_ns,
                                       "blake3": blake3, "mime": mime(&path)}});
            Ok::<_, String>((key, about, blake3, meta))
        })();
        let (key, about, blake3, meta) = match checked {
            Ok(checked) => checked,
            Err(message) => return tool_error(message),
        };
        let current = self.fact_get(&json!({"key": key}));
        if current["isError"] == true {
            return current;
        }
        let fact = &current["structuredContent"]["fact"];
        // The stored about is redacted, so compare it with the redacted one.
        let stored = Redactor::from_env().text(&about, &mut Counts::new());
        if fact["content"] == stored.as_str() && fact["meta"]["file"]["blake3"] == blake3.as_str() {
            let structured =
                json!({"unchanged": true, "key": key, "lsn": fact["lsn"], "blake3": blake3});
            return answer(format!("unchanged {key}"), structured);
        }
        let args = json!({"key": key, "content": about, "meta": meta, "op_id": args["op_id"]});
        let mut result = self.set_fact(&args, "file_ref");
        if let Some(structured) = result["structuredContent"].as_object_mut() {
            structured.insert("key".into(), json!(key));
            structured.insert("blake3".into(), json!(blake3));
            structured.insert("unchanged".into(), json!(false));
        }
        result
    }

    /// Reads the ref of a file, with its status now: `ok`, `changed` or `missing`. With
    /// `versions`, every kept revision too, newest first, and `on_disk`: the one whose bytes
    /// are on disk now. A folder lists the refs under it.
    fn file_get(&mut self, args: &Value) -> Value {
        let path = match string(args, "path").and_then(|p| p.ok_or("path is required".into())) {
            Ok(path) => path,
            Err(message) => return tool_error(message),
        };
        let path = resolve(&path);
        let key = match file_key(&path) {
            Ok(key) => key,
            Err(message) => return tool_error(message),
        };
        if path.is_dir() {
            return self.file_list(&key);
        }
        let current = self.fact_get(&json!({"key": key}));
        if current["isError"] == true {
            return current;
        }
        let fact = &current["structuredContent"]["fact"];
        if fact.is_null() {
            return answer(format!("no ref for {key}"), json!({"ref": null}));
        }
        let mut hash = None;
        let status = file_status(&path, &fact["meta"]["file"], &mut hash);
        let mut text =
            vec![format!("{key} [{status}]: {}", fact["content"].as_str().unwrap_or(""))];
        let mut structured = json!({"ref": file_ref_json(fact, status)});
        if args["versions"] != true {
            return answer(text.join("\n"), structured);
        }
        let target = format!("/v1/facts/history?key={}&max_bytes={}", encode(&key), 1 << 20);
        let history = self
            .read("file_get", &target, "revisions", |reply| answer(String::new(), reply.clone()));
        if history["isError"] == true {
            return history;
        }
        let revisions = history["structuredContent"]["revisions"].as_array().cloned();
        let versions: Vec<Value> = revisions
            .unwrap_or_default()
            .iter()
            // A forgotten revision is a placeholder with no file. It is no version.
            .filter(|revision| revision["deleted"] != true && revision["redacted"] != true)
            .map(|revision| {
                let file = &revision["meta"]["file"];
                json!({"lsn": revision["lsn"], "commit_time_ns": revision["commit_time_ns"],
                       "about": revision["content"], "bytes": file["bytes"],
                       "blake3": file["blake3"], "mime": file["mime"]})
            })
            .collect();
        let on_disk = match status {
            "missing" => None,
            _ => hash.or_else(|| fact["meta"]["file"]["blake3"].as_str().map(str::to_owned)),
        };
        let on_disk = on_disk.and_then(|hash| {
            versions
                .iter()
                .find(|version| version["blake3"] == hash.as_str())
                .map(|v| v["lsn"].clone())
        });
        for version in &versions {
            let short: String = version["blake3"].as_str().unwrap_or("").chars().take(12).collect();
            let about = version["about"].as_str().unwrap_or("");
            text.push(format!(
                "lsn {} {} bytes {short}: {about}",
                version["lsn"], version["bytes"]
            ));
        }
        text.push(match &on_disk {
            Some(lsn) => format!("on disk: lsn {lsn}"),
            None => "on disk: no saved version".into(),
        });
        structured["versions"] = json!(versions);
        structured["on_disk"] = on_disk.unwrap_or(Value::Null);
        answer(text.join("\n"), structured)
    }

    /// The refs under the folder whose key is `key`, up to 200, each with its status.
    fn file_list(&mut self, key: &str) -> Value {
        let prefix = if key.ends_with('/') { key.to_owned() } else { format!("{key}/") };
        let listed = self.fact_list(&json!({"prefix": prefix, "limit": 200}));
        if listed["isError"] == true {
            return listed;
        }
        let facts = listed["structuredContent"]["facts"].as_array().cloned().unwrap_or_default();
        let mut text = Vec::new();
        let refs: Vec<Value> = facts
            .iter()
            .map(|fact| {
                let path = file_path(fact["key"].as_str().unwrap_or(""));
                let status = file_status(&path, &fact["meta"]["file"], &mut None);
                let about = fact["content"].as_str().unwrap_or("");
                text.push(format!("{} [{status}]: {about}", fact["key"].as_str().unwrap_or("")));
                file_ref_json(fact, status)
            })
            .collect();
        if text.is_empty() {
            text.push(format!("no refs under {prefix}"));
        }
        let next = listed["structuredContent"]["next"].clone();
        if let Some(next) = next.as_str() {
            text.push(format!("more: list a narrower folder, or fact_list with after={next}"));
        }
        answer(text.join("\n"), json!({"refs": refs, "next": next}))
    }

    /// Posts a write under one new retry key, judged by the outcome rule across attempts.
    fn write(&mut self, target: &str, body: Value) -> Value {
        self.write_checked(target, body, None).0
    }

    /// [`Client::write`], and whether the write was refused as a `conflict` with its `if_lsn`.
    /// `op_key` from [`Client::op_key`] replaces the random retry key, so a later call can
    /// retry this one.
    fn write_checked(
        &mut self,
        target: &str,
        mut body: Value,
        op_key: Option<String>,
    ) -> (Value, bool) {
        let op_id = op_key.is_some();
        match op_key.map_or_else(|| crate::random_hex(16), Ok) {
            Ok(key) => body["idem_key"] = json!(key),
            Err(error) => return (tool_error(crate::platform::no_random(error)), false),
        }
        let (mut merge, mut reasons, mut conflict) = (Merge::default(), Vec::new(), false);
        let result = self.retry("POST", target, body.to_string().as_bytes(), |reply| {
            let (attempt, detail) = match &reply {
                Ok(reply) => match reply["outcome"].as_str().and_then(outcome::parse) {
                    Some(outcome) => (Attempt::Answered(outcome), describe(reply)),
                    None => (Attempt::TransportError, "malformed response".into()),
                },
                Err((attempt, error)) => (*attempt, error.clone()),
            };
            let detail = note(&mut reasons, detail);
            match (merge.record(attempt), reply) {
                (Some(Outcome::Committed), Ok(reply)) => Ok(committed(&reply, target)),
                // Nothing was written, and a retry is refused the same way until a resume.
                (Some(Outcome::NotCommitted), Ok(reply)) if reply["error"] == "paused" => {
                    let message = reply["message"].as_str().unwrap_or("capture is paused");
                    Ok(tool_error(format!("paused: {message}")))
                }
                // Only an op_id can bring 1 key with 2 payloads: the engine refuses the second.
                (Some(Outcome::NotCommitted), Ok(reply))
                    if op_id && reply["error"] == "idempotency_conflict" =>
                {
                    Ok(tool_error(OP_ID_REUSED.into()))
                }
                (Some(outcome), reply) => {
                    let refused = reply.is_ok_and(|reply| reply["error"] == "conflict");
                    conflict = outcome == Outcome::NotCommitted && refused;
                    Ok(failed(outcome, &detail, op_id))
                }
                (None, _) => Err(failed(merge.finish(), &detail, op_id)),
            }
        });
        (result, conflict)
    }

    /// Reads the pause switches. A server older than pauses answers 404: the error then says
    /// so with [`OLDER_SERVER`].
    fn pauses(&mut self) -> Value {
        let mut reasons = Vec::new();
        self.retry("GET", "/v1/pause", &[], |reply| match reply {
            Ok(reply) if reply["apps"].is_array() => Ok(answer(String::new(), reply)),
            Ok(reply) if reply["error"] == "not_found" => Ok(tool_error(OLDER_SERVER.into())),
            Ok(reply) => {
                let detail = note(&mut reasons, describe(&reply));
                Ok(tool_error(format!("reading the pause switches failed: {detail}")))
            }
            Err((_, error)) => Err(tool_error(format!(
                "reading the pause switches failed: {}",
                note(&mut reasons, error)
            ))),
        })
    }

    fn recent(&mut self, args: &Value) -> Value {
        let query = (|| {
            let session = session_arg(args)?.unwrap_or_else(|| self.session.clone());
            let max_bytes = number(args, "max_bytes", 64 << 10)?;
            Ok::<_, String>((number(args, "n", 20)?.min(200), session, max_bytes))
        })();
        let (n, session, max_bytes) = match query {
            Ok(query) => query,
            Err(message) => return tool_error(message),
        };
        let (agent, session) = (encode(&self.agent), encode(&session));
        let target =
            format!("/v1/window?agent={agent}&session={session}&last={n}&max_bytes={max_bytes}");
        self.read("memory_recent", &target, "turns", turns)
    }

    fn search(&mut self, args: &Value) -> Value {
        let preview = args["query"].as_str().filter(|_| args["max_bytes"].is_null());
        match search_target(args) {
            Ok((target, ranked)) => self.read_new(
                "memory_search",
                &target,
                "hits",
                |reply| hits(reply, preview),
                ranked,
            ),
            Err(message) => tool_error(message),
        }
    }

    /// Sends a read until it is answered. The reply field `field` marks success.
    fn read(
        &mut self,
        tool: &str,
        target: &str,
        field: &str,
        render: fn(&Value) -> Value,
    ) -> Value {
        self.read_new(tool, target, field, render, false)
    }

    /// [`Self::read`]. With `new_param`, a 400 for an unknown query parameter means the server
    /// predates a parameter in `target`. Then the error says to restart the server.
    fn read_new(
        &mut self,
        tool: &str,
        target: &str,
        field: &str,
        render: impl Fn(&Value) -> Value,
        new_param: bool,
    ) -> Value {
        let mut reasons = Vec::new();
        self.retry("GET", target, &[], |reply| match reply {
            Ok(reply) if reply.get(field).is_some() => Ok(render(&reply)),
            Ok(reply) if new_param && unknown_param(&reply) => {
                Ok(tool_error(format!("{tool} failed: {OLDER_SERVER}")))
            }
            Ok(reply) => {
                let detail = note(&mut reasons, describe(&reply));
                Ok(tool_error(format!("{tool} failed: {detail}")))
            }
            Err((_, error)) => {
                Err(tool_error(format!("{tool} failed: {}", note(&mut reasons, error))))
            }
        })
    }

    /// Whether the last connect failed in a way a retry within the same call cannot fix.
    fn stuck(&self) -> bool {
        matches!(&self.transport, Transport::Http { launch, .. } if launch.stuck())
    }

    /// Sends one request, reconnecting before each attempt, until `judge` returns `Ok`.
    /// `Err` holds the result to report if the deadline passes first.
    fn retry(
        &mut self,
        method: &str,
        target: &str,
        body: &[u8],
        mut judge: impl FnMut(Result<Value, (Attempt, String)>) -> Result<Value, Value>,
    ) -> Value {
        let Transport::Http { retry_deadline, .. } = &self.transport else {
            // In-process, nothing is lost on the way, so the first answer is final.
            let reply = self.request(method, target, body, Instant::now());
            return judge(reply).unwrap_or_else(|result| result);
        };
        let deadline = Instant::now() + *retry_deadline;
        let mut backoff = FIRST_BACKOFF;
        loop {
            let reply = self.request(method, target, body, deadline);
            match judge(reply) {
                Ok(result) => return result,
                Err(result) if self.stuck() => return result,
                Err(result) if Instant::now() + backoff + MIN_ATTEMPT > deadline => return result,
                Err(_) => std::thread::sleep(jitter(backoff)),
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    /// One attempt, connect included, bounded by the call's deadline.
    fn request(
        &mut self,
        method: &str,
        target: &str,
        body: &[u8],
        deadline: Instant,
    ) -> Result<Value, (Attempt, String)> {
        let (token, launch) = match &mut self.transport {
            Transport::Http { token, launch, .. } => (token, launch),
            Transport::Local { engine, access } => {
                let path = target.split_once('?').map_or(target, |(path, _)| path);
                let route = crate::api::tenant_route(method, path);
                let route = route.ok_or((Attempt::NotSent, format!("no route {method} {path}")))?;
                let response = crate::api::dispatch(engine, access, route, target, body.to_vec());
                return serde_json::from_slice(&response.body)
                    .map_err(|_| (Attempt::TransportError, "response is not JSON".into()));
            }
        };
        let connect_by = deadline.checked_sub(MIN_ATTEMPT).unwrap_or(deadline);
        // Checked before connecting and before sending. Nothing sent merges as
        // not_committed, which never clears an earlier unknown.
        let reserve = || {
            let late = (Attempt::NotSent, "less than 2 s left before the deadline".to_owned());
            (Instant::now() < connect_by).then_some(()).ok_or(late)
        };
        reserve()?;
        let (mut stream, host) =
            launch.connect(connect_by).map_err(|e| (Attempt::NotSent, e.to_string()))?;
        reserve()?;
        let auth = format!("Bearer {}", token.expose());
        let headers = [("Host", host.as_str()), ("Authorization", auth.as_str())];
        let lost = |error: String| (Attempt::TransportError, error);
        let max = crate::api::MAX_RESPONSE_BYTES;
        let response =
            crate::http::exchange(&mut *stream, method, target, &headers, body, deadline, max);
        let response = response.map_err(|error| lost(error.to_string()))?;
        serde_json::from_slice(&response.body).map_err(|_| lost("response is not JSON".into()))
    }
}

fn number(args: &Value, name: &str, default: u64) -> Result<u64, String> {
    match &args[name] {
        Value::Null => Ok(default),
        value => value.as_u64().ok_or(format!("{name} must be a whole number")),
    }
}

/// A tool result with one text block.
fn answer(text: String, structured: Value) -> Value {
    json!({"content": [{"type": "text", "text": text}], "structuredContent": structured})
}

fn string(args: &Value, name: &str) -> Result<Option<String>, String> {
    match &args[name] {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text.clone())),
        _ => Err(format!("{name} must be a string")),
    }
}

/// The `session` argument. A model may fill an optional field with "", so an empty one is
/// absent too: a note in session "" would never reach the session-start block.
pub(crate) fn session_arg(args: &Value) -> Result<Option<String>, String> {
    Ok(string(args, "session")?.filter(|session| !session.is_empty()))
}

/// Adds a reason once and returns every reason so far, in order. The last alone would
/// depend on timing.
fn note(reasons: &mut Vec<String>, reason: String) -> String {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
    reasons.join("; ")
}

/// The `/v1/search` target for `memory_search`'s `args`, and whether it sends a parameter an
/// older server may not know: `order` or `kind`. Ranked unless `order` is "newest". Newest
/// sends no `order`, as before ranked search, so an older server still answers it.
fn search_target(args: &Value) -> Result<(String, bool), String> {
    let query = string(args, "query")?.ok_or("query is required")?;
    let limit = number(args, "limit", 10)?.clamp(1, 50);
    let max_bytes = number(args, "max_bytes", crate::api::DEFAULT_WINDOW_BYTES as u64)?;
    let order = match (&args["order"], args["order"].as_str()) {
        (Value::Null, _) | (_, Some("relevance")) => "&order=relevance",
        (_, Some("hybrid")) => "&order=hybrid",
        (_, Some("newest")) => "",
        _ => return Err("order must be relevance, hybrid or newest".to_owned()),
    };
    let kind = match (&args["kind"], args["kind"].as_str()) {
        (Value::Null, _) => "",
        (_, Some("fact")) => "&kind=fact",
        (_, Some("turn")) => "&kind=turn",
        _ => return Err("kind must be fact or turn".to_owned()),
    };
    let newest = order.is_empty();
    let mut target =
        format!("/v1/search?q={}{order}{kind}&limit={limit}&max_bytes={max_bytes}", encode(&query));
    if !args["before"].is_null() {
        target += &format!("&before={}", number(args, "before", 0)?);
    }
    // A q over 1024 bytes gets the same 400 from any server, so it says nothing of the version.
    Ok((target, (!newest || !kind.is_empty()) && query.len() <= 1024))
}

/// Whether `reply` is the 400 a server sends for a query parameter it doesn't know.
fn unknown_param(reply: &Value) -> bool {
    let message = reply["message"].as_str().unwrap_or_default();
    reply["error"] == "invalid_input" && message.starts_with("unknown query parameter")
}

/// The server's error kind and message, for the model.
fn describe(reply: &Value) -> String {
    let error = reply["error"].as_str().unwrap_or("no error kind");
    match reply["message"].as_str() {
        Some(message) => format!("{error}: {message}"),
        None => error.to_owned(),
    }
}

/// Hides secrets in a write's `content` and `meta` strings. Returns what it hid.
pub(crate) fn redact(object: &mut Value) -> Counts {
    let (redactor, mut hidden) = (Redactor::from_env(), Counts::new());
    for field in ["content", "meta"] {
        if let Some(value) = object.get_mut(field) {
            redactor.json(value, &mut hidden);
        }
    }
    hidden
}

/// Adds `"redacted": {"<type>": <count>}` to a committed write's result, when anything was
/// hidden.
fn reported(mut result: Value, hidden: Counts) -> Value {
    if hidden.is_empty() || result["structuredContent"].is_null() {
        return result;
    }
    let counts = json!(hidden);
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    result["content"][0]["text"] = json!(format!("{text}; redacted {counts}"));
    result["structuredContent"]["redacted"] = counts;
    result
}

/// One `structuredContent` shape per tool, `seq` for appends only, and `txn` and `cutoff`
/// for forgets only. Receipt fields are null when the server had no receipt.
fn committed(reply: &Value, target: &str) -> Value {
    let append = target == "/v1/append";
    let lsn = &reply[if append { "last_lsn" } else { "lsn" }];
    let mut structured =
        json!({"committed": true, "lsn": lsn, "deduplicated": reply["deduplicated"]});
    let (name, number) = if append { ("seq", &reply["seqs"][0]) } else { ("lsn", lsn) };
    if append {
        structured["seq"] = number.clone();
    }
    if target == "/v1/forget" {
        (structured["txn"], structured["cutoff"]) = (reply["txn"].clone(), reply["cutoff"].clone());
    }
    if target == "/v1/pause" {
        structured["changed"] = json!(reply["changed"] != false);
        structured["paused"] = reply["paused"].clone();
    }
    let mut text = match number {
        Value::Null => "committed, receipt unavailable".into(),
        number => format!("committed {name}={number}"),
    };
    // Some hosts show the model only the text.
    if reply["deduplicated"] == true {
        text += DEDUPLICATED;
    }
    answer(text, structured)
}

fn fact(reply: &Value) -> Value {
    let fact = &reply["fact"];
    let text = match fact["content"].as_str() {
        Some("") => "(empty)".into(),
        Some(content) => content.to_owned(),
        None => "no current value".into(),
    };
    answer(text, json!({"fact": fact}))
}

fn saved(item: &Value) -> String {
    crate::hook::date(&item["commit_time_ns"]).map(|date| format!("{date} ")).unwrap_or_default()
}

fn facts(reply: &Value) -> Value {
    let facts = reply["facts"].as_array().map(Vec::as_slice).unwrap_or_default();
    let field = |fact: &Value, name: &str| fact[name].as_str().unwrap_or_default().to_owned();
    let mut text: Vec<String> = facts
        .iter()
        .map(|fact| format!("{}{}: {}", saved(fact), field(fact, "key"), field(fact, "content")))
        .collect();
    let next = reply["next"].as_str();
    if text.is_empty() {
        text.push("no current facts".into());
    }
    if let Some(next) = next {
        text.push(format!("more: call again with after={next}"));
    }
    answer(text.join("\n"), json!({"facts": facts, "next": reply["next"]}))
}

fn history(reply: &Value) -> Value {
    let revisions = reply["revisions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut text: Vec<String> = revisions
        .iter()
        .map(|revision| {
            let lsn = &revision["lsn"];
            if revision["redacted"] == true {
                let gone = if revision["purged"] == true { "erased" } else { "forgotten" };
                return format!("lsn {lsn} ({gone})");
            }
            let agent = revision["agent"].as_str().unwrap_or_default();
            let content = if revision["deleted"] == true {
                "(deleted)"
            } else {
                revision["content"].as_str().unwrap_or_default()
            };
            format!("lsn {lsn}{} by {agent}: {content}", at(&revision["commit_time_ns"]))
        })
        .collect();
    let (truncated, next) = (reply["truncated"] == true, &reply["next"]);
    if text.is_empty() {
        let empty = if next.is_u64() { "no revisions in this range" } else { "no revisions" };
        text.push(empty.into());
    }
    if next.is_u64() {
        text.push(format!("more: call fact_history again with before={next}"));
    } else if truncated {
        // An older server sends no `next`. Only a bigger budget shows more there.
        text.push("more: older revisions were cut; raise max_bytes".into());
    }
    answer(text.join("\n"), json!({"revisions": revisions, "truncated": truncated, "next": next}))
}

/// ` at <UTC time>` for a commit time in ns, or nothing without one.
fn at(ns: &Value) -> String {
    ns.as_u64().map(|ns| format!(" at {}", crate::export::utc(ns))).unwrap_or_default()
}

fn boundary(text: &str, mut bytes: usize) -> usize {
    while !text.is_char_boundary(bytes) {
        bytes -= 1;
    }
    bytes
}

fn next_boundary(text: &str, mut bytes: usize) -> usize {
    while !text.is_char_boundary(bytes) {
        bytes += 1;
    }
    bytes
}

/// Pick the window with the most distinct query words. Keep offsets in the original UTF-8.
fn excerpt<'a>(content: &'a str, words: &[(String, Option<String>)], size: usize) -> &'a str {
    let mut last = vec![None; words.len()];
    let (mut best, mut start) = (0, 0);
    let mut lower = String::new();
    let mut offsets = Vec::new();
    for (at, c) in content.char_indices() {
        lower.extend(c.to_lowercase());
        // Lowercasing can change the byte length, as with İ.
        offsets.resize(lower.len(), at);
        let mut matched = false;
        for (i, (word, stem)) in words.iter().enumerate() {
            for form in std::iter::once(word).chain(stem) {
                if lower.ends_with(form) {
                    last[i] = Some(offsets[lower.len() - form.len()]);
                    matched = true;
                }
            }
        }
        if !matched {
            continue;
        }
        let end = at + c.len_utf8();
        let in_range = last.iter().flatten().filter(|&&pos| end - pos <= size);
        let count = in_range.clone().count();
        if count > best {
            best = count;
            let first = in_range.min().copied().unwrap_or(at);
            let spare = size - (end - first);
            start = first.saturating_sub(spare / 2).min(content.len() - size);
            if best == words.len() {
                break;
            }
        }
    }
    &content[next_boundary(content, start)..boundary(content, start + size)]
}

fn hits(reply: &Value, preview: Option<&str>) -> Value {
    let hits = reply["hits"].as_array().map(Vec::as_slice).unwrap_or_default();
    let count = hits.len().clamp(1, 50);
    let (share, label_bytes) = (8_000 / count, 1_600 / count.min(10));
    let terms = preview.map(atticdb_core::ranked_terms);
    let mut text = Vec::new();
    let mut cut = false;
    let mut cut_key = false;
    for hit in hits {
        let field = |name: &str| hit[name].as_str().unwrap_or_default();
        let mut label = match hit["kind"].as_str() {
            Some("fact") => format!("fact {}", field("key")),
            _ => {
                format!("{}/{} #{} {}", field("agent"), field("session"), hit["seq"], field("role"))
            }
        };
        // Leave room for dates, cut markers and both hints even with 10 long keys.
        if preview.is_some() && label.len() > label_bytes {
            let half = (label_bytes - 3) / 2;
            let left = boundary(&label, half);
            let right = next_boundary(&label, label.len() - half);
            label.replace_range(left..right, "...");
            cut_key |= hit["kind"] == "fact";
            cut = true;
        }
        let content = field("content");
        let mut line = format!("{}[{label}] ", saved(hit));
        if let Some(words) = terms.as_ref().filter(|_| content.len() > share) {
            line.push_str(excerpt(content, words, share));
            line.push_str(" (cut)");
            cut = true;
        } else {
            line.push_str(content);
        }
        text.push(line);
    }
    if text.is_empty() {
        text.push("no matches".into());
    }
    if let Some(next) = reply["next"].as_u64() {
        text.push(format!("more: call again with before={next}"));
    }
    if cut_key {
        text.push("Full keys and text: call again with max_bytes.".into());
    } else if cut {
        text.push("Full text: call again with max_bytes, or use fact_get for a fact.".into());
    }
    answer(text.join("\n"), json!({"hits": hits, "next": reply["next"]}))
}

/// The error for a write that didn't commit. With `op_id`, an unknown outcome says that a
/// retry with the same op_id is safe.
fn failed(outcome: Outcome, detail: &str, op_id: bool) -> Value {
    tool_error(match outcome {
        Outcome::NotCommitted => {
            format!("not_committed: nothing was written ({detail}); calling again is safe")
        }
        _ if op_id => format!(
            "unknown: the write may be saved. Call again with the same op_id: it saves at most \
             once ({detail})"
        ),
        _ => format!(
            "unknown: the write may be saved, and repeating the call may duplicate it ({detail})"
        ),
    })
}

fn turns(reply: &Value) -> Value {
    let turns = reply["turns"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut text: Vec<String> = turns
        .iter()
        .map(|turn| {
            if turn["redacted"] == true {
                let gone = if turn["purged"] == true { "erased" } else { "forgotten" };
                return format!("#{} ({gone})", turn["seq"]);
            }
            let content = turn["content"].as_str().unwrap_or_default();
            let role = turn["role"].as_str().unwrap_or_default();
            let meta = match &turn["meta"] {
                Value::Null => String::new(),
                meta => format!(" meta={meta}"),
            };
            format!("{}#{} {role}{meta}: {content}", saved(turn), turn["seq"])
        })
        .collect();
    if reply["truncated"] == true {
        text.push("(older turns left out to fit max_bytes)".into());
    }
    let text = if text.is_empty() { "no turns".into() } else { text.join("\n") };
    answer(text, json!({"turns": turns, "truncated": reply["truncated"]}))
}

/// The `key` argument of a fact read. It's refused over 1024 bytes, the fact write limit, so
/// no request carries it.
fn read_key(args: &Value) -> Result<String, String> {
    let key = string(args, "key")?.ok_or("key is required")?;
    if key.len() > 1024 {
        return Err("key is too long: it is over 1024 bytes".into());
    }
    Ok(key)
}

/// The facts key of a file ref: `file` and the absolute path with `/` separators, so a folder
/// is a key prefix. Keys are at most 1024 bytes.
fn file_key(path: &std::path::Path) -> Result<String, String> {
    let text = path.to_str().ok_or("path must be UTF-8")?;
    // Windows `canonicalize` returns `\\?\C:\...`, and `\\?\UNC\server\share\...` for shares and
    // mapped drives. A share's key is `file//server/share/...`.
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_owned(),
    };
    let text = text.replace('\\', "/");
    let key = if text.starts_with('/') { format!("file{text}") } else { format!("file/{text}") };
    if key.len() > 1024 {
        return Err("path is too long: its key is over 1024 bytes".into());
    }
    Ok(key)
}

/// The path of a file ref key.
fn file_path(key: &str) -> PathBuf {
    let rest = key.strip_prefix("file").unwrap_or(key);
    if cfg!(windows) {
        if rest.starts_with("//") {
            return PathBuf::from(rest.replace('/', "\\"));
        }
        if let Some(drive) = rest.strip_prefix('/').filter(|d| d.as_bytes().get(1) == Some(&b':')) {
            return PathBuf::from(drive);
        }
    }
    PathBuf::from(rest)
}

/// `path` as `canonicalize` gives it. A path that no longer exists keeps its nearest existing
/// ancestor's real path, so a deleted file finds the key it was saved under.
fn resolve(path: &str) -> PathBuf {
    use std::path::Component;
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let Ok(absolute) = std::path::absolute(path) else { return PathBuf::from(path) };
    let parts: Vec<Component> = absolute.components().collect();
    for end in (1..parts.len()).rev() {
        let Ok(mut real) = std::fs::canonicalize(parts[..end].iter().collect::<PathBuf>()) else {
            continue;
        };
        for part in &parts[end..] {
            match part {
                Component::ParentDir => {
                    real.pop();
                }
                Component::CurDir => {}
                part => real.push(part),
            }
        }
        return real;
    }
    absolute
}

/// Size and modified time in ns of a regular file. `None` for anything else.
fn stat(path: &std::path::Path) -> Option<(u64, u64)> {
    let metadata = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
    let modified = metadata.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((metadata.len(), u64::try_from(modified.as_nanos()).unwrap_or(u64::MAX)))
}

fn hash_file(path: &std::path::Path) -> Result<String, String> {
    let mut hasher = blake3::Hasher::new();
    let file = std::fs::File::open(path).map_err(|error| format!("cannot read file: {error}"))?;
    hasher.update_reader(file).map_err(|error| format!("cannot read file: {error}"))?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// `missing`, `ok` or `changed`. When size or modified time differ, the hash decides, and
/// `hash` keeps it.
fn file_status(path: &std::path::Path, saved: &Value, hash: &mut Option<String>) -> &'static str {
    let Some((bytes, modified_ns)) = stat(path) else { return "missing" };
    if saved["bytes"] == bytes && saved["modified_ns"] == modified_ns {
        return "ok";
    }
    *hash = hash_file(path).ok();
    match hash {
        Some(hash) if saved["blake3"] == hash.as_str() => "ok",
        _ => "changed",
    }
}

fn file_ref_json(fact: &Value, status: &str) -> Value {
    json!({"key": fact["key"], "about": fact["content"], "lsn": fact["lsn"],
           "commit_time_ns": fact["commit_time_ns"], "file": fact["meta"]["file"],
           "status": status})
}

fn mime(path: &std::path::Path) -> &'static str {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "csv" => "text/csv",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn tool_error(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": true})
}

/// Percent-encodes a query value.
pub(crate) fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// A random wait between half and all of `backoff`, so retrying adapters spread out.
fn jitter(backoff: Duration) -> Duration {
    use std::hash::{BuildHasher, Hasher};
    let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
    let half = backoff / 2;
    half + Duration::from_nanos(random % (half.as_nanos() as u64 + 1))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn rendered(reply: Value) -> String {
        history(&reply)["content"][0]["text"].as_str().unwrap_or_default().to_owned()
    }

    /// Newest with an explicit budget sends the request from before ranked search, byte for byte.
    #[test]
    fn search_targets_send_order_only_to_rank() {
        let target = |args: Value| search_target(&args);
        let newest =
            target(json!({"query": "a b", "order": "newest", "before": 7, "max_bytes": 65536}));
        let old = "/v1/search?q=a%20b&limit=10&max_bytes=65536&before=7".to_owned();
        assert_eq!(newest, Ok((old, false)));
        let ranked = "/v1/search?q=a%20b&order=relevance&limit=10&max_bytes=1048576".to_owned();
        assert_eq!(target(json!({"query": "a b"})), Ok((ranked.clone(), true)));
        assert_eq!(target(json!({"query": "a b", "order": "relevance"})), Ok((ranked, true)));
        let hybrid = "/v1/search?q=a%20b&order=hybrid&limit=10&max_bytes=1048576".to_owned();
        assert_eq!(target(json!({"query": "a b", "order": "hybrid"})), Ok((hybrid, true)));
        let long = target(json!({"query": "x".repeat(1025)})).unwrap();
        assert!(long.0.contains("&order=relevance") && !long.1, "a long q is 400 anywhere");
        let facts = "/v1/search?q=a%20b&order=relevance&kind=fact&limit=10&max_bytes=1048576";
        assert_eq!(target(json!({"query": "a b", "kind": "fact"})), Ok((facts.to_owned(), true)));
        // An older server doesn't know kind, even in newest order.
        let turns = "/v1/search?q=a%20b&kind=turn&limit=10&max_bytes=1048576".to_owned();
        let newest = json!({"query": "a b", "order": "newest", "kind": "turn"});
        assert_eq!(target(newest), Ok((turns, true)));
        for kind in [json!("facts"), json!(1), json!("")] {
            let bad = target(json!({"query": "a", "kind": kind}));
            assert_eq!(bad, Err("kind must be fact or turn".to_owned()), "{kind}");
        }
        for order in [json!("oldest"), json!(1), json!("")] {
            let bad = target(json!({"query": "a", "order": order}));
            assert_eq!(bad, Err("order must be relevance, hybrid or newest".to_owned()), "{order}");
        }
        let refused = json!({"error": "invalid_input",
                             "message": "unknown query parameter, or q over 1024 bytes"});
        assert!(unknown_param(&refused));
        assert!(!unknown_param(&json!({"error": "invalid_input", "message": "q is required"})));
    }

    #[test]
    fn an_empty_page_with_next_says_the_range_is_empty() {
        let text = rendered(json!({"revisions": [], "truncated": true, "next": 5}));
        assert_eq!(text, "no revisions in this range\nmore: call fact_history again with before=5");
        assert_eq!(
            rendered(json!({"revisions": [], "truncated": false, "next": null})),
            "no revisions"
        );
    }

    /// A fresh in-memory store.
    fn store() -> Arc<Engine> {
        use atticdb_core::EngineOptions;
        use atticdb_tape::{SimDisk, SystemClock};
        let disk = Arc::new(SimDisk::new(4));
        let opened = Engine::open_with(disk, Arc::new(SystemClock), "db", EngineOptions::default());
        Arc::new(opened.unwrap())
    }

    /// A client with guarded fact writes on `engine` as tenant `a`.
    fn guarded_on(engine: Arc<Engine>) -> Client {
        let mut client = Client::local(engine, Access::owner("a"));
        client.guard_facts();
        client
    }

    /// A client with guarded fact writes on a fresh in-memory store.
    fn guarded() -> Client {
        guarded_on(store())
    }

    fn committed(client: &mut Client, args: Value, case: &str) {
        let result = client.call("fact_set", &args).unwrap();
        assert_eq!(result["structuredContent"]["committed"], true, "{case}: {result}");
    }

    #[test]
    fn reads_of_missing_keys_remember_nothing() {
        let mut client = guarded();
        for i in 0..100 {
            let got = client.call("fact_get", &json!({"key": format!("repo/gone/{i}")})).unwrap();
            assert_ne!(got["isError"], true, "{got}");
        }
        assert_eq!(client.seen_len(), 0, "a missing key already means if_lsn 0");
        committed(&mut client, json!({"key": "repo/k", "content": "one"}), "set");
        assert_eq!(client.seen_len(), 1);
        committed(&mut client, json!({"key": "repo/k", "delete": true}), "delete");
        assert_eq!(client.seen_len(), 0, "a delete leaves no current value to remember");
        committed(&mut client, json!({"key": "repo/k", "content": "two"}), "set after delete");
    }

    /// Paging through more keys than the cap keeps `seen` at the cap, least recently used
    /// out first. An evicted key reads as never seen: its write conflicts once, and the retry
    /// commits, as D107 recovers (D120).
    #[test]
    fn seen_keeps_at_most_the_cap_of_recent_keys() {
        let engine = store();
        let key = |i: usize| format!("repo/{i:05}");
        // 8 writers, so group commit batches the fill.
        std::thread::scope(|scope| {
            for first in 0..8 {
                let engine = &engine;
                scope.spawn(move || {
                    for i in (first..SEEN_CAP + 100).step_by(8) {
                        let fact = atticdb_core::NewFact {
                            key: key(i),
                            content: b"v".to_vec(),
                            meta: Vec::new(),
                            agent: "w".into(),
                        };
                        engine.fact_put("a", fact, None, None).unwrap();
                    }
                });
            }
        });
        let mut client = guarded_on(engine);
        let (mut after, mut listed) = (None::<String>, 0);
        loop {
            let mut args = json!({"prefix": "repo/", "limit": 200});
            if let Some(after) = &after {
                args["after"] = json!(after);
            }
            let page = client.call("fact_list", &args).unwrap();
            let facts = page["structuredContent"]["facts"].as_array().unwrap();
            listed += facts.len();
            assert!(client.seen_len() <= SEEN_CAP, "{} after {listed}", client.seen_len());
            match page["structuredContent"]["next"].as_str() {
                Some(next) => after = Some(next.to_owned()),
                None => break,
            }
        }
        assert_eq!(listed, SEEN_CAP + 100, "every key was listed");
        assert_eq!(client.seen_len(), SEEN_CAP, "the first 100 keys were evicted");

        let set = |client: &mut Client, i: usize| {
            client.call("fact_set", &json!({"key": key(i), "content": "new"})).unwrap()
        };
        // Key 100 is the oldest kept. Reading it again makes key 101 the oldest.
        let read = client.call("fact_get", &json!({"key": key(100)})).unwrap();
        assert_eq!(read["content"][0]["text"], "v", "{read}");
        let kept = set(&mut client, SEEN_CAP + 99);
        assert_eq!(kept["structuredContent"]["committed"], true, "a kept key writes: {kept}");
        let evicted = set(&mut client, 0);
        assert_eq!(evicted["isError"], true, "an evicted key sends if_lsn 0: {evicted}");
        let text = evicted["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("conflict:") && text.contains("\nv\n"), "{text}");
        let retry = set(&mut client, 0);
        assert_eq!(retry["structuredContent"]["committed"], true, "the retry commits: {retry}");
        assert_eq!(client.seen_len(), SEEN_CAP, "the conflict read evicted key 101");
        let refreshed = set(&mut client, 100);
        assert_eq!(refreshed["structuredContent"]["committed"], true, "{refreshed}");
        assert_eq!(set(&mut client, 101)["isError"], true, "key 101 was the least recently used");
    }

    #[test]
    fn a_read_key_over_1024_bytes_is_refused() {
        let mut client = guarded();
        let long = "k".repeat(1025);
        for tool in ["fact_get", "fact_history"] {
            let result = client.call(tool, &json!({"key": long})).unwrap();
            assert_eq!(result["isError"], true, "{tool}: {result}");
            let text = &result["content"][0]["text"];
            assert_eq!(text, "key is too long: it is over 1024 bytes", "{tool}");
        }
        let got = client.call("fact_get", &json!({"key": "k".repeat(1024)})).unwrap();
        assert_ne!(got["isError"], true, "1024 bytes is allowed: {got}");
        assert_eq!(client.seen_len(), 0);
    }

    #[test]
    fn an_older_server_without_next_gets_the_old_hint() {
        let reply =
            json!({"revisions": [{"lsn": 9, "agent": "a", "content": "x"}], "truncated": true});
        let text = rendered(reply);
        assert_eq!(text, "lsn 9 by a: x\nmore: older revisions were cut; raise max_bytes");
    }
}
