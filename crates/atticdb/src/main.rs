//! The `atticdb` command. It parses arguments and calls the library.

#![forbid(unsafe_code)]

use atticdb::cli;
use atticdb::config::{Config, Listen};
use atticdb::connect::{Harness, Mode, Notes, Options};
use atticdb::launch::Url;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Commands that use the home. A relative `ATTICDB_HOME` fails them with exit 2, so none falls
/// back to the default home. The hooks exit 0 for it, as for any error.
const HOME_COMMANDS: [&str; 18] = [
    "mcp", "connect", "setup", "doctor", "studio", "append", "recent", "search", "fact", "tree",
    "file", "forget", "export", "upgrade", "pause", "resume", "model", "purge",
];

/// Flags of every command that talks to a server as a tenant. The first 5 pick the store.
const CONNECT: [&str; 8] = [
    "--url",
    "--data-dir",
    "--config",
    "--tenant",
    "--token-file",
    "--agent",
    "--session",
    "--retry-deadline",
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|command| HOME_COMMANDS.contains(&command.as_str())) {
        if let Err(error) = atticdb::home::env_dir() {
            return ExitCode::from(usage(&error));
        }
    }
    let is_help = |arg: Option<&String>| arg.is_some_and(|arg| arg == "--help" || arg == "-h");
    let code = match args.split_first() {
        None => help(),
        Some((command, rest)) => match command.as_str() {
            "help" if rest == ["--all"] => {
                println!("{}", cli::USAGE);
                Some(0)
            }
            "--help" | "-h" | "help" => help(),
            // `mcp` and `hook` are run by apps, so they keep their own parsing.
            // Help only comes first, or right after a verb. Elsewhere `-h` is a value to write.
            name if !matches!(name, "mcp" | "hook" | "setup" | "doctor")
                && (is_help(rest.first())
                    || matches!(name, "fact" | "file" | "forget" | "pause" | "resume")
                        && is_help(rest.get(1))) =>
            {
                cli::command_usage(name).map(|text| {
                    print!("{text}");
                    0
                })
            }
            "--version" | "-V" if rest.is_empty() => {
                println!("atticdb {}", atticdb::VERSION);
                Some(0)
            }
            "init" => flags(rest, &["--config", "--tenant"], &[]).and_then(init),
            "serve" => flags(
                rest,
                &[
                    "--config",
                    "--data-dir",
                    "--listen",
                    "--unix-socket",
                    "--unix-socket-group",
                    "--semantic-model",
                ],
                &["--exit-on-poison", "--log-requests"],
            )
            .and_then(serve),
            "recover" => flags(rest, &["--truncate-at", "--data-dir"], &[]).and_then(recover),
            "purge" => flags(rest, &["--data-dir"], &["--dry-run", "--yes"]).map(|flags| {
                let dir = flags.get("--data-dir").map(Path::new);
                atticdb::purge::run(
                    dir,
                    flags.contains_key("--dry-run"),
                    flags.contains_key("--yes"),
                )
            }),
            "model" => match rest.split_first() {
                Some((verb, rest)) if verb == "fetch" => flags(rest, &["--dir"], &[]).map(model),
                _ => None,
            },
            "stats" => flags(rest, &["--url", "--data-dir"], &[]).and_then(stats),
            "load" => {
                let valued = [
                    "--url",
                    "--token-file",
                    "--writers",
                    "--turns",
                    "--batch",
                    "--size",
                    "--think",
                ];
                flags(rest, &valued, &[]).and_then(load)
            }
            "verify" => flags(rest, &["--data-dir", "--scratch"], &[]).and_then(verify),
            "dump" => {
                flags(rest, &["--data-dir", "--scratch", "--from", "--limit"], &[]).and_then(dump)
            }
            "mcp" => flags(rest, &CONNECT, &[]).map(atticdb::mcp::start),
            "connect" => rest.split_first().and_then(|(name, rest)| {
                connect(
                    Harness::parse(name)?,
                    flags(rest, &["--notes"], &["--force", "--no-hook", "--dry-run", "--handoff"])?,
                )
            }),
            "setup" if rest.iter().any(|arg| is_help(Some(arg))) => {
                println!("{}", atticdb::setup::USAGE);
                Some(0)
            }
            "setup" => flags(
                rest,
                &["--harness", "--notes"],
                &["--yes", "--no-hook", "--no-import", "--dry-run"],
            )
            .and_then(setup),
            "doctor" if rest.iter().any(|arg| is_help(Some(arg))) => {
                println!("{}", atticdb::doctor::USAGE);
                Some(0)
            }
            "doctor" => flags(rest, &["--harness"], &[]).and_then(doctor),
            "upgrade" => flags(rest, &["--version", "--auto"], &["--yes"]).and_then(|flags| {
                if let Some(value) = flags.get("--auto") {
                    // --auto only sets the switch, so it takes no other flag.
                    return (flags.len() == 1).then(|| atticdb::upgrade::auto(value));
                }
                let version = flags.get("--version").map(String::as_str);
                Some(atticdb::upgrade::upgrade(flags.contains_key("--yes"), version))
            }),
            "disconnect" => match rest {
                [name] => Harness::parse(name).map(atticdb::connect::disconnect),
                _ => None,
            },
            "hook" => hook(rest),
            "studio" => flags(rest, &CONNECT[..5], &["--no-open", "--allow-forget"])
                .map(atticdb::studio::start),
            "append" => tool(rest, "memory_append", &["--content", "--role"], &[]),
            "recent" => tool(rest, "memory_recent", &["--n", "--max-bytes"], &[]),
            "search" => {
                let valued = ["--query", "--order", "--limit", "--before", "--max-bytes"];
                tool(rest, "memory_search", &valued, &[])
            }
            "fact" => match rest.split_first().map(|(verb, rest)| (verb.as_str(), rest)) {
                Some(("set", rest)) => {
                    tool(rest, "fact_set", &["--key", "--content"], &["--delete"])
                }
                Some(("get", rest)) => tool(rest, "fact_get", &["--key"], &[]),
                Some(("history", rest)) => {
                    tool(rest, "fact_history", &["--key", "--before", "--max-bytes"], &[])
                }
                Some(("list", rest)) => {
                    let valued = ["--prefix", "--after", "--limit", "--max-bytes"];
                    tool(rest, "fact_list", &valued, &[])
                }
                _ => None,
            },
            "tree" => {
                let (prefix, rest) = match rest.split_first() {
                    Some((prefix, rest)) if !prefix.starts_with("--") => (Some(prefix), rest),
                    _ => (None, rest),
                };
                let valued = [&CONNECT[..], &["--depth"]].concat();
                flags(rest, &valued, &["--content", "--json"])
                    .map(|flags| atticdb::tree::command(prefix.cloned(), flags))
            }
            "file" => match rest.split_first().map(|(verb, rest)| (verb.as_str(), rest)) {
                Some(("save", rest)) => tool(rest, "file_ref", &["--path", "--about"], &[]),
                Some(("get", rest)) => tool(rest, "file_get", &["--path"], &["--versions"]),
                _ => None,
            },
            "forget" => forget(rest),
            "pause" | "resume" => pause(command == "pause", rest),
            "export" => rest.split_first().and_then(|(dir, rest)| {
                let valued = [&CONNECT[..5], &["--max-bytes"]].concat();
                let flags = flags(rest, &valued, &[])?;
                (!dir.starts_with("--")).then(|| atticdb::export::command(dir, flags))
            }),
            _ => None,
        },
    };
    ExitCode::from(code.unwrap_or_else(|| {
        eprint!("{}", cli::error(cli::style_for(&std::io::stderr()), &args));
        2
    }))
}

