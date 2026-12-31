//! `atticdb setup`: finds the harnesses on this machine, asks which to connect, shows the plan,
//! connects them, then checks each one. The plan is [`connect::connect`] in [`Mode::Plan`], the same
//! code that writes, so the preview and `--dry-run` show what Apply does.

use crate::connect::{self, Harness, Line, Mode, Notes, Options, Report, State};
use crate::home::Lookup;
use crate::launch::Found;
use crate::seed;
use serde_json::{json, Value};
use std::io::{BufRead, IsTerminal, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where setup asks people to report what broke.
const ISSUES_URL: &str = "https://github.com/Clawdlinux/atticdb/issues";
const DISCORD_URL: &str = "https://discord.gg/nhDEvApTxq";

/// The flags of `atticdb setup`. Each one replaces a question.
#[derive(Clone, Debug)]
pub struct Flags {
    /// Preserve handoff settings, take the other defaults and don't ask `Apply?`.
    pub yes: bool,
    /// The apps to connect, from `--harness`.
    pub harnesses: Option<Vec<Harness>>,
    /// `--no-hook`: no SessionStart hook for Claude Code, Codex and Gemini CLI, and no
    /// PostCompact hook for Claude Code.
    pub no_hook: bool,
    /// Whether Claude Code, Codex and Gemini CLI save notes without asking, from `--notes`.
    pub notes: Option<Notes>,
    /// Print the plan and write nothing.
    pub dry_run: bool,
    /// `--no-import`: don't import AGENTS.md, CLAUDE.md and `.github/copilot-instructions.md`.
    pub no_import: bool,
}

/// What `atticdb setup --help` prints.
pub const USAGE: &str =
    "usage: atticdb setup [--yes] [--harness <list>] [--no-hook] [--notes ask|auto] [--no-import]
                     [--dry-run]

Finds VS Code, Copilot CLI, Claude Code, Codex, Gemini CLI, Antigravity, Claude Desktop, Cursor
and Windsurf.
It asks which to connect, and shows the plan.
Then it connects them, checks each one, and says what to do next.
It also offers to import the sections of this repo's AGENTS.md, CLAUDE.md and
.github/copilot-instructions.md as facts under repo/<repo>/imported/. The files stay as they are.

  --yes             keep each handoff choice, take other defaults and don't ask Apply?
  --harness <list>  connect these apps, a comma list of copilot, vscode, claude-code, codex,
                    gemini, antigravity, claude-desktop, cursor and windsurf
  --no-hook         no chat-start memory in Claude Code, Codex and Gemini CLI, and no saved
                    compaction summaries
  --notes ask|auto  ask before saving notes in Claude Code, Codex and Gemini CLI, or don't
                    (the default)
  --no-import       don't import the repo's AGENTS.md, CLAUDE.md and copilot-instructions.md
  --dry-run         print the plan, and write nothing

Without a terminal on stdin, it needs --yes or --dry-run.
Exit 0 when every app connected and passed its checks, 1 when not, 2 for a usage error.";

/// What setup says when it can't ask.
const NEEDS_TERMINAL: &str = "atticdb setup needs a terminal, or --yes. See atticdb setup --help.";

/// A testing aid: when it is `1`, stdin counts as a terminal, so tests can pipe the answers.
/// `atticdb upgrade` reads it too.
const INTERACTIVE_ENV: &str = "ATTICDB_SETUP_INTERACTIVE";

/// Whether stdin is a terminal, or counts as one by [`INTERACTIVE_ENV`].
pub(crate) fn terminal() -> bool {
    std::io::stdin().is_terminal()
        || std::env::var_os(INTERACTIVE_ENV).is_some_and(|value| value == "1")
}

/// How many answers a question takes before setup gives up.
const TRIES: usize = 3;

/// How long the hook may take to print its line: 1 s past its own stop, as harnesses give it
/// 5 s.
const HOOK_TIMEOUT: Duration = Duration::from_secs(crate::hook::HARD_STOP.as_secs() + 1);

/// Codex's next step when its config turns hooks off.
const CODEX_HOOKS_OFF: &str = "Codex: hooks are off ([features] hooks = false in config.toml), so \
                               memory won't load at chat start. Remove that line to turn them on.";

/// Gemini CLI's next step when its settings turn AtticDB's hook off.
const GEMINI_HOOKS_OFF: &str = "Gemini CLI: hooks are off (hooksConfig in settings.json), so \
                                memory won't load at chat start. Set enabled to true, and \
                                remove \"atticdb\" from disabled.";

/// What setup says after "found no apps": the shell verbs need no app. `atticdb` is how to
/// type this binary, from [`typed`].
fn try_shell(atticdb: &str) -> String {
    format!(
        "You can still try memory from the shell: {atticdb} fact set --key repo/demo/rule \
         --content \"Use pnpm\" and {atticdb} search --query pnpm"
    )
}

/// How to type this atticdb in a shell: `atticdb` when that name on `PATH` is this binary,
/// else its full path. A path with other than letters, digits and `/._+-` is single-quoted,
/// as `install.sh` quotes it. On Windows, `\` and `:` count as plain too. `atticdb` when the
/// binary can't be found.
pub(crate) fn typed() -> String {
    let this = std::env::current_exe().and_then(std::fs::canonicalize).ok();
    let found = connect::program("atticdb").and_then(|path| std::fs::canonicalize(path).ok());
    if this.is_none() || found == this {
        return "atticdb".into();
    }
    let Ok(path) = connect::binary() else { return "atticdb".into() };
    // Windows paths hold `\` and `:`, which its shells take as typed.
    let safe = if cfg!(windows) { "/._+-\\:" } else { "/._+-" };
    if path.chars().all(|c| c.is_ascii_alphanumeric() || safe.contains(c)) {
        path
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// How long the store may take to answer `fact_list`. 2 s are kept for the read, so a
/// server that is still starting, such as the one the hook check started, gets 13 s.
pub(crate) const STORE_TIMEOUT: Duration = Duration::from_secs(15);

/// The order apps are listed and connected in: the Copilot ones, Claude Code and Codex, then
/// the newer apps.
pub(crate) const ORDER: [Harness; 9] = [
    Harness::Copilot,
    Harness::Vscode,
    Harness::ClaudeCode,
    Harness::Codex,
    Harness::Gemini,
    Harness::Antigravity,
    Harness::ClaudeDesktop,
    Harness::Cursor,
    Harness::Windsurf,
];

/// The apps in a comma list of their names, such as `vscode` and `claude-code`, in [`ORDER`].
/// `None` when a name isn't one of those.
pub fn apps(list: &str) -> Option<Vec<Harness>> {
    let mut chosen = Vec::new();
    for name in list.split(',').map(str::trim) {
        chosen.push(Harness::parse(name)?);
    }
    Some(ORDER.into_iter().filter(|harness| chosen.contains(harness)).collect())
}

/// The app's name in sentences.
pub(crate) fn title(harness: Harness) -> &'static str {
    harness.title()
}

/// Runs `atticdb setup`. Returns the exit code: 0 when every chosen app connected with no
/// skipped part and passed its checks, 1 when not, 2 for a usage error or no answer. An app
/// that stopped gives its own code when that is higher. `--dry-run` exits as the plan would.
pub fn run(flags: Flags) -> u8 {
    let terminal = terminal();
    if !terminal && !flags.yes && !flags.dry_run {
        eprintln!("{NEEDS_TERMINAL}");
        return 2;
    }
    let stdout = std::io::stdout();
    if stdout.is_terminal() {
        print!("{}", crate::cli::header(crate::cli::style_for(&stdout), crate::VERSION));
    }
    // Without a terminal, `--dry-run` takes the defaults, so it never waits on stdin.
    let ask = terminal && !flags.yes;
    let stdin = std::io::stdin();
    let mut asker = Asker { input: stdin.lock() };
    let chosen = match choose(&flags, ask, &mut asker) {
        Ok(Some(chosen)) => chosen,
        Ok(None) => return 1,
        Err(error) => {
            eprintln!("atticdb: {error}");
            return 2;
        }
    };
    let (harnesses, options, seed) = chosen;
    let chosen: Vec<_> = harnesses
        .iter()
        .map(|&app| {
            let handoff = options.hook
                && app.supports_handoff()
                && if ask { options.handoff } else { connect::has_handoff(app) };
            (app, Options { handoff, ..options })
        })
        .collect();
    let planned = show_plan(&chosen);
    if flags.yes && options.hook && harnesses.iter().any(|app| app.supports_handoff()) {
        let enabled: Vec<_> =
            chosen.iter().filter(|(_, o)| o.handoff).map(|(app, _)| app.title()).collect();
        if enabled.is_empty() {
            println!("Handoff stays off. To turn it on, run atticdb connect <app> --handoff.");
        } else {
            println!("Handoff stays on for {}.", enabled.join(" and "));
        }
    }
    if let Some(seed) = &seed {
        seed.show();
    }
    if flags.dry_run {
        println!("Dry run: nothing was written.");
        return planned;
    }
    if ask {
        match asker.ask("Apply? [Y/n] ", true, yes_no, "Answer y or n.") {
            Ok(true) => {}
            Ok(false) => {
                println!("Nothing changed. To set it up later, run: {} setup", typed());
                return 0;
            }
            Err(error) => {
                eprintln!("atticdb: {error}");
                return 2;
            }
        }
    }
    apply(&chosen, seed.as_ref())
}

/// Asks on stdout and reads the answers from stdin.
struct Asker<R> {
    input: R,
}

impl<R: BufRead> Asker<R> {
    /// Prints `prompt` and reads 1 answer, trimmed. `None` at the end of stdin.
    fn line(&mut self, prompt: &str) -> Option<String> {
        print!("{prompt}");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        match self.input.read_line(&mut answer) {
            Ok(0) | Err(_) => {
                println!();
                None
            }
            Ok(_) => Some(answer.trim().to_owned()),
        }
    }

    /// Asks until `parse` takes the answer, at most [`TRIES`] times, printing `hint` after
    /// each answer it doesn't. An empty answer takes `default`.
    fn ask<T>(
        &mut self,
        prompt: &str,
        default: T,
        parse: impl Fn(&str) -> Option<T>,
        hint: &str,
    ) -> Result<T, String> {
        for _ in 0..TRIES {
            let answer = self.line(prompt);
            let answer = answer.ok_or_else(|| format!("no answer on stdin. {NEEDS_TERMINAL}"))?;
            if answer.is_empty() {
                return Ok(default);
            }
            if let Some(value) = parse(&answer) {
                return Ok(value);
            }
            println!("{hint}");
        }
        Err(format!("no valid answer after {TRIES} tries. {NEEDS_TERMINAL}"))
    }
}

/// `true` for y or yes, `false` for n or no, in any case.
pub(crate) fn yes_no(answer: &str) -> Option<bool> {
    match answer.to_ascii_lowercase().as_str() {
        "y" | "yes" => Some(true),
        "n" | "no" => Some(false),
        _ => None,
    }
}

/// What setup will do: the apps, their options, and the import plan when the repo has files
/// to import and the answer was yes.
type Chosen = (Vec<Harness>, Options, Option<seed::Plan>);

/// The apps, options and import, from the flags, else the answers, else the defaults. `None`
/// when no app was named and none was found.
fn choose(
    flags: &Flags,
    ask: bool,
    asker: &mut Asker<impl BufRead>,
) -> Result<Option<Chosen>, String> {
    let harnesses = match &flags.harnesses {
        Some(harnesses) => harnesses.clone(),
        None => {
            let found: Vec<Harness> = ORDER.into_iter().filter(|h| connect::detect(*h)).collect();
            if found.is_empty() {
                println!(
                    "atticdb found no apps: none of VS Code, Copilot CLI, Claude Code, Codex, \
                     Gemini CLI, Antigravity, Claude Desktop, Cursor or Windsurf has a config. \
                     None of code, copilot, claude, codex, gemini, agy, cursor or windsurf is on \
                     PATH. Install one, or name it with --harness.\n{}",
                    try_shell(&typed())
                );
                return Ok(None);
            }
            let names: Vec<&str> = found.iter().map(|harness| harness.name()).collect();
            let prompt = format!("Which apps? [{}] ", names.join(","));
            let hint = "Answer with a comma list of copilot, vscode, claude-code, codex, gemini, \
                        antigravity, claude-desktop, cursor and windsurf.";
            if ask {
                asker.ask(&prompt, found, apps, hint)?
            } else {
                found
            }
        }
    };
    // Only Claude Code, Codex and Gemini CLI take these 2. VS Code and Copilot CLI always get
    // the hook.
    let own = harnesses
        .iter()
        .any(|h| matches!(h, Harness::ClaudeCode | Harness::Codex | Harness::Gemini));
    let hint = "Answer y or n.";
    // Claude Code's PostCompact hook saves summaries, which can hold file contents and
    // secrets. So the question names it when Claude Code is chosen.
    let prompt = if harnesses.contains(&Harness::ClaudeCode) {
        "Load memory at chat start, and save Claude Code's compaction summaries? [Y/n] "
    } else {
        "Load memory at the start of each chat? [Y/n] "
    };
    let hook = match flags.no_hook {
        true => false,
        false if ask && own => asker.ask(prompt, true, yes_no, hint)?,
        false => true,
    };
    let notes = match flags.notes {
        Some(notes) => notes,
        None if ask && own => {
            // Gemini CLI's `trust` covers every atticdb tool, so there a rule saves without
            // asking too. The question says so only when Gemini CLI is chosen.
            let prompt = if harnesses.contains(&Harness::Gemini) {
                "Save notes without asking? (Claude Code, Codex and Gemini CLI. Saving a rule \
                 always asks, except in Gemini CLI, which then trusts every atticdb tool.) [Y/n] "
            } else {
                "Save notes without asking? (Claude Code and Codex. Saving a rule always asks.) \
                 [Y/n] "
            };
            if asker.ask(prompt, true, yes_no, hint)? {
                Notes::Auto
            } else {
                Notes::Ask
            }
        }
        None => Notes::Auto,
    };
    let handoff = ask
        && hook
        && harnesses.iter().any(|app| app.supports_handoff())
        && asker.ask(
            &format!("{} Turn on handoff? [y/N] ", connect::HANDOFF_NOTICE),
            false,
            yes_no,
            hint,
        )?;
    let cwd = std::env::current_dir().ok();
    let seed = cwd.filter(|_| !flags.no_import).and_then(|cwd| seed::plan(&cwd));
    // A plan with nothing to set still shows its skips, with no question.
    let seed = match seed {
        Some(seed) if ask && seed.len() > 0 => {
            asker.ask(&seed.question(), true, yes_no, hint)?.then_some(seed)
        }
        seed => seed,
    };
    Ok(Some((harnesses, Options { force: false, hook, notes, handoff }, seed)))
}

/// Prints `report`'s lines under its app, then its error and warnings. Lines in `shown` are
/// left out, and the printed ones are added.
fn show(harness: Harness, report: &Report, shown: &mut Vec<String>, stopped: &str) {
    println!("{}:", title(harness));
    for line in report.lines.iter().map(|line| &line.text) {
        if !shown.iter().any(|seen| seen == line) {
            println!("  {line}");
            shown.push(line.to_owned());
        }
    }
    if let Some((_, error)) = &report.stopped {
        println!("  {stopped}: {error}");
    }
    for warning in &report.warnings {
        println!("  note: {warning}");
    }
}

/// Prints the plan: 1 line per file and part, for each app. VS Code and Copilot CLI share 2
/// files, so their lines show once.
/// Returns the exit code the plan gives, by [`code`].
fn show_plan(chosen: &[(Harness, Options)]) -> u8 {
    println!("Plan:");
    let (mut shown, mut reports) = (Vec::new(), Vec::new());
    for &(harness, options) in chosen {
        // Copilot CLI goes first, by `ORDER`. Once its plan adds its entry, VS Code reads that.
        let copilot = chosen.iter().zip(&reports).any(|((other, _), report): (_, &Report)| {
            *other == Harness::Copilot && report.stopped.is_none()
        });
        let report = match harness {
            Harness::Vscode if copilot => {
                connect::connect_vscode_after_copilot(options, Mode::Plan)
            }
            _ => connect::connect(harness, options, Mode::Plan),
        };
        show(harness, &report, &mut shown, "stopped");
        reports.push(report);
        if harness == Harness::Vscode {
            let dir = connect::copilot_home().map(|dir| dir.display().to_string());
            let dir = dir.unwrap_or_else(|_| "~/.copilot".into());
            println!(
                "  VS Code's Copilot chat reads the Copilot hook and instructions in {dir}, so \
                 VS Code gets those too."
            );
        }
        if cfg!(windows) && harness == Harness::Codex {
            println!("  {}", connect::CODEX_WINDOWS);
        }
    }
    if chosen.iter().any(|(h, o)| !o.hook && matches!(h, Harness::Vscode | Harness::Copilot)) {
        println!("VS Code and Copilot CLI always get the sessionStart hook.");
    }
    code(&reports)
}

/// The highest code an app stopped with, else 1 when a part was skipped or failed, else 0.
fn code(reports: &[Report]) -> u8 {
    let stopped = reports.iter().filter_map(|report| report.stopped.as_ref());
    let stopped = stopped.map(|(code, _)| *code).max();
    stopped.unwrap_or_else(|| u8::from(reports.iter().any(Report::skipped)))
}

/// Connects each app with its options in turn, past any that fails, then sets `seed`'s facts.
/// Then it checks each app and prints what to do next, plus a "Try it" step when all went
/// well. Returns the highest exit code an app stopped with. Else it returns 1 when a part was
/// skipped, a fact failed or a check failed.
fn apply(chosen: &[(Harness, Options)], seed: Option<&seed::Plan>) -> u8 {
    println!("Applying:");
    let mut reports = Vec::new();
    for &(harness, options) in chosen {
        let report = connect::connect(harness, options, Mode::Apply);
        show(harness, &report, &mut Vec::new(), "failed");
        reports.push((harness, options, report));
    }
    let skipped = reports.iter().filter(|(.., report)| report.skipped()).count();
    println!("{} connected, {skipped} with skipped parts.", reports.len() - skipped);
    let mut failed_check = seed.is_some_and(|seed| seed.len() > 0 && !seed.apply());
    println!("Checks:");
    let cwd = std::env::current_dir().map_err(|error| format!("no current dir: {error}"));
    let mut store = None;
    let mut next = Vec::new();
    let mut has_hook = false;
    for (harness, options, report) in reports.iter().filter(|(.., r)| r.stopped.is_none()) {
        let (harness, options, mut failed) = (*harness, *options, Vec::new());
        // The parts are in place when a plan now finds nothing to change.
        let plan = connect::connect(harness, options, Mode::Plan);
        for line in plan.lines.iter().filter(|line| !in_place(line)) {
            failed.push(format!("not in place: {}", line.text));
        }
        failed.extend(plan.stopped.map(|(_, error)| error));
        // What is installed, not what was asked for: --no-hook keeps an older hook, and a
        // hook that was asked for may have been skipped.
        let installed = connect::connect(harness, Options { hook: true, ..options }, Mode::Plan);
        if harness == Harness::Codex {
            failed.extend(connect::verify_codex().err());
            if installed.hooks_off {
                next.push(CODEX_HOOKS_OFF.into());
            } else if plan.hook.is_some_and(State::in_place) {
                // Codex's own steps name the approval, and say when others moved. A rerun
                // has none, but the hook may still need approving.
                next.extend(report.next.iter().cloned());
                if report.next.is_empty() {
                    next.push(connect::CODEX_APPROVE.into());
                }
            }
        }
        if harness == Harness::Gemini && installed.hooks_off {
            next.push(GEMINI_HOOKS_OFF.into());
        }
        // Codex on Windows has no hook to check. The entry-only apps have none.
        let codex_hook = !(cfg!(windows) && harness == Harness::Codex);
        let own_hook = matches!(harness, Harness::ClaudeCode | Harness::Codex | Harness::Gemini);
        if (options.hook && codex_hook && own_hook)
            || matches!(harness, Harness::Vscode | Harness::Copilot)
        {
            let hook = cwd.clone().and_then(|cwd| check_hook(harness, &cwd));
            failed.extend(hook.err().map(|why| format!("hook: {why}")));
        }
        // They read their config only at start.
        if matches!(
            harness,
            Harness::Antigravity | Harness::ClaudeDesktop | Harness::Cursor | Harness::Windsurf
        ) {
            next.extend(report.next.iter().cloned());
        }
        let hook = installed.hook.is_some_and(State::in_place) && !installed.hooks_off;
        has_hook |= hook;
        if !options.hook && installed.hook == Some(State::Updated) {
            next.push(format!(
                "{}: an outdated chat-start hook is still there. Run setup without --no-hook to \
                 update it.",
                title(harness)
            ));
        } else if !hook && !installed.hooks_off {
            next.push(format!(
                "{}: no chat-start hook. Ask your agent to check AtticDB memory.",
                title(harness)
            ));
        }
        let checked = || cwd.clone().and_then(|cwd| check_store(&cwd));
        let store = store.get_or_insert_with(checked);
        failed.extend(store.clone().err().map(|why| format!("store: {why}")));
        if failed.is_empty() {
            println!("  {}: ok", title(harness));
        } else {
            println!("  {}: {} failed", title(harness), failed.len());
            for failed in failed {
                println!("    {failed}");
            }
            failed_check = true;
        }
    }
    let connected: Vec<Harness> =
        reports.iter().filter(|(.., report)| report.stopped.is_none()).map(|(h, ..)| *h).collect();
    if has_hook {
        next.push("Start new chat sessions to load memory.".into());
    }
    if connected.contains(&Harness::Vscode) {
        next.push("VS Code: reload the window to load atticdb.".into());
    }
    if !next.is_empty() {
        println!("Next:");
        for step in next {
            println!("  {step}");
        }
    }
    let applied: Vec<Report> = reports.into_iter().map(|(.., report)| report).collect();
    let exit = code(&applied).max(u8::from(failed_check));
    if exit == 0 && !connected.is_empty() {
        let key = try_key(cwd.ok().as_deref().and_then(crate::home::repo));
        let atticdb = typed();
        println!("Try it: {atticdb} fact set --key {key} --content \"Use pnpm, not npm\"");
        if has_hook {
            println!("Then open a new chat and ask: what are this repo's rules?");
        } else {
            println!("Then open a new chat and ask: check AtticDB memory for this repo's rules.");
        }
        println!("See what your agent gets at chat start: {atticdb} studio");
        println!("Tell us what broke or what you need: {ISSUES_URL} or {DISCORD_URL}");
    }
    // The update notice, if any, comes last and doesn't change the code.
    if let Ok(dir) = crate::home::dir() {
        crate::update::show(&dir);
    }
    exit
}

/// The `--key` for the "Try it" step: `repo/<repo>/rule`, under the repo the session-start
/// hook reads for this dir, else `demo`. A name with spaces or other shell characters is
/// double-quoted. One that double quotes can't hold as typed uses `demo`.
fn try_key(repo: Option<String>) -> String {
    let repo = repo.unwrap_or_else(|| "demo".into());
    let key = format!("repo/{repo}/rule");
    if repo.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        key
    } else if repo.chars().any(|c| "$`\"\\!".contains(c) || c.is_control()) {
        "repo/demo/rule".into()
    } else {
        format!("\"{key}\"")
    }
}

/// Whether a plan line says its part needs nothing.
fn in_place(line: &Line) -> bool {
    line.state.in_place()
}

/// Runs `atticdb hook session-start --harness <harness>` with the stdin that harness gives it
/// for a chat in `cwd`. It must exit 0 within [`HOOK_TIMEOUT`] and print JSON. Its output,
/// which holds memory, is never shown.
pub(crate) fn check_hook(harness: Harness, cwd: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| format!("no atticdb binary: {error}"))?;
    // The harness sends `cwd` as a JSON string, which must be UTF-8.
    let cwd = cwd.to_str().ok_or("the current dir is not UTF-8, so it can't go in JSON")?;
    let input = match harness {
        Harness::ClaudeCode | Harness::Codex | Harness::Gemini => {
            json!({"cwd": cwd, "hook_event_name": "SessionStart"})
        }
        // The entry-only apps have no hook, so they get the plain shape.
        Harness::Vscode
        | Harness::Copilot
        | Harness::Antigravity
        | Harness::ClaudeDesktop
        | Harness::Cursor
        | Harness::Windsurf => {
            json!({"cwd": cwd})
        }
    };
    let mut command = Command::new(exe);
    command.args(["hook", "session-start", "--harness", harness.name()]);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Its own group, so a timeout kills whatever it started too.
    #[cfg(unix)]
    command.process_group(0);
    // `kill_group` ends its whole tree with taskkill.
    #[cfg(windows)]
    crate::platform::no_window(&mut command);
    let mut child = crate::spawn(&mut command).map_err(|error| format!("cannot start: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.to_string().as_bytes());
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = stdout.take(1 << 20).read_to_end(&mut out);
            let _ = sender.send(out);
        });
    }
    let deadline = Instant::now() + HOOK_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                kill_group(&mut child);
                return Err(format!("no answer in {} s", HOOK_TIMEOUT.as_secs()));
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    if !status.success() {
        return Err(format!("it failed ({status})"));
    }
    let out = receiver.recv_timeout(Duration::from_secs(1));
    let out = out.map_err(|_| "it did not close its output".to_owned())?;
    serde_json::from_slice::<Value>(&out).map_err(|_| "it did not print JSON".to_owned())?;
    Ok(())
}

