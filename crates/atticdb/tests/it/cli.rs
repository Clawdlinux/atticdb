use crate::portable::{Dir, HOME_VARS};
#[cfg(unix)]
use crate::support::{atticdb, data_dir, Holders};
use std::process::{Command, Stdio};
use std::sync::Arc;

/// The `atticdb` binary, without [`HOME_VARS`].
fn bare() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_atticdb"));
    for var in HOME_VARS {
        command.env_remove(var);
    }
    command
}

/// `--version` and `-V` print the name and the version on stdout and exit 0. They take no
/// other args. The home is never read, so a relative `ATTICDB_HOME` does not matter. A source
/// build prints the crate version plus `+dev`. A release build prints `ATTICDB_RELEASE_VERSION`.
#[test]
fn version_flag() {
    let dir = Dir::new();
    let want = match option_env!("ATTICDB_RELEASE_VERSION").filter(|v| !v.is_empty()) {
        Some(release) => format!("atticdb {release}\n"),
        None => format!("atticdb {}+dev\n", env!("CARGO_PKG_VERSION")),
    };
    assert_eq!(format!("atticdb {}\n", atticdb::VERSION), want);
    for flag in ["--version", "-V"] {
        let mut command = bare();
        command.arg(flag).current_dir(&dir.0).env("HOME", dir.0.join("h"));
        let out = command.env("ATTICDB_HOME", "rel").stdin(Stdio::null()).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{flag}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{flag}");
        assert!(out.stderr.is_empty(), "{flag}: {}", String::from_utf8_lossy(&out.stderr));
        assert!(!dir.0.join("h").exists() && !dir.0.join("rel").exists(), "{flag}: no home");

        let mut command = bare();
        command.args([flag, "extra"]).current_dir(&dir.0).env("HOME", dir.0.join("h"));
        let out = command.stdin(Stdio::null()).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{flag} extra");
        assert!(String::from_utf8_lossy(&out.stderr).contains("atticdb --version | -V"));
    }
}