/// Prints the help screen on stdout.
fn help() -> Option<u8> {
    print!("{}", cli::help(cli::style_for(&std::io::stdout()), atticdb::VERSION));
    Some(0)
}

/// `atticdb hook <session-start|post-compact> [--harness <name>] [--home <dir>]`. A hook must
/// not fail, so a flag with no value passes an empty one, which the hook reports.
fn hook(args: &[String]) -> Option<u8> {
    let (event, rest) = args.split_first()?;
    let (mut harness, mut home, mut handoff) = (None, None, false);
    let mut rest = rest.iter();
    while let Some(flag) = rest.next() {
        let value = match flag.as_str() {
            "--harness" => &mut harness,
            "--home" => &mut home,
            "--handoff" if !handoff && event == "session-start" => {
                handoff = true;
                continue;
            }
            _ => return None,
        };
        if value.is_some() {
            return None;
        }
        *value = Some(rest.next().cloned().unwrap_or_default());
    }
    let (harness, home) = (harness.as_deref(), home.as_deref());
    match event.as_str() {
        "session-start" => Some(atticdb::hook::session_start(harness, home, handoff)),
        "post-compact" => Some(atticdb::hook::post_compact(harness, home)),
        _ => None,
    }
}

/// Parses `--name value` pairs and bare switches, each at most once. `None` is a usage error.
fn flags(args: &[String], valued: &[&str], switches: &[&str]) -> Option<HashMap<String, String>> {
    let mut parsed = HashMap::new();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = match flag.as_str() {
            name if switches.contains(&name) => String::new(),
            name if valued.contains(&name) => args.next()?.clone(),
            _ => return None,
        };
        if parsed.insert(flag.clone(), value).is_some() {
            return None;
        }
    }
    Some(parsed)
}

