//! `atticdb doctor`: checks this install and writes nothing but the update check's cache.
//! Each check prints 1 line, `ok` or the problem and what to do. The store check may start
//! the home's server, as any read does.
//! The parts check is [`connect::connect`] in [`Mode::Plan`], the code that writes.

use crate::connect::{self, Harness, Mode, Notes, Options, Report};
use crate::launch::Found;
use crate::setup::{check_hook, check_server, title, typed, ORDER};
use atticdb_tape::{Io, StdIo};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What `atticdb doctor --help` prints.
pub const USAGE: &str = "usage: atticdb doctor [--harness <list>]

Checks this atticdb install: the binary, the home, the server and store, and each app. The
store check may start the home's server. Once a day it also checks for a new release. It
writes nothing but that answer, cached in the home. ATTICDB_NO_UPDATE_CHECK=1 or CI turns
the check off.

  --harness <list>  check these apps, a comma list of copilot, vscode, claude-code, codex,
                    gemini, antigravity and claude-desktop

Exit 0 when every check is ok or only warns, 1 when a check failed, 2 for a usage error.";

/// What doctor says about a home that is missing, or lacks its config or data dir. It names
/// atticdb as the user must type it, by [`typed`].
fn not_set_up() -> String {
    let atticdb = typed();
    format!(
        "not set up yet. Run {atticdb} setup, or try memory from the shell with {atticdb} fact set"
    )
}

/// The options a Claude Code, Codex or Gemini CLI install may have been connected with, the
/// defaults first. Parts are in place when any of them plans no change.
const CHOSEN: [Options; 4] = [
    Options { force: false, hook: true, handoff: false, notes: Notes::Auto },
    Options { force: false, hook: true, handoff: false, notes: Notes::Ask },
    Options { force: false, hook: false, handoff: false, notes: Notes::Auto },
    Options { force: false, hook: false, handoff: false, notes: Notes::Ask },
];

/// The checks' results so far.
#[derive(Default)]
struct Checks {
    /// Whether a check failed.
    failed: bool,
}

impl Checks {
    /// Prints `  <what>: ok`, or `  <what>: <why>` and counts a failure.
    fn line(&mut self, what: &str, result: Result<(), String>) {
        match result {
            Ok(()) => println!("  {what}: ok"),
            Err(why) => {
                println!("  {what}: {why}");
                self.failed = true;
            }
        }
    }

    /// Prints `  <what>: warning: <why>`. A warning is not a failure.
    fn warn(&self, what: &str, why: &str) {
        println!("  {what}: warning: {why}");
    }
}

/// Runs `atticdb doctor` on `harnesses`, else on every app. Returns the exit code: 1 when a
/// check failed, else 0. The update notice, if any, comes last and doesn't change the code.
pub fn run(harnesses: Option<Vec<Harness>>) -> u8 {
    let code = check(harnesses);
    if let Ok(dir) = crate::home::dir() {
        if crate::update::auto_on(&dir) {
            let log = dir.join(crate::update::UPGRADE_LOG);
            println!("Auto-upgrade: on. Log: {}", log.display());
        }
        crate::update::show(&dir);
    }
    code
}

