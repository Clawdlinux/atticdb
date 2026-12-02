//! `atticdb purge` on the engine (design 0011): plan and rewrite under 1 lock hold, the
//! checkpoint barrier, crash images, faults and the waiting count.
use crate::support::*;
use atticdb_core::{
    forget::Selector, Engine, ErrorKind, NewTurn, Purge, PurgePlan, PurgeStatus, Role, WindowQuery,
};
use atticdb_tape::sim::SimClock;
use atticdb_tape::{Error, HookIo, Io, Op, SimDisk};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// A turn under the 256-byte compression floor, so its text is plain on disk.
fn said(text: String) -> NewTurn {
    NewTurn { role: Role::User, content: format!("{text}{}", "x".repeat(150)).into(), meta: vec![] }
}

/// What a store was written with: tokens that must go and tokens that must stay.
struct Written {
    keyed: atticdb_core::Appended,
    durable: u64,
    gone: Vec<String>,
    kept: Vec<String>,
}

/// 300 turns to forget and 300 to keep, spread over several 64 KiB segments. A keyed batch
/// forgotten by LSN, and a fact key with more revisions than `fact_history`, forgotten whole,
/// then written again. A checkpoint is saved before the forgets, so its retry digest is stale.
fn written(engine: &Engine) -> Written {
    let (mut gone, mut kept) = (Vec::new(), Vec::new());
    for i in 0..300 {
        let (bye, stay) = (format!("gone-{i:04}-"), format!("kept-{i:04}-"));
        engine.append(&scope("gone"), vec![said(bye.clone())], None).unwrap();
        engine.append(&scope("kept"), vec![said(stay.clone())], None).unwrap();
        gone.push(bye);
        kept.push(stay);
    }
    let batch = (0..3).map(|i| said(format!("keyed-{i}-"))).collect();
    let keyed = engine.append(&scope("keyed"), batch, Some("k")).unwrap();
    gone.extend((0..3).map(|i| format!("keyed-{i}-")));
    for revision in 0..5 {
        let text = format!("fact-{revision}-secret");
        let fact = NewFactText { key: "f/secret", text: &text };
        engine.fact_put("tenant", fact.into(), None, None).unwrap();
        gone.push(text);
    }
    engine.checkpoint().unwrap();
    engine
        .forget(
            "tenant",
            Selector::Session { agent: "agent".into(), session: "gone".into() },
            None,
            None,
        )
        .unwrap();
    let lsns = (keyed.first_lsn..=keyed.last_lsn).collect();
    engine.forget("tenant", Selector::Lsns(lsns), None, None).unwrap();
    engine.forget("tenant", Selector::FactKey("f/secret".into()), None, None).unwrap();
    // A later revision is above the cutoff, so it stays.
    let fact = NewFactText { key: "f/secret", text: "fact-after-stays" };
    engine.fact_put("tenant", fact.into(), None, None).unwrap();
    kept.push("fact-after-stays".into());
    let durable = engine.metrics().unwrap().durable_lsn;
    Written { keyed, durable, gone, kept }
}

struct NewFactText<'a> {
    key: &'a str,
    text: &'a str,
}

impl From<NewFactText<'_>> for atticdb_core::NewFact {
    fn from(fact: NewFactText<'_>) -> Self {
        Self { key: fact.key.into(), content: fact.text.into(), meta: vec![], agent: "a".into() }
    }
}

/// A `VECTORS` file covering `lsn`, whose record has the header `mark`, with 1 row: a
/// 1-dimension vector of the record at `row`. Its layout is the vector index's.
fn vectors_file(lsn: u64, mark: [u64; 4], row: u64) -> Vec<u8> {
    let mut bytes = b"ATTICVEC".to_vec();
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.push(b'm');
    bytes.extend_from_slice(&lsn.to_le_bytes());
    let [kind, txn, time, tenant] = mark;
    bytes.push(1);
    bytes.push(kind as u8);
    bytes.extend_from_slice(&txn.to_le_bytes());
    bytes.extend_from_slice(&time.to_le_bytes());
    bytes.extend_from_slice(&(tenant as u32).to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&(tenant as u32).to_le_bytes());
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&row.to_le_bytes());
    bytes.extend_from_slice(&1f32.to_le_bytes());
    bytes.push(1);
    let crc = atticdb_tape::crc32c(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes
}