/// Runs `atticdb args` with no terminal, a fresh `HOME` and no home. Returns the exit code,
/// stdout and stderr. It also checks that no home was created.
fn run_bare(args: &[&str]) -> (Option<i32>, String, String) {
    let dir = Dir::new();
    let mut command = bare();
    command.args(args).current_dir(&dir.0).env("HOME", dir.0.join("h"));
    let out = command.stdin(Stdio::null()).output().unwrap();
    assert!(!dir.0.join("h").exists(), "{args:?}: no home");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// No args, `--help`, `-h` and `help` print the help screen on stdout and exit 0, whatever
/// follows them. With no terminal it has no color.
#[test]
fn help_screen() {
    let cases = [
        &[][..],
        &["--help"],
        &["-h"],
        &["help"],
        &["help", "setup"],
        &["help", "bogus"],
        &["--help", "extra"],
        &["-h", "x", "y"],
    ];
    for args in cases {
        let (code, out, err) = run_bare(args);
        assert_eq!(code, Some(0), "{args:?}: {err}");
        assert_eq!(out, atticdb::cli::help(atticdb::cli::Style::Plain, atticdb::VERSION));
        assert!(out.contains("Get started") && !out.contains('\x1b'), "{args:?}: {out}");
        assert!(err.is_empty(), "{args:?}: {err}");
    }
}

/// `help --all` prints every command and flag on stdout and exits 0.
#[test]
fn help_all() {
    let (code, out, err) = run_bare(&["help", "--all"]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, format!("{}\n", atticdb::cli::USAGE));
    assert!(err.is_empty(), "{err}");
}

/// `--help` or `-h` right after a command, or after its verb, prints its usage lines on
/// stdout and exits 0.
#[test]
fn command_help() {
    for (args, command) in [
        (&["search", "--help"][..], "search"),
        (&["fact", "set", "--help"], "fact"),
        (&["connect", "--help"], "connect"),
        (&["fact", "get", "-h"], "fact"),
        (&["--version", "--help"], "--version"),
    ] {
        let (code, out, err) = run_bare(args);
        assert_eq!(code, Some(0), "{args:?}: {err}");
        assert_eq!(Some(out.as_str()), atticdb::cli::command_usage(command).as_deref());
        assert!(out.starts_with(&format!("usage: atticdb {command}")), "{args:?}: {out}");
        assert!(err.is_empty(), "{args:?}: {err}");
    }
    let (_, out, _) = run_bare(&["connect", "--help"]);
    assert!(
        out.ends_with("  claude-desktop  cursor  windsurf\n") && out.contains("apps:  vscode"),
        "{out}"
    );
    for (args, start) in [
        (&["setup", "-h"][..], "usage: atticdb setup"),
        (&["doctor", "-h"], "usage: atticdb doctor"),
    ] {
        let (code, out, err) = run_bare(args);
        assert_eq!(code, Some(0), "{args:?}: {err}");
        assert!(out.starts_with(start) && out.contains("\n\n"), "{args:?}: {out}");
    }
}

/// `-h` or `--help` anywhere but first is a normal argument, so a flag value is written as is.
#[cfg(unix)]
#[test]
fn help_tokens_as_values_are_written() {
    let dir = Dir::new();
    let home = dir.0.join("h");
    std::fs::create_dir_all(&home).unwrap();
    let _holders = Holders(vec![data_dir(&home)]);
    let run = |args: &[&str]| {
        let (code, out, err) = atticdb(&home, &home, args, &[], b"", 0);
        assert_eq!(code, Some(0), "{args:?}: {err}");
        assert!(!out.starts_with("usage:"), "{args:?}: {out}");
        serde_json::from_str::<serde_json::Value>(&out).unwrap_or_else(|e| panic!("{out}: {e}"))
    };
    let printed = run(&["append", "--content", "-h"]);
    assert_eq!(printed["committed"], true, "{printed}");
    let printed = run(&["recent", "--n", "1"]);
    assert_eq!(printed.pointer("/turns/0/content"), Some(&"-h".into()), "{printed}");
    let printed = run(&["fact", "set", "--key", "k", "--content", "--help"]);
    assert_eq!(printed["committed"], true, "{printed}");
    let printed = run(&["fact", "get", "--key", "k"]);
    assert_eq!(printed.pointer("/fact/content"), Some(&"--help".into()), "{printed}");
}

/// A usage error prints a short error on stderr and exits 2. Stdout stays empty.
#[test]
fn usage_errors() {
    let (code, out, err) = run_bare(&["connect", "claude-desktp"]);
    assert_eq!(code, Some(2), "{err}");
    assert_eq!(err.lines().next(), Some("error: unknown app \"claude-desktp\""), "{err}");
    assert!(err.contains("claude-desktop") && !err.contains('\x1b'), "{err}");
    assert!(out.is_empty(), "{out}");

    for (args, first) in [
        (&["bogus"][..], "error: unknown command \"bogus\""),
        (&["bogus", "--help"], "error: unknown command \"bogus\""),
    ] {
        let (code, out, err) = run_bare(args);
        assert_eq!(code, Some(2), "{args:?}: {err}");
        assert_eq!(err.lines().next(), Some(first), "{args:?}: {err}");
        assert!(err.ends_with("  more:  atticdb --help\n"), "{args:?}: {err}");
        assert!(out.is_empty(), "{args:?}: {out}");
    }
}

/// A missing required flag is named by its shell spelling, not by the MCP field name, and
/// exits 2 before any server is reached.
#[test]
fn missing_flags_are_named_by_the_shell_flag() {
    for (args, want) in [
        (&["append"][..], "--content is required"),
        (&["search"], "--query is required"),
        (&["fact", "set"], "--key is required"),
        (&["fact", "set", "--key", "k"], "--content is required, or --delete to remove the key"),
        (&["fact", "get"], "--key is required"),
        (&["fact", "history"], "--key is required"),
        (&["fact", "list"], "--prefix is required"),
        (&["file", "save"], "--path is required"),
        (&["file", "save", "--path", "x"], "--about is required"),
        (&["file", "get"], "--path is required"),
    ] {
        let dir = Dir::new();
        let out = bare()
            .args(args)
            .current_dir(&dir.0)
            .env("HOME", dir.0.join("h"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert_eq!(err, format!("atticdb: {want}\n"), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}

/// A first `append` on a fresh home starts a server and succeeds. Waiting for it is the
/// normal path, so stderr has no "no trusted server" line. `portable` covers Windows.
#[cfg(unix)]
#[test]
fn first_run_is_quiet() {
    let dir = Dir::new();
    let home = dir.0.join("h");
    std::fs::create_dir_all(&home).unwrap();
    let _holders = Holders(vec![data_dir(&home)]);
    let (code, out, err) = atticdb(&home, &home, &["append", "--content", "hi"], &[], b"", 0);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("\"committed\":true"), "{out}");
    assert!(err.contains("atticdb: started server pid "), "{err}");
    assert!(!err.contains("no trusted server"), "{err}");
}

/// `verify` and `dump` open the tape with the default options. A store made with another
/// segment size still opens, since the stored size wins.
#[test]
fn verify_and_dump_open_any_stored_segment_size() {
    use atticdb_core::{Engine, EngineOptions, NewTurn, Role, Scope};
    let dir = Dir::new();
    let data = dir.0.join("data");
    let tape = atticdb_tape::TapeOptions { segment_size: 1 << 20, ..Default::default() };
    let engine = Engine::open(&data, EngineOptions { tape, ..EngineOptions::default() }).unwrap();
    let scope = Scope { tenant: "a".into(), agent: "a".into(), session: "s".into() };
    let turn = NewTurn { role: Role::User, content: b"hi".to_vec(), meta: b"{}".to_vec() };
    engine.append(&scope, vec![turn], None).unwrap();
    drop(engine);
    for (verb, line) in [("verify", "health=ok"), ("dump", "lsn=1 ")] {
        let (code, stdout, stderr) = reopen(|| run(&dir, verb, &data, &[]), locked_by_us);
        assert_eq!(code, Some(0), "{verb}: {stdout}{stderr}");
        assert!(stdout.lines().any(|got| got.starts_with(line)), "{verb}: {stdout}");
    }
}

/// What a forget leaves in the store's files, and what `atticdb purge` erases (0011). Every
/// file in the data dir is scanned as raw bytes for each token: a short plain turn, a long
/// turn stored plain, a compressed turn by a piece of its deflate stream, a keyed fact, and
/// the BLAKE3 retry digest of a keyed turn in a checkpoint. A copy of that checkpoint under
/// an orphan name counts too.
#[test]
fn a_forget_leaves_the_bytes_and_purge_erases_them_from_every_file() {
    use atticdb_core::{forget::Selector, CompressionMode, Engine, EngineOptions, NewFact};
    use atticdb_core::{NewTurn, Role, Scope};
    let dir = Dir::new();
    let data = dir.0.join("data");
    let seed = format!("{:?}{}", std::time::SystemTime::now(), std::process::id());
    let token = |n: u8| blake3::hash(format!("{seed}{n}").as_bytes()).to_hex()[..32].to_owned();
    let (short, plain, compressed, keyed, fact) =
        (token(1), token(2), token(3), token(4), token(5));
    let options = |mode| {
        let mut options = EngineOptions::default();
        options.tape.segment_size = 1 << 20;
        options.compression.mode = mode;
        options
    };
    let scope = Scope { tenant: "a".into(), agent: "a".into(), session: "s".into() };
    let said = |text: String| NewTurn { role: Role::User, content: text.into(), meta: vec![] };
    let engine = Engine::open(&data, options(CompressionMode::Off)).unwrap();
    engine.append(&scope, vec![said(format!("short {short}"))], None).unwrap();
    // Over the 256-byte compression floor, but this store doesn't compress yet.
    engine.append(&scope, vec![said(format!("{plain}{}", "y".repeat(1000)))], None).unwrap();
    let digested = engine.append(&scope, vec![said(format!("keyed {keyed}"))], Some("k1"));
    let digested = digested.unwrap();
    let new = NewFact {
        key: "f/secret".into(),
        content: fact.clone().into(),
        meta: vec![],
        agent: "a".into(),
    };
    engine.fact_put("a", new, Some("kf"), None).unwrap();
    engine.checkpoint().unwrap();
    drop(engine);
    let engine = open_engine(&data, &options(CompressionMode::On));
    let deflated =
        engine.append(&scope, vec![said(format!("{compressed}{}", "z".repeat(1000)))], None);
    let deflated = deflated.unwrap();
    drop(engine);
    // Read back as stored: the deflate stream's tail, and the keyed turn's retry digest.
    let open = || {
        let (io, clock) =
            (Arc::new(atticdb_tape::StdIo::new()), Arc::new(atticdb_tape::SystemClock));
        atticdb_tape::Tape::open(io, clock, &data, atticdb_tape::TapeOptions::default())
    };
    let ours = |opened: &atticdb_tape::Result<_>| opened.as_ref().is_err_and(tape_locked_by_us);
    let (tape, _) = reopen(open, ours).unwrap();
    let stored = tape.read(deflated.first_lsn).unwrap().unwrap().payload;
    assert!(!stored.windows(32).any(|w| w == compressed.as_bytes()), "the turn is deflated");
    let stream = stored[stored.len() - 24..].to_vec();
    // The engine hashes the turn as encoded before the writer gives it a seq.
    let payload = tape.read(digested.first_lsn).unwrap().unwrap().payload;
    let turn = said(format!("keyed {keyed}"));
    let unsequenced = atticdb_core::turn::encode("a", "s", 0, &turn, Some("k1")).unwrap();
    assert_eq!(unsequenced.len(), payload.len());
    let payload = unsequenced;
    let mut digest = blake3::Hasher::new();
    digest.update(&(payload.len() as u32).to_le_bytes());
    digest.update(&payload);
    let digest = digest.finalize().as_bytes().to_vec();
    drop(tape);
    let needles: Vec<(&str, Vec<u8>)> = vec![
        ("short turn", short.into()),
        ("plain long turn", plain.into()),
        ("deflate stream", stream),
        ("keyed turn", keyed.into()),
        ("fact", fact.into()),
        ("retry digest", digest),
    ];
    let found = |when: &str| -> Vec<&str> {
        let files: Vec<Vec<u8>> = std::fs::read_dir(&data)
            .unwrap()
            .map(|entry| std::fs::read(entry.unwrap().path()).unwrap())
            .collect();
        let has =
            |needle: &[u8]| files.iter().any(|f| f.windows(needle.len()).any(|w| w == needle));
        let found: Vec<&str> =
            needles.iter().filter(|(_, needle)| has(needle)).map(|(name, _)| *name).collect();
        eprintln!("{when}: {found:?}");
        found
    };
    let every: Vec<&str> = needles.iter().map(|(name, _)| *name).collect();
    assert_eq!(found("written"), every);

    let engine = open_engine(&data, &options(CompressionMode::On));
    let session = Selector::Session { agent: "a".into(), session: "s".into() };
    engine.forget("a", session, None, None).unwrap();
    engine.forget("a", Selector::FactKey("f/secret".into()), None, None).unwrap();
    drop(engine);
    assert_eq!(found("forgotten"), every, "a forget hides, and erases nothing");
    let chain = std::fs::read_dir(&data).unwrap().map(|e| e.unwrap().path());
    let checkpoint = chain
        .filter(|path| path.file_name().unwrap().to_str().unwrap().starts_with("ckpt-"))
        .find(|path| {
            let bytes = std::fs::read(path).unwrap();
            bytes.windows(32).any(|w| w == needles[5].1)
        })
        .unwrap();
    // The checkpoint holding the retry digest, under a name no chain lists.
    std::fs::copy(checkpoint, data.join("ckpt-999999.zdb")).unwrap();

    let (code, stdout, stderr) = purge(&dir, &data, &[]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.starts_with("purge: 5 forgotten records in 1 of "), "{stdout}");
    assert!(stdout.contains("purged 5 records in 1 segment. Checkpoint rebuilt."), "{stdout}");
    assert_eq!(found("purged"), Vec::<&str>::new(), "nothing forgotten is left in any file");
    assert!(!data.join("ckpt-999999.zdb").exists(), "the orphan is gone");
    let engine = Engine::open(&data, options(CompressionMode::On)).unwrap();
    let window = engine.window(&scope, atticdb_core::WindowQuery::Last(10)).unwrap();
    assert!(window.iter().all(|turn| turn.redacted && turn.purged), "{window:?}");
}

/// A reopen right after `drop(engine)` can find `LOCK` still held, naming this process. A
/// child that another test thread is spawning holds a copy of every open file until it execs,
/// on Linux as on macOS. `reopen` waits that out. 2 threads spawn `true` all along here.
#[cfg(unix)]
#[test]
fn a_reopen_waits_out_a_child_holding_the_dropped_lock() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let dir = Dir::new();
    let data = dir.0.join("data");
    let mut options = atticdb_core::EngineOptions::default();
    options.tape.segment_size = 1 << 20;
    let stop = Stop(Arc::new(AtomicBool::new(false)));
    for _ in 0..2 {
        let stop = stop.0.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                Command::new("true").status().unwrap();
            }
        });
    }
    for _ in 0..300 {
        drop(open_engine(&data, &options));
    }
}