/// The checks of [`run`]. Returns the exit code.
fn check(harnesses: Option<Vec<Harness>>) -> u8 {
    let mut checks = Checks::default();
    println!("atticdb:");
    let (version, exe) = (crate::VERSION, connect::binary());
    match &exe {
        Ok(exe) => checks.line(&format!("version {version}, {exe}"), Ok(())),
        Err(why) => checks.line(&format!("version {version}"), Err(why.clone())),
    }
    println!("Home:");
    let dir = match crate::home::dir() {
        Ok(dir) => dir,
        Err(why) => {
            checks.line("home", Err(why));
            sandboxes(None);
            return u8::from(checks.failed);
        }
    };
    let set = match crate::home::env_dir() {
        Ok(Some(_)) => "set by ATTICDB_HOME",
        _ => "ATTICDB_HOME is not set",
    };
    let what = format!("{} ({set})", dir.display());
    let missing = |path: &Path| matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == ErrorKind::NotFound);
    if missing(&dir) {
        checks.line(&what, Err(not_set_up()));
        sandboxes(Some(&dir));
        return 1;
    }
    // A home without its config or data dir isn't set up. Reading it would make them, with a
    // new token, so the checks that read stop here. So they do for a symlink in their place,
    // which a read may not follow as doctor does.
    let (mut partial, mut odd) = (false, Vec::new());
    for (name, kind) in [("atticdb.json", "regular file"), ("data", "directory")] {
        let path = dir.join(name);
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => partial = true,
            Ok(meta) if meta.is_file() && name == "atticdb.json" => {}
            Ok(meta) if meta.is_dir() && name == "data" => {}
            _ => {
                odd.push(format!("{} is a symlink or not a {kind}; fix it by hand", path.display()))
            }
        }
    }
    let checked = crate::home::check_existing().and_then(|()| {
        if odd.is_empty() {
            reachable(&dir)
        } else {
            Ok(())
        }
    });
    let home_ok = checked.is_ok() && odd.is_empty();
    match checked {
        Ok(()) if !odd.is_empty() => checks.line(&what, Err(odd.join("; "))),
        Ok(()) if partial => checks.line(&what, Err(not_set_up())),
        checked => checks.line(&what, checked),
    }
    disk(&mut checks, &dir);
    if !home_ok || partial {
        let first = if home_ok { "set it up" } else { "fix the home" };
        println!("Server and store: skipped, {first} first");
        sandboxes(Some(&dir));
        return 1;
    }
    let cwd = std::env::current_dir().map_err(|error| format!("no current dir: {error}"));
    let (checked, found) = match cwd.clone() {
        Ok(cwd) => check_server(&cwd),
        Err(why) => (Err(why), None),
    };
    match checked {
        Ok(()) => println!("Server and store: ok"),
        Err(why) => {
            println!("Server and store: {}", server_failure(why));
            checks.failed = true;
        }
    }
    if let Some(found) = found {
        server_version(&mut checks, &found);
    }
    println!("  {}", store(&dir.join("data")));
    println!("  {}", purge(&dir.join("data")));
    let named = harnesses.is_some();
    for harness in harnesses.unwrap_or_else(|| ORDER.to_vec()) {
        // The newer apps show only when connected or named. So an upgrade adds no lines, nor
        // a failure for an app found but never connected.
        if !named && NEWER.contains(&harness) && !connect::holds_entry(harness) {
            continue;
        }
        app(&mut checks, harness, &exe, &cwd);
    }
    sandboxes(Some(&dir));
    u8::from(checks.failed)
}

/// The apps doctor checks only when their config holds an atticdb entry, or they are named.
const NEWER: [Harness; 5] = [
    Harness::Gemini,
    Harness::Antigravity,
    Harness::ClaudeDesktop,
    Harness::Cursor,
    Harness::Windsurf,
];

/// Prints the server's version against this binary's, by [`version_line`].
fn server_version(checks: &mut Checks, found: &Found) {
    let (what, result) = version_line(found, crate::VERSION);
    checks.line(&what, result);
}

/// The line for a server `found` on `this` binary's version. Any other version fails, as
/// does none from a server too old to send one. That server runs old code until restarted.
/// The fix is to stop it, as `atticdb upgrade` may not: it is a no-op when up to date.
fn version_line(found: &Found, this: &str) -> (String, Result<(), String>) {
    let version = found.version.as_deref().unwrap_or("unknown");
    if found.version.as_deref() == Some(this) {
        return (format!("server version: {version}"), Ok(()));
    }
    let stop =
        found.pid.map_or_else(|| "stop the server".to_owned(), |pid| format!("stop pid {pid}"));
    let what = format!("server version: {version}, this binary is {this}");
    (what, Err(format!("{stop}. The next AtticDB call starts this binary's server.")))
}