/// Kills the process group that `child` leads, as `process_group(0)` made it, so whatever it
/// started goes too, then reaps `child`. A group's id is not reused while the group has
/// members, so this is safe after `child` exited too.
#[cfg(unix)]
pub(crate) fn kill_group(child: &mut std::process::Child) {
    let group = rustix::process::Pid::from_child(child);
    let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    let _ = child.kill();
    let _ = child.wait();
}

/// Kills `child` and every process it started, then reaps it, by `taskkill /T`.
#[cfg(windows)]
pub(crate) fn kill_group(child: &mut std::process::Child) {
    crate::platform::kill_tree(child);
    let _ = child.kill();
    let _ = child.wait();
}

/// Reads `fact_list` from the home, as the hook does for a chat in `cwd`.
pub(crate) fn check_store(cwd: &Path) -> Result<(), String> {
    check_server(cwd).0
}

/// [`check_store`], and the server it found through `LOCK`, if any. That one may have answered
/// even when the read failed.
pub(crate) fn check_server(cwd: &Path) -> (Result<(), String>, Option<Found>) {
    let session = crate::home::repo(cwd).unwrap_or_else(|| "setup".into());
    let deadline = Instant::now() + STORE_TIMEOUT;
    let mut home = match crate::client::HomeReader::in_home(&session, deadline, &Lookup::ENV) {
        Ok(home) => home,
        Err(why) => return (Err(why), None),
    };
    let read = home.read("setup", "fact_list", &json!({"prefix": "user/", "limit": 1}));
    (read.map(drop), home.found().cloned())
}