/// Runs `atticdb purge --data-dir <data>` with `extra` flags. Returns the exit code, stdout
/// and stderr. See [`reopen`].
fn purge(dir: &Dir, data: &std::path::Path, extra: &[&str]) -> (Option<i32>, String, String) {
    reopen(|| run(dir, "purge", data, extra), locked_by_us)
}

/// Runs `atticdb <verb> --data-dir <data>` with `extra` flags. Returns the exit code, stdout
/// and stderr.
fn run(
    dir: &Dir,
    verb: &str,
    data: &std::path::Path,
    extra: &[&str],
) -> (Option<i32>, String, String) {
    let mut command = bare();
    command.args([verb, "--data-dir", data.to_str().unwrap()]).args(extra);
    let out = command.current_dir(&dir.0).env("HOME", dir.0.join("h")).stdin(Stdio::null());
    let out = out.output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// Whether a command exited 75 on a `LOCK` held by this process. See [`reopen`].
fn locked_by_us((code, _, stderr): &(Option<i32>, String, String)) -> bool {
    *code == Some(75) && names_us(stderr)
}

/// Runs `attempt` again while `ours` says a lock held by this process stopped it, for up to
/// 10 s. A lock this process dropped stays held while a child that another test thread is
/// spawning has a copy of the file. The copy closes when the child execs. Waiting until
/// `LOCK` looks free would not do: the check's own file can be copied the same way.
fn reopen<R>(mut attempt: impl FnMut() -> R, ours: impl Fn(&R) -> bool) -> R {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let result = attempt();
        if !ours(&result) || std::time::Instant::now() > deadline {
            return result;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Whether `text` names this process as the holder of a `LOCK`.
fn names_us(text: &str) -> bool {
    let me = format!("pid={}", std::process::id());
    let digit = |rest: &str| rest.starts_with(|c: char| c.is_ascii_digit());
    text.match_indices(&me).any(|(at, _)| !digit(&text[at + me.len()..]))
}

/// Opens an engine on `data`. See [`reopen`].
fn open_engine(
    data: &std::path::Path,
    options: &atticdb_core::EngineOptions,
) -> atticdb_core::Engine {
    use atticdb_core::{Engine, EngineError, ErrorKind};
    let ours = |opened: &Result<Engine, EngineError>| match opened {
        Err(EngineError { kind: ErrorKind::Storage(error), .. }) => tape_locked_by_us(error),
        _ => false,
    };
    reopen(|| Engine::open(data, options.clone()), ours).unwrap()
}

/// Whether a tape open failed on a `LOCK` held by this process. See [`reopen`].
fn tape_locked_by_us(error: &atticdb_tape::Error) -> bool {
    matches!(error, atticdb_tape::Error::DataDirLocked { holder } if names_us(holder))
}

/// Every file of `data`: its bytes and its modification time.
type Files = std::collections::BTreeMap<String, (Vec<u8>, std::time::SystemTime)>;

fn files_of(data: &std::path::Path) -> Files {
    let entries = std::fs::read_dir(data).unwrap().map(Result::unwrap);
    let read = |e: std::fs::DirEntry| {
        let modified = e.metadata().unwrap().modified().unwrap();
        (e.file_name().into_string().unwrap(), (std::fs::read(e.path()).unwrap(), modified))
    };
    entries.map(read).collect()
}

/// A dry run plans on a copy, as verify and dump read one, so it changes no file of the
/// store, not even a time: on a clean store, with a stray checkpoint, and after a cut below
/// the last purge. A real run warns of nothing on stderr.
#[test]
fn a_purge_dry_run_changes_no_file_and_a_clean_run_warns_of_nothing() {
    use atticdb_core::{forget::Selector, Engine, EngineOptions, NewTurn, Role, Scope};
    let dir = Dir::new();
    let data = dir.0.join("data");
    let mut options = EngineOptions::default();
    options.tape.segment_size = 1 << 20;
    let scope = Scope { tenant: "a".into(), agent: "a".into(), session: "s".into() };
    let said = |text: &str| NewTurn { role: Role::User, content: text.into(), meta: vec![] };
    let engine = Engine::open(&data, options).unwrap();
    for text in ["one", "two", "three"] {
        engine.append(&scope, vec![said(text)], None).unwrap();
    }
    let gone = engine.append(&scope, vec![said("gone")], None).unwrap();
    engine.forget("a", Selector::Lsns(vec![gone.first_lsn]), None, None).unwrap();
    engine.checkpoint().unwrap();
    drop(engine);
    let dry_run = |case: &str| {
        let before = files_of(&data);
        let (code, stdout, stderr) = purge(&dir, &data, &["--dry-run"]);
        assert_eq!(code, Some(0), "{case}: {stdout}{stderr}");
        assert!(stdout.ends_with("Dry run: nothing changed.\n"), "{case}: {stdout}");
        assert!(files_of(&data) == before, "{case}: a dry run changed the store");
        let copies = std::fs::read_dir(&dir.0).unwrap().map(|e| e.unwrap().file_name());
        let copies = copies.filter(|name| name.to_string_lossy().contains(".verify-"));
        assert_eq!(copies.count(), 0, "{case}: the copy is gone");
        stdout
    };
    let plan = dry_run("clean");
    assert!(plan.starts_with("purge: 1 forgotten record in 1 of "), "{plan}");
    let checkpoint = std::fs::read_dir(&data)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("ckpt-"));
    std::fs::copy(checkpoint.unwrap(), data.join("ckpt-999999.zdb")).unwrap();
    dry_run("a stray checkpoint");

    let (code, stdout, stderr) = purge(&dir, &data, &[]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("purged 1 record in 1 segment."), "{stdout}");
    assert_eq!(stderr, "", "a clean run warns of nothing");
    // The cut drops the forget, which the last purge covered. Open would void `done_through`.
    atticdb_tape::Tape::recover_truncate_at(&data, gone.first_lsn).unwrap();
    dry_run("a cut below done_through");
}

/// Purge can't stop the home's server on Windows. So it asks nothing, says to stop the server
/// first, and exits 75 with the store unchanged.
#[cfg(windows)]
#[test]
fn on_windows_a_home_purge_says_to_stop_the_server_first() {
    let dir = Dir::new();
    let (home, data) = (dir.0.join("home"), dir.0.join("home").join("data"));
    std::fs::create_dir_all(&data).unwrap();
    let mut options = atticdb_core::EngineOptions::default();
    options.tape.segment_size = 1 << 20;
    // An open engine holds `LOCK`, as the home's server does.
    let engine = atticdb_core::Engine::open(&data, options).unwrap();
    let mut command = bare();
    command.arg("purge").current_dir(&dir.0).env("HOME", dir.0.join("h"));
    let out = command.env("ATTICDB_HOME", &home).stdin(Stdio::null()).output().unwrap();
    let (stdout, stderr) =
        (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(75), "{stdout}{stderr}");
    assert!(!stdout.contains("[y/N]"), "no question: {stdout}");
    assert!(stderr.contains("end atticdb.exe in Task Manager"), "{stderr}");
    drop(engine);
}

/// The segment size a home's store gets. New homes get 16 MiB. A store keeps the size it was
/// made with, whatever the config says later.
#[cfg(unix)]
mod segments {
    use super::bare;
    use crate::portable::Dir;
    use crate::support::{atticdb, data_dir, kill_holder, Holders};
    use serde_json::Value;
    use std::fmt::Write;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    /// A fresh `HOME` in `dir`, and its home's data directory.
    fn new_home(dir: &Dir) -> (PathBuf, PathBuf) {
        let home = dir.0.join("h");
        std::fs::create_dir_all(&home).unwrap();
        let data = data_dir(&home);
        (home, data)
    }

    /// Runs a verb on the home, which must succeed. Returns stdout.
    fn run(home: &Path, args: &[&str]) -> String {
        let (code, out, err) = atticdb(home, home, args, &[], b"", 0);
        assert_eq!(code, Some(0), "{args:?}: {err}");
        out
    }

    /// The home's config, parsed.
    fn config(data: &Path) -> Value {
        let path = data.parent().unwrap().join("atticdb.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// Checks there are segments and a spare, each `size` bytes. A spare fill is skipped when
    /// free space moves during it, as when parallel tests delete their stores. Only a later
    /// superblock or a server start retries it, so this restarts the server until it is there.
    fn assert_store_files(home: &Path, data: &Path, size: u64, case: &str) {
        for _ in 0..20 {
            if data.join("spare.zdb").exists() {
                break;
            }
            assert!(kill_holder(data), "{case}: the server stops");
            run(home, &["recent", "--n", "1"]);
        }
        assert!(data.join("spare.zdb").exists(), "{case}: no spare after 20 starts");
        let mut files = Vec::new();
        for entry in std::fs::read_dir(data).unwrap().map(Result::unwrap) {
            let name = entry.file_name().into_string().unwrap();
            if name == "spare.zdb" || (name.starts_with("seg-") && name.ends_with(".zdb")) {
                files.push((name, entry.metadata().unwrap().len()));
            }
        }
        assert!(files.iter().any(|(name, _)| name.starts_with("seg-")), "{case}: {files:?}");
        for (name, len) in &files {
            assert_eq!(*len, size, "{case}: {name}");
        }
    }

    /// The first run makes a home whose config says 16, so its store gets 16 MiB files.
    #[test]
    fn new_home_uses_16_mib_segments() {
        let dir = Dir::new();
        let (home, data) = new_home(&dir);
        let _holders = Holders(vec![data.clone()]);
        run(&home, &["append", "--content", "hi"]);
        assert_eq!(config(&data)["segment_mib"], 16, "the home's config sets 16");
        assert_store_files(&home, &data, 16 << 20, "new home");
    }

    /// A home from before `segment_mib` has 64 MiB files. Setting 16 later changes nothing on
    /// disk. The server keeps the stored size, serves the data and takes appends.
    #[test]
    fn existing_store_keeps_its_segment_size() {
        let dir = Dir::new();
        let (home, data) = new_home(&dir);
        let home_dir = data.parent().unwrap();
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(home_dir).unwrap();
        // `atticdb init` writes what every home got before: tenant `me` and no segment_mib.
        let path = home_dir.join("atticdb.json");
        let init = ["init", "--config", path.to_str().unwrap(), "--tenant", "me"];
        let out = bare().args(init).env("HOME", &home).stdin(Stdio::null()).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(config(&data).get("segment_mib"), None, "an old home's config");
        let _holders = Holders(vec![data.clone()]);
        run(&home, &["append", "--content", "one"]);
        assert_store_files(&home, &data, 64 << 20, "old home");

        assert!(kill_holder(&data), "the server stops");
        let mut edited = config(&data);
        edited["segment_mib"] = 16.into();
        std::fs::write(&path, edited.to_string()).unwrap();
        run(&home, &["append", "--content", "two"]);
        let recent: Value = serde_json::from_str(&run(&home, &["recent", "--n", "10"])).unwrap();
        let turns = recent["turns"].as_array().unwrap();
        let mut found: Vec<_> = turns.iter().filter_map(|turn| turn["content"].as_str()).collect();
        found.sort_unstable();
        assert_eq!(found, ["one", "two"], "{recent}");
        assert_store_files(&home, &data, 64 << 20, "old home with segment_mib 16");
    }

    /// The largest body the server reads, 8 MiB, commits in a 16 MiB home. Each content
    /// character is a 6-byte `\uXXXX` escape that the store keeps as 3 UTF-8 bytes. So the
    /// turns hold about 4 MiB of text that compresses poorly, near the tape's 4 MiB batch cap.
    #[test]
    fn home_accepts_a_body_cap_batch() {
        let dir = Dir::new();
        let (home, data) = new_home(&dir);
        let _holders = Holders(vec![data.clone()]);
        run(&home, &["append", "--content", "hi"]);
        assert_store_files(&home, &data, 16 << 20, "a 16 MiB home");
        let target = (8 << 20) - (16 << 10);
        let skeleton = |a: &str, b: &str| {
            let turn = |content: &str| format!(r#"{{"role":"user","content":"{content}"}}"#);
            let (a, b) = (turn(a), turn(b));
            format!(r#"{{"agent":"a","session":"s","idem_key":"big","turns":[{a},{b}]}}"#)
        };
        let chars = (target - skeleton("", "").len()) / 6;
        // xorshift64 over U+0800 to U+D7FF: 3 UTF-8 bytes each, no surrogates.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut text = || {
            let mut out = String::with_capacity(chars / 2 * 6);
            for _ in 0..chars / 2 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                write!(out, "\\u{:04x}", 0x800 + state % (0xd800 - 0x800)).unwrap();
            }
            out
        };
        let (first, second) = (text(), text());
        let body = skeleton(&first, &second);
        assert!(body.len() > (8 << 20) - (32 << 10) && body.len() <= 8 << 20, "{}", body.len());

        let token = config(&data)["tenants"][0]["token"].as_str().unwrap().to_owned();
        let auth = format!("Bearer {token}");
        let headers = [("Host", "127.0.0.1"), ("Authorization", auth.as_str())];
        let mut stream =
            std::os::unix::net::UnixStream::connect(data.join("atticdb.sock")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let response = atticdb::http::exchange(
            &mut stream,
            "POST",
            "/v1/append",
            &headers,
            body.as_bytes(),
            deadline,
            1 << 20,
        )
        .unwrap();
        let reply: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!((response.status, &reply["outcome"]), (200, &"committed".into()), "{reply}");
        assert_eq!(reply["seqs"], serde_json::json!([1, 2]), "{reply}");
        assert_store_files(&home, &data, 16 << 20, "after the big batch");
    }

    /// `atticdb init`, for servers, writes exactly what it wrote before. With no segment_mib,
    /// a server's new store keeps 64 MiB.
    #[test]
    fn init_output_is_unchanged() {
        let dir = Dir::new();
        let path = dir.0.join("c.json");
        let init = ["init", "--config", path.to_str().unwrap(), "--tenant", "a"];
        let out = bare().args(init).env("HOME", dir.0.join("h")).stdin(Stdio::null()).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let token = String::from_utf8(out.stdout).unwrap();
        let token = token.strip_suffix('\n').unwrap();
        let want = format!(
            "{{\n  \"tenants\": [\n    {{\n      \"name\": \"a\",\n      \"token\": \"{token}\"\n    \
             }}\n  ]\n}}\n"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), want);
    }
}