/// Checks `harness`, when it is found: its parts, the binary its entry and hook run, and
/// the hook. `exe` is this binary.
fn app(
    checks: &mut Checks,
    harness: Harness,
    exe: &Result<String, String>,
    cwd: &Result<PathBuf, String>,
) {
    if !connect::detect(harness) {
        println!("{}: not found", title(harness));
        return;
    }
    println!("{}:", title(harness));
    let handoff = harness.supports_handoff() && connect::has_handoff(harness);
    let plan = plan(harness, handoff);
    let name = harness.name();
    let fix = format!("run atticdb setup --harness {name}, or atticdb connect {name}");
    let changes: Vec<&str> = (plan.lines.iter())
        .filter(|line| !line.state.in_place())
        .map(|line| line.text.as_str())
        .collect();
    match &plan.stopped {
        Some((_, error)) => checks.line("parts", Err(error.clone())),
        None if changes.is_empty() => checks.line("parts", Ok(())),
        None => {
            checks.line("parts", Err(format!("{} would change, {fix}", changes.len())));
            for change in changes {
                println!("    {change}");
            }
        }
    }
    let stale = match exe {
        Ok(exe) => stale(harness, exe),
        Err(why) => vec![why.clone()],
    };
    if stale.is_empty() {
        checks.line("binary", Ok(()));
    } else {
        checks.line("binary", Err(format!("stale, {fix}")));
        for stale in stale {
            println!("    {stale}");
        }
    }
    for warning in &plan.warnings {
        println!("  note: {warning}");
    }
    if plan.hooks_off {
        let off = if harness == Harness::Gemini { GEMINI_HOOKS_OFF } else { HOOKS_OFF };
        checks.warn("hook", off);
    } else if plan.hook.is_some_and(connect::State::in_place) {
        let hook = cwd.clone().and_then(|cwd| check_hook(harness, &cwd));
        checks.line("hook", hook);
    }
    if harness == Harness::Codex {
        if cfg!(windows) {
            println!("  {}", connect::CODEX_WINDOWS);
        }
        // It only reads config, and never shows codex's output, which may hold secrets.
        let what = "codex mcp get atticdb";
        if connect::on_path("codex") {
            checks.line(what, connect::verify_codex());
        } else {
            println!("  {what}: not verified: codex not found");
        }
    }
    if harness.supports_handoff() {
        let state = if handoff && !plan.hooks_off { handoff_status() } else { "off" };
        println!("  handoff: {state}");
    }
}

fn handoff_status() -> &'static str {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let home = crate::client::HomeReader::in_home("doctor", deadline, &crate::home::Lookup::ENV);
    let Ok(state) = home.and_then(|mut home| home.pauses()) else { return "unknown" };
    let paused = state["apps"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|app| matches!(app["agent"].as_str(), Some("codex" | "claude-code")));
    if paused || !state["all"].is_null() {
        "paused"
    } else {
        "on"
    }
}

/// What doctor says when Codex's config turns its hooks off.
const HOOKS_OFF: &str = "Codex's hooks are off, so memory won't load at chat start. Turn them \
                         on in [features] in config.toml: remove hooks = false, or set hooks = true";

/// What doctor says when Gemini CLI's settings turn AtticDB's hook off.
const GEMINI_HOOKS_OFF: &str = "Gemini CLI's hooks are off, so memory won't load at chat \
                                start. In hooksConfig in settings.json, set enabled to true, \
                                and remove \"atticdb\" from disabled";

/// The plan for `harness`. For Claude Code, Codex and Gemini CLI, the first of [`CHOSEN`] that
/// changes nothing, else the defaults' plan. The hooks count as left out on purpose only when
/// all of them are missing, so a hook that would change is never hidden.
fn plan(harness: Harness, handoff: bool) -> Report {
    let in_place = |report: &Report| {
        report.stopped.is_none() && report.lines.iter().all(|line| line.state.in_place())
    };
    let check = |options| connect::connect(harness, Options { handoff, ..options }, Mode::Plan);
    let first = check(CHOSEN[0]);
    let chosen = matches!(harness, Harness::ClaudeCode | Harness::Codex | Harness::Gemini);
    if in_place(&first) || !chosen {
        return first;
    }
    // Claude Code's PostCompact hook must be missing too, so a stale one still shows.
    let added = connect::State::Added;
    let hookless = first.hook == Some(added) && first.post_compact.is_none_or(|hook| hook == added);
    for options in CHOSEN[1..].iter().filter(|options| options.hook || hookless) {
        let report = check(*options);
        if in_place(&report) {
            return report;
        }
    }
    first
}

/// A line for each AtticDB binary that `harness`'s entry or hook runs and that is not `exe`, or
/// no longer exists.
fn stale(harness: Harness, exe: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (file, named) in connect::binaries(harness) {
        let file = file.display();
        // A link to this binary runs it too.
        match crate::platform::real_path(Path::new(&named)) {
            Err(_) => found.push(format!("{file} runs {named}, which no longer exists")),
            Ok(real) if real != Path::new(exe) => {
                found.push(format!("{file} runs {named}, not this atticdb, {exe}"));
            }
            Ok(_) => {}
        }
    }
    found
}