/// Every file of the closed store at `db`, as raw bytes.
fn raw(io: &dyn Io) -> Vec<u8> {
    let paths = io.list(Path::new("db")).unwrap();
    paths.iter().flat_map(|path| raw_file(io, path)).collect()
}

/// The files that hold the store's content, by name. `LOCK`, spares and LSN index files
/// change at any open.
fn stored(io: &dyn Io) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let content = |name: &str| {
        name.starts_with("seg-")
            || name.starts_with("ckpt-")
            || ["MANIFEST", "SUPERBLOCK", "CHECKPOINT", "PURGE", "VECTORS"].contains(&name)
    };
    let mut paths = io.list(Path::new("db")).unwrap();
    paths.retain(|path| content(path.file_name().unwrap().to_str().unwrap()));
    paths.sort();
    paths.into_iter().map(|path| (path.clone(), raw_file(io, &path))).collect()
}

fn raw_file(io: &dyn Io, path: &Path) -> Vec<u8> {
    let file = io.open(path).unwrap();
    let mut bytes = vec![0; io.len(file).unwrap() as usize];
    assert_eq!(io.read_at(file, 0, &mut bytes).unwrap(), bytes.len());
    io.close(file).unwrap();
    bytes
}

/// How many of `tokens` appear in `bytes`.
fn found(bytes: &[u8], tokens: &[String]) -> usize {
    let text = String::from_utf8_lossy(bytes);
    tokens.iter().filter(|token| text.contains(token.as_str())).count()
}

fn plan(io: Arc<dyn Io>) -> Result<Purge, atticdb_core::EngineError> {
    Purge::plan(io, Arc::new(SimClock::default()), "db", options())
}

/// Reads that must hold on any image of the store, purged or not, and after a purge.
#[track_caller]
fn reads_hold(engine: &Engine, w: &Written, case: &str) {
    let window = engine.window(&scope("gone"), WindowQuery::Last(300)).unwrap();
    assert_eq!(window.len(), 300, "{case}");
    assert!(window.iter().all(|turn| turn.redacted && turn.content.is_empty()), "{case}");
    let window = engine.window(&scope("kept"), WindowQuery::Last(300)).unwrap();
    let text = |turn: &atticdb_core::Turn| String::from_utf8_lossy(&turn.content)[..10].to_owned();
    let texts: Vec<String> = window.iter().map(text).collect();
    assert_eq!(texts, w.kept[..300], "{case}: kept turns read as written");
    let current = engine.fact_get("tenant", "f/secret").unwrap().unwrap();
    assert_eq!(current.content, b"fact-after-stays", "{case}");
    // The original payload always gets the original receipt, digest or not.
    let batch = (0..3).map(|i| said(format!("keyed-{i}-"))).collect();
    let retry = engine.append(&scope("keyed"), batch, Some("k")).unwrap();
    assert_deduplicated(&w.keyed, retry, case);
    assert_eq!(engine.metrics().unwrap().durable_lsn, w.durable, "{case}: no writes");
}