fn tool(args: &[String], name: &str, valued: &[&str], switches: &[&str]) -> Option<u8> {
    flags(args, &[&CONNECT[..], valued].concat(), switches)
        .map(|flags| atticdb::client::command(name, flags))
}

/// `atticdb forget <session|key|file|lsns>`. Only `session` takes `--agent` and `--session`,
/// and they name what it forgets.
fn forget(args: &[String]) -> Option<u8> {
    let (verb, rest) = args.split_first()?;
    let own: &[&str] = match verb.as_str() {
        "session" => &["--agent", "--session"],
        "key" => &["--key"],
        "file" => &["--path"],
        "lsns" => &["--lsns"],
        _ => return None,
    };
    let valued = [&CONNECT[..5], &["--retry-deadline", "--up-to-lsn"], own].concat();
    flags(rest, &valued, &[]).map(|flags| atticdb::client::forget_command(verb, flags))
}

/// `atticdb pause [<app>]` and `atticdb resume [<app>]`, with the store flags. No app is every
/// app.
fn pause(paused: bool, args: &[String]) -> Option<u8> {
    let (app, rest) = match args.split_first() {
        Some((app, rest)) if !app.starts_with("--") => (Some(app.as_str()), rest),
        _ => (None, args),
    };
    let valued = [&CONNECT[..5], &["--retry-deadline"]].concat();
    flags(rest, &valued, &[]).map(|flags| atticdb::client::pause_command(paused, app, flags))
}

/// `atticdb connect`. `--no-hook` and `--notes` are for Claude Code, Codex and Gemini CLI
/// only. Codex takes `--force`, but never edits an `atticdb` server it didn't write.
/// `--dry-run` prints what would change and writes nothing.
fn connect(harness: Harness, mut flags: HashMap<String, String>) -> Option<u8> {
    let force = flags.remove("--force").is_some();
    let mode = if flags.remove("--dry-run").is_some() { Mode::Plan } else { Mode::Apply };
    if ![Harness::ClaudeCode, Harness::Codex, Harness::Gemini].contains(&harness)
        && !flags.is_empty()
    {
        return None;
    }
    let notes = notes(flags.remove("--notes"))?.unwrap_or(Notes::Auto);
    let hook = flags.remove("--no-hook").is_none();
    let handoff = flags.remove("--handoff").is_some();
    if handoff && (!hook || !harness.supports_handoff()) {
        return None;
    }
    Some(atticdb::connect::connect(harness, Options { force, hook, notes, handoff }, mode).print())
}

/// The value of `--notes`: `Some(None)` when it is not given, `None` when it is not valid.
fn notes(value: Option<String>) -> Option<Option<Notes>> {
    match value.as_deref() {
        None => Some(None),
        Some("auto") => Some(Some(Notes::Auto)),
        Some("ask") => Some(Some(Notes::Ask)),
        Some(_) => None,
    }
}

/// `atticdb setup`.
fn setup(mut flags: HashMap<String, String>) -> Option<u8> {
    let harnesses = match flags.remove("--harness") {
        Some(list) => Some(atticdb::setup::apps(&list)?),
        None => None,
    };
    Some(atticdb::setup::run(atticdb::setup::Flags {
        yes: flags.contains_key("--yes"),
        harnesses,
        no_hook: flags.contains_key("--no-hook"),
        notes: notes(flags.remove("--notes"))?,
        dry_run: flags.contains_key("--dry-run"),
        no_import: flags.contains_key("--no-import"),
    }))
}

/// `atticdb doctor`.
fn doctor(mut flags: HashMap<String, String>) -> Option<u8> {
    let harnesses = match flags.remove("--harness") {
        Some(list) => Some(atticdb::setup::apps(&list)?),
        None => None,
    };
    Some(atticdb::doctor::run(harnesses))
}

fn report<T>(result: Result<T, impl std::fmt::Display>) -> Result<T, u8> {
    result.map_err(|error| {
        eprintln!("atticdb: {error}");
        1
    })
}

fn init(mut flags: HashMap<String, String>) -> Option<u8> {
    let (config, tenant) = (flags.remove("--config")?, flags.remove("--tenant")?);
    Some(match report(atticdb::config::init(Path::new(&config), &tenant, None)) {
        Ok(token) => {
            println!("{}", token.expose());
            0
        }
        Err(code) => code,
    })
}