/// Checks the disk under the home `dir`: free space against the store's floor, the kind of
/// filesystem, and whether a sync app copies it.
fn disk(checks: &mut Checks, dir: &Path) {
    let data = dir.join("data");
    let on = if data.exists() { data } else { dir.to_owned() };
    let io = StdIo::new();
    match io.available_bytes(&on).and_then(|free| Ok((free, io.total_bytes(&on)?))) {
        Ok((free, total)) => {
            let floor = atticdb_core::EngineOptions::default().tape.free_space_floor;
            let floor = floor.unwrap_or_else(|| atticdb_tape::default_free_space_floor(total));
            let what = format!("free space: {} free, the floor is {}", size(free), size(floor));
            match space(free, floor) {
                Space::Ok => checks.line(&what, Ok(())),
                Space::Low => checks.warn(
                    &what,
                    "under 2x the floor. Writes stop below the floor, so free some space soon",
                ),
                Space::Full => checks.line(
                    &what,
                    Err("under the floor, so writes stop. Free some space on this disk".into()),
                ),
            }
        }
        Err(error) => checks.line("free space", Err(format!("{}: {error}", on.display()))),
    }
    match fs_type(&on) {
        Some(name) if remote(&name) => checks.warn(
            &format!("filesystem: {name}"),
            "a network or FUSE filesystem, where locks and syncs may not hold. Keep the home \
             on a local disk, with ATTICDB_HOME",
        ),
        Some(name) => checks.line(&format!("filesystem: {name}"), Ok(())),
        None => checks.line("filesystem: unknown", Ok(())),
    }
    let user = crate::home::user_home().ok();
    let real = std::fs::canonicalize(&on).ok();
    let found = [Some(dir.to_owned()), real].into_iter().flatten();
    match found.filter_map(|path| synced(&path, user.as_deref())).next() {
        Some(app) => checks.warn(
            "synced folder",
            &format!(
                "the home is in {app}, which may copy the store while it is written. Keep the \
                 home outside synced folders, with ATTICDB_HOME"
            ),
        ),
        None => checks.line("synced folder", Ok(())),
    }
}

/// The store line for the data dir `data`, by [`store_with`]. On Windows, a running server
/// replaces the MANIFEST by a rename, which fails while another process has it open. So
/// there doctor leaves the MANIFEST alone while a server holds the lock.
fn store(data: &Path) -> String {
    store_with(data, cfg!(windows) && crate::serve::lock_holder(data).is_some())
}

/// The store line for the data dir `data`, by [`store_text`]. It reads the MANIFEST without
/// the lock and opens no engine, so it works whether the server runs or not. With
/// `skip_manifest` it doesn't open the MANIFEST at all. It is informational, never a failure.
fn store_with(data: &Path, skip_manifest: bool) -> String {
    let (bytes, manifest) = match on_disk(data) {
        Ok(found) => found,
        Err(error) => return format!("store: size on disk unknown ({error})"),
    };
    if !manifest {
        return "store: not created yet".into();
    }
    let stored =
        (!skip_manifest).then(|| atticdb_tape::stored_segment_size(Arc::new(StdIo::new()), data));
    store_text(bytes, stored)
}

/// `store: <X> MB on disk, <S> MiB segments`, for `bytes` on disk and the `stored` segment
/// size. A size that can't be read says why, briefly. `None` is a MANIFEST left unread
/// while the server runs.
fn store_text(bytes: u64, stored: Option<atticdb_tape::Result<u64>>) -> String {
    const MIB: u64 = 1 << 20;
    let segments = match stored {
        None => "segment size not read while the server runs".into(),
        Some(Ok(size)) if size % MIB == 0 => format!("{} MiB segments", size / MIB),
        Some(Ok(size)) => format!("{size}-byte segments"),
        Some(Err(atticdb_tape::Error::CorruptionDetected { reason, .. })) => {
            format!("segment size unknown ({reason})")
        }
        Some(Err(atticdb_tape::Error::Io(_, message))) => {
            format!("segment size unknown ({message})")
        }
        Some(Err(error)) => format!("segment size unknown ({error})"),
    };
    format!("store: {:.1} MB on disk, {segments}", bytes as f64 / 1e6)
}