#[test]
fn a_purge_erases_forgotten_content_under_1_lock_and_every_crash_image_opens() {
    // As on POSIX, and as on Windows: `sync_dir` is a no-op and a rename flushes its folder
    // itself (D122).
    for case in ["posix", "windows"] {
        let io = Arc::new(HookIo::sim(31));
        if case == "windows" {
            let disk = io.inner.clone();
            io.add(move |op, next| match op {
                Op::SyncDir(_) => Ok(()),
                Op::Rename(_, to) => {
                    next()?;
                    disk.sync_dir(to.parent().unwrap())
                }
                _ => next(),
            });
        }
        let engine = open(io.clone(), options());
        let w = written(&engine);
        drop(engine);
        // A `VECTORS` current by its header, but with a row for a record the purge husks.
        let disk = Arc::new(io.inner.clone());
        let vectors = vectors_file(w.durable, mark(&disk, w.durable), w.keyed.first_lsn);
        let file = io.create(Path::new("db/VECTORS")).unwrap();
        io.write_at(file, 0, &vectors).unwrap();
        io.sync_data(file).unwrap();
        io.close(file).unwrap();
        let before = raw(io.as_ref());
        assert_eq!(found(&before, &w.gone), w.gone.len(), "{case}: forget leaves the bytes");

        let purge = plan(io.clone()).unwrap();
        let summary = purge.summary().clone();
        // 300 turns, 3 keyed turns and 5 revisions, 2 of them past `fact_history`'s cap.
        assert_eq!(summary.records, 308, "{case}");
        assert!(summary.segments >= 2 && summary.segments <= summary.total_segments, "{case}");
        assert_eq!((summary.target, summary.interrupted), (w.durable, false), "{case}");
        assert_eq!(summary.segment_bytes, 64 * 1024, "{case}");
        // The plan holds `LOCK`, naming purge.
        let error = Engine::open_with(io.clone(), Arc::new(SimClock::default()), "db", options());
        match error.map(drop).unwrap_err().kind {
            ErrorKind::Storage(Error::DataDirLocked { holder }) => {
                assert!(holder.contains("purge"), "{case}: {holder}")
            }
            kind => panic!("{case}: {kind:?}"),
        }
        let images = io.capture();
        assert_eq!(purge.run().unwrap(), summary, "{case}");
        let images = std::mem::take(&mut *images.lock().unwrap());
        // Of each run of writes to 1 file, only the last image: the ones before it hold the
        // same steps, with fewer bytes in that file.
        let file = |event: &str| {
            let written = event.strip_prefix("write ")?;
            Some(written.rsplit_once(' ')?.0.to_owned())
        };
        let next: Vec<Option<String>> =
            images.iter().skip(1).map(|(e, _)| file(e)).chain([None]).collect();
        let images: Vec<_> = images
            .into_iter()
            .zip(next)
            .filter(|((event, _), next)| file(event).is_none() || file(event) != *next)
            .map(|(image, _)| image)
            .collect();
        eprintln!("{case}: {} crash images", images.len());

        // Gone from every file. What wasn't forgotten stays.
        let after = raw(io.as_ref());
        assert_eq!(found(&after, &w.gone), 0, "{case}: purged");
        assert_eq!(found(&after, &w.kept), w.kept.len(), "{case}: kept");
        let status = atticdb_core::purge_status(io.as_ref(), Path::new("db"));
        assert_eq!(status, PurgeStatus::Done { done_through: w.durable }, "{case}");

        // `PURGE` says running before anything else changes. The MANIFEST goes to 4 before
        // the first segment swap, and `PURGE` says done last, after the new checkpoint.
        let events: Vec<String> = images.iter().map(|(e, _)| e.replace('\\', "/")).collect();
        let at = |prefix: &str| events.iter().position(|e| e.starts_with(prefix)).unwrap();
        let last = |prefix: &str| events.iter().rposition(|e| e.starts_with(prefix)).unwrap();
        let swap = at("rename db/purge.tmp db/seg-");
        assert!(at("rename db/PURGE.tmp db/PURGE") < at("remove db/CHECKPOINT"), "{case}");
        assert!(at("remove db/CHECKPOINT") < at("rename db/MANIFEST.tmp"), "{case}");
        assert!(at("rename db/MANIFEST.tmp") < swap, "{case}");
        // `VECTORS` goes before the first swap. On POSIX a folder sync makes that durable.
        let removed = at("remove db/VECTORS");
        assert!(removed < swap, "{case}");
        if case == "posix" {
            assert_eq!(events[removed + 1], "dir-sync db", "{case}");
        }
        assert!(!io.exists(Path::new("db/VECTORS")).unwrap(), "{case}");
        assert!(last("rename db/CHECKPOINT.next") < last("rename db/PURGE.tmp"), "{case}");

        let open_on = |disk: &SimDisk| {
            let disk = Arc::new(disk.clone());
            (disk.clone(), open(disk, options()))
        };
        let (_, engine) = open_on(&io.inner);
        reads_hold(&engine, &w, case);
        let m = engine.metrics().unwrap();
        assert_eq!((m.replayed_records, m.checkpoint_warnings), (0, 0), "{case}: its checkpoint");
        assert_eq!(m.manifest_version, atticdb_tape::MANIFEST_PURGED, "{case}");
        // Purged now: a retry with a new payload gets the original receipt, and placeholders
        // say purged, under the forget.
        let batch = (0..5).map(|i| said(format!("new-{i}-"))).collect();
        let retry = engine.append(&scope("keyed"), batch, Some("k")).unwrap();
        assert_deduplicated(&w.keyed, retry, case);
        let window = engine.window(&scope("gone"), WindowQuery::Last(300)).unwrap();
        assert!(window.iter().all(|turn| turn.purged), "{case}");
        let history = engine.fact_history("tenant", "f/secret", usize::MAX).unwrap();
        let purged: Vec<bool> = history.revisions.iter().map(|rev| rev.purged).collect();
        assert!(!purged[0], "{case}: the revision after the forget");
        assert!(purged[1..].iter().all(|&purged| purged), "{case}: {purged:?}");
        // The saved checkpoint holds what a full replay builds (I9 included).
        let snapshot = |engine: &Engine| {
            let m = engine.metrics().unwrap();
            (m.facts, m.fact_revisions, m.dedup_entries, m.tenants, m.forgotten_lsns)
        };
        let loaded = snapshot(&engine);
        drop(engine);
        let replay = Arc::new(io.inner.clone());
        replay.remove(Path::new("db/CHECKPOINT")).unwrap();
        let engine = open(replay, options());
        assert_eq!(engine.metrics().unwrap().replayed_records, w.durable, "{case}");
        assert_eq!(snapshot(&engine), loaded, "{case}: checkpoint equals a full replay");
        drop(engine);

        // A crash at any step leaves a store that opens, reads the same and loads no stale
        // checkpoint. A rerun finishes the purge.
        for (index, (event, image)) in images.iter().enumerate() {
            let case = format!("{case}, crash after {event}");
            let swapped = found(&raw(image), &w.gone) < w.gone.len();
            let done = atticdb_core::purge_status(image, Path::new("db"))
                == PurgeStatus::Done { done_through: w.durable };
            let (disk, engine) = open_on(image);
            let m = engine.metrics().unwrap();
            if swapped && !done {
                assert_eq!(m.replayed_records, w.durable, "{case}: no stale checkpoint loads");
            }
            reads_hold(&engine, &w, &case);
            drop(engine);
            assert!(!disk.exists(Path::new("db/purge.tmp")).unwrap(), "{case}");
            // Reruns are slow in debug builds, so every 7th image and the last few.
            if index % 7 == 0 || index + 3 >= images.len() {
                plan(disk.clone()).unwrap().run().unwrap();
                assert_eq!(found(&raw(disk.as_ref()), &w.gone), 0, "{case}: a rerun finishes");
                let engine = open(disk, options());
                reads_hold(&engine, &w, &case);
            }
        }
    }
}

