//! `atticdb purge`: erases forgotten records from the store's files (design 0011).
//!
//! It runs offline, on 1 hold of the store's `LOCK`. With no `--data-dir` it purges the home.
//! On Unix it asks, then stops the home's server. Windows can't stop it, so there purge asks
//! nothing, and a running server makes it exit 75.

use crate::serve::EXIT_LOCKED;
use atticdb_core::{EngineOptions, ErrorKind, Purge, PurgePlan};
use atticdb_tape::{Error, StdIo, SystemClock};
#[cfg(unix)]
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What a finished purge leaves, after its counts.
const LEAVES: &str = "Forgotten content is gone from the store's files. Names, keys, LSNs, \
                      times and sizes stay.";
/// What purge can't reach.
const COPIES: &str = "Old disk blocks, snapshots and backups may still hold copies. See \
                      https://github.com/Clawdlinux/atticdb/blob/main/docs/forget.md#what-purge-erases-and-what-it-leaves";
#[cfg(unix)]
const NEEDS_TERMINAL: &str = "atticdb purge needs a terminal, or --yes.";

/// Runs `atticdb purge`. Returns the exit code: 0 when it purged, had nothing to do, was a
/// dry run or was told no. 75 when a server holds the store. 2 for no terminal to ask on.
/// 1 for any other failure.
pub fn run(data_dir: Option<&Path>, dry_run: bool, yes: bool) -> u8 {
    match try_run(data_dir, dry_run, yes) {
        Ok(code) => code,
        Err((code, message)) => {
            eprintln!("atticdb: purge: {message}");
            code
        }
    }
}

fn try_run(data_dir: Option<&Path>, dry_run: bool, yes: bool) -> Result<u8, (u8, String)> {
    let (dir, options, home) = match data_dir {
        Some(dir) => (dir.to_owned(), EngineOptions::default(), false),
        None => {
            let home = crate::home::dir().map_err(|error| (1, error))?;
            (home.join("data"), home_options(&home), true)
        }
    };
    if !dir.join("MANIFEST").is_file() {
        return Err((1, format!("{} holds no store", dir.display())));
    }
    if dry_run {
        // Opening repairs a store, so the plan runs on a copy, as verify and dump do. The
        // original stays locked and is only read.
        return Ok(crate::ops::on_locked_copy(&dir, None, true, |copy| {
            let (io, clock) = (Arc::new(StdIo::new()), Arc::new(SystemClock));
            let purge = Purge::plan(io, clock, copy, options);
            let purge = purge.map_err(|error| format!("cannot plan the purge: {error}"))?;
            println!("{}", planned(purge.summary()));
            println!("Dry run: nothing changed.");
            Ok(())
        }));
    }
    // Only Unix can stop the home's server. On Windows a running one makes purge exit 75 below.
    #[cfg(unix)]
    if home {
        if !yes {
            if !crate::setup::terminal() {
                eprintln!("{NEEDS_TERMINAL}");
                return Ok(2);
            }
            let prompt = format!(
                "Erase forgotten records from {}? This stops the AtticDB server. [y/N] ",
                dir.display()
            );
            match ask(&prompt) {
                None => return Err((2, format!("no answer on stdin. {NEEDS_TERMINAL}"))),
                Some(answer) if crate::setup::yes_no(&answer) == Some(true) => {}
                Some(_) => {
                    println!("Nothing changed.");
                    return Ok(0);
                }
            }
        }
        crate::upgrade::stop_server(&dir);
    }
    #[cfg(not(unix))]
    let _ = yes;
    let (io, clock) = (Arc::new(StdIo::new()), Arc::new(SystemClock));
    let purge = Purge::plan(io, clock, &dir, options).map_err(|error| match error.kind {
        ErrorKind::Storage(Error::DataDirLocked { holder }) => {
            let stop = match cfg!(windows) && home {
                true => {
                    "Stop it first: end atticdb.exe in Task Manager, then run atticdb purge again."
                }
                false => "Stop the server first: purge runs offline.",
            };
            (EXIT_LOCKED, format!("{} is locked by {}. {stop}", dir.display(), holder.trim()))
        }
        _ => (1, format!("cannot open {}: {error}", dir.display())),
    })?;
    let plan = purge.summary().clone();
    println!("{}", planned(&plan));
    let done = purge.run().map_err(|error| match error.kind {
        ErrorKind::Storage(Error::DiskFull) => (
            1,
            format!(
                "not enough free space. It needs {} free above the free-space floor, for 1 \
                 segment copy. Purge frees no space itself. Nothing was lost: run it again \
                 when there is room.",
                mib(plan.segment_bytes)
            ),
        ),
        _ => (
            1,
            format!(
                "{error}. Each segment is whole, old or new. Run atticdb purge again to finish."
            ),
        ),
    })?;
    if done.records == 0 && !done.interrupted {
        println!("Nothing to erase.");
        return Ok(0);
    }
    let (records, segments) =
        (count(done.records, "record"), count(done.segments as u64, "segment"));
    println!("purged {records} in {segments}. Checkpoint rebuilt.");
    println!("{LEAVES}");
    println!("{COPIES}");
    Ok(0)
}

/// The engine options of the home's server, from its config. A config or model that can't
/// be read gives the defaults: a purge needs no model, and keeps a current vector index.
fn home_options(home: &Path) -> EngineOptions {
    let path: PathBuf = home.join(crate::home::CONFIG);
    let options =
        crate::config::Config::load(&path).and_then(|config| crate::serve::engine_options(&config));
    options.unwrap_or_else(|error| {
        eprintln!("atticdb: purge: {}: {error}. Using the default options.", path.display());
        EngineOptions::default()
    })
}

/// The plan line, as `purge: 41 forgotten records in 3 of 12 segments. Needs 16 MiB free.`
fn planned(plan: &PurgePlan) -> String {
    let mut line = match plan.records {
        0 => "purge: no forgotten records wait.".to_owned(),
        records => format!(
            "purge: {} in {} of {}. Needs {} free.",
            count(records, "forgotten record"),
            plan.segments,
            count(plan.total_segments as u64, "segment"),
            mib(plan.segment_bytes)
        ),
    };
    if plan.interrupted {
        line += " It finishes an interrupted purge.";
    }
    line
}

fn count(n: u64, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn mib(bytes: u64) -> String {
    match bytes % (1 << 20) {
        0 => format!("{} MiB", bytes >> 20),
        _ => format!("{bytes} bytes"),
    }
}

/// Prints `prompt` and reads 1 answer from stdin, trimmed. `None` at the end of stdin.
#[cfg(unix)]
fn ask(prompt: &str) -> Option<String> {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    match std::io::stdin().lock().read_line(&mut answer) {
        Ok(0) | Err(_) => {
            println!();
            None
        }
        Ok(_) => Some(answer.trim().to_owned()),
    }
}