/// The purge line for the data dir `data`, by [`purge_text`]. It reads `PURGE` without the
/// lock, as [`store`] reads the MANIFEST. The waiting count comes from the running server's
/// stats, when it has counted.
fn purge(data: &Path) -> String {
    purge_text(&atticdb_core::purge_status(&StdIo::new(), data), waiting(data))
}

/// What `PURGE` says, and how many forgets wait for a purge, when known. An unknown count
/// never reads as nothing waiting.
fn purge_text(status: &atticdb_core::PurgeStatus, waiting: Option<u64>) -> String {
    use atticdb_core::PurgeStatus::{Done, Never, Running, Unreadable};
    match (status, waiting) {
        (Running { .. }, _) => "purge: interrupted. Run atticdb purge to finish it.".into(),
        (Unreadable(why), _) => format!("purge: {why}. Run atticdb purge to finish it."),
        (_, Some(0)) => "purge: nothing waiting".into(),
        (_, Some(1)) => "purge: 1 forget waits. Run atticdb purge to erase it from disk.".into(),
        (_, Some(n)) => {
            format!("purge: {n} forgets wait. Run atticdb purge to erase them from disk.")
        }
        (Never, None) => "purge: never run".into(),
        (Done { .. }, None) => "purge: the last run finished".into(),
    }
}

/// `forgets_unpurged` from the stats of the server on `data`. `None` with no server, or on
/// Windows, which serves no stats.
#[cfg(unix)]
fn waiting(data: &Path) -> Option<u64> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let (mut stream, _) = crate::launch::discover(data, deadline).ok()?;
    let host = [("Host", "localhost")];
    let response =
        crate::http::exchange(&mut stream, "GET", "/v1/stats", &host, &[], deadline, 1 << 20);
    let response = response.ok().filter(|response| response.status == 200)?;
    let stats: serde_json::Value = serde_json::from_slice(&response.body).ok()?;
    stats["forgets_unpurged"].as_u64()
}

#[cfg(not(unix))]
fn waiting(_: &Path) -> Option<u64> {
    None
}

/// The sizes of the regular files directly in `data`, summed, and whether a MANIFEST is
/// there. It neither follows symlinks nor recurses. A file that goes while it counts, such
/// as a spare being renamed, is skipped. It reads the listing's metadata, which on Windows
/// opens no file, so it can't block a server's rename.
fn on_disk(data: &Path) -> std::io::Result<(u64, bool)> {
    let (mut bytes, mut manifest) = (0u64, false);
    for entry in std::fs::read_dir(data)? {
        let Ok(entry) = entry else { continue };
        manifest |= entry.file_name() == "MANIFEST";
        // Like `symlink_metadata`, this doesn't follow a symlink.
        match entry.metadata() {
            Ok(meta) if meta.is_file() => bytes = bytes.saturating_add(meta.len()),
            _ => {}
        }
    }
    Ok((bytes, manifest))
}

/// Free space against the floor.
#[derive(Debug, PartialEq, Eq)]
enum Space {
    /// At least 2x the floor.
    Ok,
    /// Under 2x the floor.
    Low,
    /// Under the floor: writes stop.
    Full,
}

/// How `free` bytes compare to `floor`.
fn space(free: u64, floor: u64) -> Space {
    if free < floor {
        Space::Full
    } else if free < floor.saturating_mul(2) {
        Space::Low
    } else {
        Space::Ok
    }
}

/// `bytes` in GiB, MiB or bytes.
fn size(bytes: u64) -> String {
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    match bytes {
        GIB.. => format!("{:.1} GiB", bytes as f64 / GIB as f64),
        MIB.. => format!("{:.1} MiB", bytes as f64 / MIB as f64),
        _ => format!("{bytes} bytes"),
    }
}

/// The type of the filesystem that holds `path`, from `statfs`: `f_fstypename` on macOS, and
/// the `f_type` magic number on Linux. `None` when it can't be read.
#[cfg(target_os = "macos")]
fn fs_type(path: &Path) -> Option<String> {
    let stat = rustix::fs::statfs(path).ok()?;
    // `c_char` is `i8` here, so each byte is cast back.
    let name: Vec<u8> =
        stat.f_fstypename.iter().take_while(|byte| **byte != 0).map(|byte| *byte as u8).collect();
    String::from_utf8(name).ok()
}