#[test]
fn a_failed_purge_is_typed_and_a_rerun_finishes() {
    // Rename, then a failed flush: of `PURGE`, and of the first segment swap.
    for case in ["no room", "PURGE dir sync", "segment dir sync", "segment write"] {
        let io = Arc::new(HookIo::sim(32));
        let engine = open(io.clone(), options());
        let w = written(&engine);
        engine.checkpoint().unwrap();
        drop(engine);
        let purge = plan(io.clone()).unwrap();
        let renamed = |op: &Op<'_>, to: &str| matches!(op, Op::Rename(_, path) if path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(to)));
        match case {
            "no room" => {
                let used = io.inner.total_bytes(Path::new("db")).unwrap()
                    - io.inner.available_bytes(Path::new("db")).unwrap();
                // A floor of 1 GiB and less than 1 segment above it.
                io.inner.set_capacity(used + (1 << 30) + 1000).unwrap();
            }
            "segment write" => io.fail_once(std::io::ErrorKind::StorageFull, |op| {
                matches!(op, Op::Write(..)) && op.name() == "purge.tmp"
            }),
            _ => {
                let to = if case == "PURGE dir sync" { "PURGE" } else { "seg-" };
                let (disk, armed) = (io.inner.clone(), AtomicU64::new(0));
                io.add(move |op, next| {
                    if renamed(&op, to) && armed.load(Ordering::SeqCst) == 0 {
                        armed.store(1, Ordering::SeqCst);
                    } else if matches!(op, Op::SyncDir(_)) && armed.load(Ordering::SeqCst) == 1 {
                        armed.store(2, Ordering::SeqCst);
                        disk.fail_next_sync()?;
                    }
                    next()
                });
            }
        }
        let error = purge.run().unwrap_err();
        match (case, &error.kind) {
            ("no room", ErrorKind::Storage(Error::DiskFull)) => {}
            (
                "segment write",
                ErrorKind::Storage(Error::Io(std::io::ErrorKind::StorageFull, _)),
            ) => {}
            (_, ErrorKind::Storage(Error::SyncFailed(_))) if case.ends_with("dir sync") => {}
            _ => panic!("{case}: {error}"),
        }
        let status = atticdb_core::purge_status(io.as_ref(), Path::new("db"));
        match case {
            "no room" => assert_eq!(status, PurgeStatus::Never, "{case}: nothing written"),
            _ => assert_eq!(status, PurgeStatus::Running { target: w.durable, done_through: 0 }),
        }
        io.inner.set_capacity(SimDisk::DEFAULT_CAPACITY).unwrap();
        // As a crash leaves the disk, and as it is. Taken first: a clone shares the disk.
        let crash = io.inner.crash().unwrap();
        for disk in [crash, io.inner.clone()] {
            let disk = Arc::new(disk);
            let swapped = found(&raw(disk.as_ref()), &w.gone) < w.gone.len();
            let running = status_running(&disk);
            assert!(!swapped || running, "{case}: a swapped segment has PURGE running");
            let engine = open(disk.clone(), options());
            let m = engine.metrics().unwrap();
            if running {
                assert_eq!(m.replayed_records, w.durable, "{case}: no checkpoint loads");
            }
            reads_hold(&engine, &w, case);
            drop(engine);
            let rerun = plan(disk.clone()).unwrap();
            assert_eq!(rerun.summary().interrupted, running, "{case}");
            rerun.run().unwrap();
            assert_eq!(found(&raw(disk.as_ref()), &w.gone), 0, "{case}: a rerun finishes");
            let status = atticdb_core::purge_status(disk.as_ref(), Path::new("db"));
            assert_eq!(status, PurgeStatus::Done { done_through: w.durable }, "{case}");
        }
    }
}