fn serve(mut flags: HashMap<String, String>) -> Option<u8> {
    let path = flags.remove("--config")?;
    let listen = flags.remove("--listen").map(|text| Listen::parse(&text)).transpose();
    let Ok(listen) = report(listen) else { return Some(2) };
    let mut config = match report(Config::load(Path::new(&path))) {
        Ok(config) => config,
        Err(code) => return Some(code),
    };
    config.listen = listen.or(config.listen);
    config.data_dir = flags.remove("--data-dir").map(PathBuf::from).or(config.data_dir);
    config.unix_socket = flags.remove("--unix-socket").map(PathBuf::from).or(config.unix_socket);
    config.unix_socket_group = flags.remove("--unix-socket-group").or(config.unix_socket_group);
    config.semantic_model =
        flags.remove("--semantic-model").map(PathBuf::from).or(config.semantic_model);
    let (poison, requests) =
        (flags.contains_key("--exit-on-poison"), flags.contains_key("--log-requests"));
    Some(atticdb::serve::start(config, poison, requests))
}

/// `atticdb model fetch [--dir <dir>]`. Only a build with the `semantic` feature has a model.
#[cfg(feature = "semantic")]
fn model(flags: HashMap<String, String>) -> u8 {
    atticdb::semantic::fetch(flags.get("--dir").map(Path::new))
}

#[cfg(not(feature = "semantic"))]
fn model(_: HashMap<String, String>) -> u8 {
    eprintln!("atticdb: this build has no semantic search. Build it with --features semantic");
    2
}

fn recover(mut flags: HashMap<String, String>) -> Option<u8> {
    let lsn = flags.remove("--truncate-at")?.parse().ok()?;
    Some(atticdb::serve::recover(Path::new(&flags.remove("--data-dir")?), lsn))
}

fn stats(mut flags: HashMap<String, String>) -> Option<u8> {
    let (url, dir) = (flags.remove("--url"), flags.remove("--data-dir"));
    if url.is_some() == dir.is_some() {
        return None;
    }
    // Windows has no Unix socket, so it says so before reading the URL.
    if cfg!(windows) {
        return Some(atticdb::ops::stats(None, None));
    }
    let socket = match url.as_deref().map(Url::parse).transpose() {
        Ok(Some(Url::Unix(path))) => Some(path),
        Ok(None) => None,
        Ok(Some(Url::Tcp(_))) => return Some(usage("stats is served on the Unix socket only")),
        Err(error) => return Some(usage(&error)),
    };
    Some(atticdb::ops::stats(socket.as_deref(), dir.as_deref().map(Path::new)))
}

fn verify(mut flags: HashMap<String, String>) -> Option<u8> {
    let scratch = flags.remove("--scratch").map(PathBuf::from);
    Some(atticdb::ops::verify(Path::new(&flags.remove("--data-dir")?), scratch.as_deref()))
}

fn dump(mut flags: HashMap<String, String>) -> Option<u8> {
    let from = flags.remove("--from").map_or(Ok(1), |text| text.parse()).ok()?;
    let limit = flags.remove("--limit").map_or(Ok(usize::MAX), |text| text.parse()).ok()?;
    let scratch = flags.remove("--scratch").map(PathBuf::from);
    let dir = flags.remove("--data-dir")?;
    Some(atticdb::ops::dump(Path::new(&dir), scratch.as_deref(), from, limit))
}

fn usage(message: &str) -> u8 {
    eprintln!("atticdb: {message}");
    2
}

fn load(mut flags: HashMap<String, String>) -> Option<u8> {
    let mut number = |name: &str, default: usize| match flags.remove(name) {
        Some(text) => text.parse().ok().filter(|n| *n > 0),
        None => Some(default),
    };
    let (writers, turns) = (number("--writers", 1)?, number("--turns", 10_000)?);
    let (batch, size) = (number("--batch", 1)?, number("--size", 256)?);
    // Pauses up to 2x think must stay under the server's 10 s head timeout.
    let think = flags.remove("--think").map_or(Some(0), |text| text.parse().ok())?;
    // At most the server's connection cap and the tape's batch cap.
    let split = writers.checked_mul(batch).filter(|n| turns % n == 0);
    if writers > atticdb::serve::MAX_CONNECTIONS || batch > 1024 || split.is_none() || think > 4_000
    {
        let rule = "--turns must divide by --writers * --batch; writers <= 256, batch <= 1024, \
            think <= 4000 ms";
        return Some(usage(rule));
    }
    let url = match Url::parse(&flags.remove("--url")?) {
        Ok(url) => url,
        Err(error) => return Some(usage(&error)),
    };
    let token = match flags.remove("--token-file") {
        Some(path) => atticdb::config::read_token_file(Path::new(&path)),
        None => std::env::var(atticdb::client::TOKEN_ENV)
            .map_err(|_| format!("set {} or --token-file", atticdb::client::TOKEN_ENV))
            .and_then(|text| atticdb::config::Token::new(text).map_err(str::to_owned)),
    };
    match token {
        Ok(token) => Some(atticdb::ops::load(
            url,
            &token,
            writers,
            turns,
            batch,
            size,
            std::time::Duration::from_millis(think),
        )),
        Err(error) => Some(usage(&error)),
    }
}