/// See the macOS version.
#[cfg(target_os = "linux")]
fn fs_type(path: &Path) -> Option<String> {
    let stat = rustix::fs::statfs(path).ok()?;
    // `f_type`'s type differs between targets. Every one fits in an `i128`.
    Some(match i128::from(stat.f_type) {
        0x6969 => "nfs".into(),
        0x517b => "smb".into(),
        0xff53_4d42 => "cifs".into(),
        0xfe53_4d42 => "smb2".into(),
        0x6573_5546 => "fuse".into(),
        // Local filesystems, from linux/magic.h. ext2, ext3 and ext4 share 1 magic.
        0xef53 => "ext4".into(),
        0x5846_5342 => "xfs".into(),
        0x9123_683e => "btrfs".into(),
        0xf2f5_2010 => "f2fs".into(),
        0x2fc1_2fc1 => "zfs".into(),
        0x0102_1994 => "tmpfs".into(),
        0x794c_7630 => "overlayfs".into(),
        magic => format!("type {magic:#x}"),
    })
}

/// See the macOS version.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn fs_type(_path: &Path) -> Option<String> {
    None
}

/// Whether the filesystem type `name` is a network or FUSE one: NFS, SMB or CIFS, or FUSE.
fn remote(name: &str) -> bool {
    ["nfs", "smb", "cifs"].iter().any(|kind| name.starts_with(kind)) || name.contains("fuse")
}

/// The sync app that copies `path`, if any: iCloud Drive, a folder in `~/Library/CloudStorage`
/// such as Dropbox, OneDrive or Google Drive on macOS, or a path through a `Dropbox`,
/// `OneDrive` or `Google Drive` folder. A folder named `OneDrive - <org>`, as OneDrive for
/// work or school names it on Windows, counts as OneDrive too. `user` is `$HOME`.
fn synced(path: &Path, user: Option<&Path>) -> Option<&'static str> {
    if let Some(user) = user {
        if path.starts_with(user.join("Library/Mobile Documents")) {
            return Some("iCloud Drive");
        }
        if path.starts_with(user.join("Library/CloudStorage")) {
            return Some("a cloud storage folder");
        }
    }
    let text = format!("{}/", path.display());
    // Windows paths use `\`.
    let text = if cfg!(windows) { text.replace('\\', "/") } else { text };
    let apps =
        [("/Dropbox/", "Dropbox"), ("/OneDrive/", "OneDrive"), ("/Google Drive/", "Google Drive")];
    let found = apps.into_iter().find(|(folder, _)| text.contains(folder)).map(|(_, app)| app);
    found.or_else(|| text.contains("/OneDrive - ").then_some("OneDrive"))
}

/// Checks that this process can read and write the home `dir` and its `data/`, as the hook
/// and the server must. A sandbox that blocks the home fails here, and so do bad permissions.
/// A `data/` that doesn't exist yet is left to the caller. It writes nothing.
fn reachable(dir: &Path) -> Result<(), String> {
    for path in [dir.to_owned(), dir.join("data")] {
        match std::fs::read_dir(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound && path != dir => continue,
            Err(error) => {
                return Err(blocked(dir, &format!("{} can't be read: {error}", path.display())))
            }
            Ok(_) => {}
        }
        // A sandbox's denial shows in access(2) too, on macOS and on Linux's read-only mounts.
        #[cfg(unix)]
        {
            use rustix::fs::Access;
            if let Err(error) = rustix::fs::access(&path, Access::WRITE_OK | Access::EXEC_OK) {
                let error = std::io::Error::from(error);
                return Err(blocked(dir, &format!("{} can't be written: {error}", path.display())));
            }
        }
    }
    Ok(())
}

/// `what` went wrong in the home `dir`, and the fix.
fn blocked(dir: &Path, what: &str) -> String {
    format!(
        "{what}. In a sandbox, allow read and write access to {}. In Copilot CLI that is \
         sandbox.userPolicy.filesystem.readwritePaths. Else fix its permissions",
        dir.display()
    )
}

/// What doctor says after a failed server check `why`. When the OS denied access, as a
/// sandbox does, it adds the fix.
fn server_failure(why: String) -> String {
    let denied = ["(os error 1)", "(os error 13)"].iter().any(|code| why.contains(code));
    if cfg!(unix) && denied {
        return format!(
            "{why}. In a sandbox, allow read and write access to the server's socket and its \
             directory, by default the home's data/"
        );
    }
    why
}