fn status_running(disk: &SimDisk) -> bool {
    matches!(
        atticdb_core::purge_status(disk, Path::new("db")),
        PurgeStatus::Running { .. } | PurgeStatus::Unreadable(_)
    )
}

/// Forgets a purge hasn't covered, as stats report them. Known as soon as open returns.
fn unpurged(engine: &Engine) -> u64 {
    engine.metrics().unwrap().forgets_unpurged.unwrap()
}

#[test]
fn forgets_wait_until_a_purge_covers_them_and_a_cut_below_it_counts_them_again() {
    let disk = Arc::new(SimDisk::new(33));
    let engine = open(disk.clone(), options());
    let first = engine.append(&scope("s"), vec![turn(1), turn(2), turn(3)], None).unwrap();
    assert_eq!(unpurged(&engine), 0, "no forget yet");
    engine.forget("tenant", Selector::Lsns(vec![first.first_lsn]), None, None).unwrap();
    assert_eq!(unpurged(&engine), 1, "a published forget adds 1");
    drop(engine);
    let engine = open(disk.clone(), options());
    assert_eq!(unpurged(&engine), 1, "open counts it from the tape");
    drop(engine);

    // A dry run plans and writes nothing.
    let files = stored(disk.as_ref());
    let purge = plan(disk.clone()).unwrap();
    assert_eq!(purge.summary().records, 1);
    drop(purge);
    assert!(stored(disk.as_ref()) == files, "dropping a plan writes nothing");
    let done: PurgePlan = plan(disk.clone()).unwrap().run().unwrap();
    let engine = open(disk.clone(), options());
    assert_eq!(unpurged(&engine), 0, "the purge covered it");
    let second = engine.forget("tenant", Selector::Lsns(vec![first.last_lsn]), None, None);
    let second = second.unwrap();
    assert_eq!(unpurged(&engine), 1);
    drop(engine);

    // The next run erases the new forget's turn. A run with nothing to erase still finishes.
    let again = plan(disk.clone()).unwrap();
    assert_eq!((again.summary().records, again.summary().target), (1, second.lsn));
    again.run().unwrap();
    let status = atticdb_core::purge_status(disk.as_ref(), Path::new("db"));
    assert_eq!(status, PurgeStatus::Done { done_through: second.lsn });
    let nothing = plan(disk.clone()).unwrap();
    assert_eq!(nothing.summary().records, 0);
    nothing.run().unwrap();

    // A cut below `done_through` voids it, so every forget waits again, a reused LSN too.
    atticdb_tape::Tape::recover_truncate_at_with(disk.clone(), "db", done.target).unwrap();
    let engine = open(disk.clone(), options());
    let status = atticdb_core::purge_status(disk.as_ref(), Path::new("db"));
    assert_eq!(status, PurgeStatus::Done { done_through: 0 }, "voided");
    assert_eq!(unpurged(&engine), 1, "the first forget waits again");
    let reused = engine.forget("tenant", Selector::Lsns(vec![first.last_lsn]), None, None);
    assert_eq!(reused.unwrap().lsn, second.lsn, "the cut LSN is reused");
    assert_eq!(unpurged(&engine), 2);
}