/// Prints the sandbox note. Doctor checks a sandbox only when it runs inside it.
fn sandboxes(dir: Option<&PathBuf>) {
    let dir = dir.map_or_else(|| "the atticdb home".into(), |dir| dir.display().to_string());
    println!("Sandboxes:\n  Agents in a sandbox need read and write access to {dir}.");
    println!("  To check a sandbox, run atticdb doctor from the agent's shell in it.");
    println!("  App checks may fail there, as the sandbox may hide the apps' config.");
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A server on this binary's version is ok. Another version, or none, fails with the fix.
    #[test]
    fn server_version_lines() {
        let found = |version: Option<&str>, pid| Found { version: version.map(Into::into), pid };
        let fix =
            |stop: &str| Err(format!("{stop}. The next AtticDB call starts this binary's server."));
        let rows = [
            (found(Some("1.2.0"), Some(7)), "server version: 1.2.0", Ok(())),
            (
                found(Some("1.1.0"), Some(7)),
                "server version: 1.1.0, this binary is 1.2.0",
                fix("stop pid 7"),
            ),
            (
                found(None, Some(7)),
                "server version: unknown, this binary is 1.2.0",
                fix("stop pid 7"),
            ),
            (
                found(Some("1.1.0"), None),
                "server version: 1.1.0, this binary is 1.2.0",
                fix("stop the server"),
            ),
        ];
        for (found, what, result) in rows {
            assert_eq!(version_line(&found, "1.2.0"), (what.to_owned(), result), "{found:?}");
        }
    }

    /// A server or socket this process may not reach, as in a sandbox, gets the fix. Other
    /// failures don't.
    #[test]
    fn blocked_server_lines() {
        let fix = ". In a sandbox, allow read and write access to the server's socket and its \
                   directory, by default the home's data/";
        let sock = "no trusted server in time (/h/data/atticdb.sock: ";
        for error in ["Operation not permitted (os error 1)", "Permission denied (os error 13)"] {
            let why = format!("{sock}{error}), see /h/data/serve.log");
            let wanted = if cfg!(unix) { format!("{why}{fix}") } else { why.clone() };
            assert_eq!(server_failure(why), wanted);
        }
        let why = format!("{sock}Connection refused (os error 61)), see /h/data/serve.log");
        assert_eq!(server_failure(why.clone()), why);
    }

    /// The store line: MB with 1 decimal place, the segment size in MiB, or why it is unknown.
    #[test]
    fn store_lines() {
        use atticdb_tape::Error;
        let corrupt = |reason: &str| Error::CorruptionDetected {
            lsn: 0,
            segment: 0,
            offset: 0,
            reason: reason.into(),
        };
        let denied = Error::Io(ErrorKind::PermissionDenied, "Permission denied".into());
        let rows = [
            (35_651_871, Some(Ok(16 << 20)), "store: 35.7 MB on disk, 16 MiB segments"),
            (0, Some(Ok(64 << 20)), "store: 0.0 MB on disk, 64 MiB segments"),
            (1_049_999, Some(Ok(65_536)), "store: 1.0 MB on disk, 65536-byte segments"),
            (
                35_651_871,
                None,
                "store: 35.7 MB on disk, segment size not read while the server runs",
            ),
            (
                1_000_000,
                Some(Err(corrupt("invalid metadata length"))),
                "store: 1.0 MB on disk, segment size unknown (invalid metadata length)",
            ),
            (
                1_000_000,
                Some(Err(denied)),
                "store: 1.0 MB on disk, segment size unknown (Permission denied)",
            ),
            (
                1,
                Some(Err(Error::Poisoned)),
                "store: 0.0 MB on disk, segment size unknown (tape poisoned by a failed sync)",
            ),
        ];
        for (bytes, stored, line) in rows {
            assert_eq!(store_text(bytes, stored), line);
        }
    }

    /// The store's size counts only the regular files directly in the data dir. It follows no
    /// symlink and skips subdirectories. With no MANIFEST, the store isn't created yet.
    /// `skip_manifest`, as on Windows while a server runs, leaves the MANIFEST unread.
    #[test]
    fn the_purge_line_never_says_nothing_waits_from_an_unknown_count() {
        use atticdb_core::PurgeStatus::{Done, Never, Running, Unreadable};
        let running = Running { target: 9, done_through: 4 };
        let interrupted = "purge: interrupted. Run atticdb purge to finish it.";
        let three = "purge: 3 forgets wait. Run atticdb purge to erase them from disk.";
        let cases = [
            (Never, None, "purge: never run"),
            (Done { done_through: 4 }, None, "purge: the last run finished"),
            (Done { done_through: 4 }, Some(0), "purge: nothing waiting"),
            (Never, Some(3), three),
            (running.clone(), None, interrupted),
            (running, Some(0), interrupted),
            (
                Unreadable("PURGE: bad checksum".into()),
                Some(0),
                "purge: PURGE: bad checksum. Run atticdb purge to finish it.",
            ),
        ];
        for (status, waiting, line) in cases {
            assert_eq!(purge_text(&status, waiting), line, "{status:?}, {waiting:?}");
        }
    }

    #[test]
    fn store_counts_regular_files_only() {
        let dir = std::env::temp_dir().join(format!("atticdb-doctor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (data, outside) = (dir.join("data"), dir.join("outside"));
        std::fs::create_dir_all(data.join("sub")).unwrap();
        std::fs::write(&outside, vec![0; 5_000_000]).unwrap();
        std::fs::write(data.join("sub/inner"), vec![0; 5_000_000]).unwrap();
        std::fs::write(data.join("small"), vec![0; 1_000]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, data.join("link")).unwrap();
        assert_eq!(on_disk(&data).unwrap(), (1_000, false));
        assert_eq!(store(&data), "store: not created yet");
        assert_eq!(store_with(&data, true), "store: not created yet");
        std::fs::write(data.join("MANIFEST"), "x").unwrap();
        assert_eq!(on_disk(&data).unwrap(), (1_001, true));
        let line = "store: 0.0 MB on disk, segment size unknown (invalid metadata length)";
        assert_eq!(store(&data), line);
        assert_eq!(store_with(&data, false), line);
        let line = "store: 0.0 MB on disk, segment size not read while the server runs";
        assert_eq!(store_with(&data, true), line);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Free space against a 100-byte floor, and filesystem names.
    #[test]
    fn space_and_filesystems() {
        for (free, wanted) in [(0, Space::Full), (99, Space::Full), (100, Space::Low)] {
            assert_eq!(space(free, 100), wanted, "{free}");
        }
        for (free, wanted) in [(199, Space::Low), (200, Space::Ok), (u64::MAX, Space::Ok)] {
            assert_eq!(space(free, 100), wanted, "{free}");
        }
        for name in ["nfs", "smbfs", "cifs", "smb2", "fuse", "macfuse", "osxfuse"] {
            assert!(remote(name), "{name}");
        }
        for name in ["apfs", "hfs", "ext4", "btrfs", "xfs", "tmpfs", "type 0x1234"] {
            assert!(!remote(name), "{name}");
        }
    }

    /// Sync folders by path. A business OneDrive folder, `OneDrive - <org>`, counts too.
    #[test]
    fn synced_folders() {
        let user = Path::new("/Users/me");
        let rows = [
            ("/Users/me/Library/Mobile Documents/x", Some("iCloud Drive")),
            ("/Users/me/Library/CloudStorage/OneDrive-Org/x", Some("a cloud storage folder")),
            ("/home/me/Dropbox/atticdb", Some("Dropbox")),
            ("/home/me/OneDrive/atticdb", Some("OneDrive")),
            ("/home/me/OneDrive", Some("OneDrive")),
            ("/home/me/Google Drive/atticdb", Some("Google Drive")),
            ("/home/me/OneDrive - Contoso/atticdb", Some("OneDrive")),
            ("/home/me/OneDrive - Contoso", Some("OneDrive")),
            ("/home/me/OneDriveBackup/atticdb", None),
            ("/home/me/My OneDrive - notes/atticdb", None),
            ("/home/me/.local/share/atticdb", None),
        ];
        for (path, wanted) in rows {
            assert_eq!(synced(Path::new(path), Some(user)), wanted, "{path}");
        }
        #[cfg(windows)]
        for (path, wanted) in [
            (r"C:\Users\me\OneDrive - Contoso\atticdb", Some("OneDrive")),
            (r"C:\Users\me\OneDrive\atticdb", Some("OneDrive")),
            (r"C:\Users\me\AppData\Local\atticdb", None),
        ] {
            assert_eq!(synced(Path::new(path), None), wanted, "{path}");
        }
    }
}
