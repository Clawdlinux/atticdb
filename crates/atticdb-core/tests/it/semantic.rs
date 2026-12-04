//! Hybrid search and its vector index (D121), with an offline test model.

use crate::support::{indexed, mark, open, options, purge, scope, writes, Only, TestEmbedder};
use atticdb_core::{
    forget::Selector, Engine, EngineOptions, ErrorKind, Everything, Hit, NewFact, NewTurn, Role,
    SearchOrder, SearchQuery, View,
};
use atticdb_tape::sim::SimClock;
use atticdb_tape::{HookIo, Io, Op, SimDisk};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

fn say(engine: &Engine, session: &str, text: &str) {
    let turn = NewTurn { role: Role::User, content: text.into(), meta: vec![] };
    engine.append(&scope(session), vec![turn], None).unwrap();
}

fn with_model(model: &Arc<TestEmbedder>) -> EngineOptions {
    EngineOptions { embedder: Some(model.clone()), ..options() }
}

fn search(engine: &Engine, words: &str, order: SearchOrder) -> Vec<String> {
    search_in(engine, words, order, &Everything)
}

/// [`search`] over only what `view` sees.
fn search_in(engine: &Engine, words: &str, order: SearchOrder, view: &dyn View) -> Vec<String> {
    let query = SearchQuery {
        query: words.into(),
        before: None,
        limit: 10,
        max_bytes: 1 << 20,
        visits: 1 << 20,
        order,
        kind: None,
    };
    let page = engine.search_in("tenant", query, view).unwrap();
    assert_eq!(page.next, None, "{words}: ranked results have no next page");
    page.hits
        .into_iter()
        .map(|hit| match hit {
            Hit::Turn { turn, .. } => String::from_utf8_lossy(&turn.content).into_owned(),
            Hit::Fact(fact) => format!("{}={}", fact.key, String::from_utf8_lossy(&fact.content)),
        })
        .collect()
}

/// Waits until the vector index covers every durable record.
fn embedded(engine: &Engine) {
    let started = std::time::Instant::now();
    loop {
        let m = engine.metrics().unwrap();
        if m.vector_index_lsn == m.durable_lsn {
            return;
        }
        assert!(started.elapsed().as_secs() < 20, "the vector index never caught up: {m:?}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

const DECISION: &str = "We picked Postgres for the main store";

#[test]
fn hybrid_search_finds_notes_by_meaning_and_keeps_exact_lookups() {
    let model = TestEmbedder::new("test-1");
    let engine = open(Arc::new(SimDisk::new(80)), with_model(&model));
    for text in
        [DECISION, "the kitten slept all day", "lunch was fine", "fixed FIN-88 in the parser"]
    {
        say(&engine, "s1", text);
    }
    say(&engine, "s2", "we ship the release on friday");
    let fact = NewFact {
        key: "build.runner".into(),
        content: "make test".into(),
        meta: vec![],
        agent: "a".into(),
    };
    engine.fact_put("tenant", fact, None, None).unwrap();
    embedded(&engine);
    let m = engine.metrics().unwrap();
    assert_eq!((m.vector_index_records, m.vector_index_stopped), (6, None));
    assert_eq!(m.vector_index_rebuilt.as_deref(), Some("no index file"), "a new store");

    // No rare word is shared: "we" is under 3 chars, so words alone find nothing.
    let question = "what did we decide about the database";
    assert!(!search(&engine, question, SearchOrder::Relevance).contains(&DECISION.to_owned()));
    // The best turn. A ranked page puts the fact first (D131), and hybrid can find it by vector.
    let first_turn = |words: &str| {
        let hits = search(&engine, words, SearchOrder::Hybrid);
        hits.into_iter().find(|hit| !hit.starts_with("build.runner=")).unwrap()
    };
    assert_eq!(first_turn(question), DECISION);
    assert_eq!(first_turn("when do we deploy"), "we ship the release on friday");
    // A ticket id ranks first in both lists. Word-only order still exists for exact lookups.
    assert_eq!(first_turn("FIN-88"), "fixed FIN-88 in the parser");
    assert_eq!(search(&engine, "FIN-88", SearchOrder::Relevance)[0], "fixed FIN-88 in the parser");
    assert_eq!(search(&engine, "runner", SearchOrder::Hybrid)[0], "build.runner=make test");
    // 3 hybrid searches from `first_turn` and 1 more. With fewer than 100 vectors every row
    // survives the integer pass, so each search rescores all 6.
    let m = engine.metrics().unwrap();
    assert_eq!((m.vector_index_searches, m.vector_index_rows_rescored), (4, 4 * 6));
    assert!(["avx2", "portable"].contains(&m.vector_index_dot_kernel));

    // A forget resets the index. The rebuild leaves the hidden turn out.
    let s1 = Selector::Session { agent: "agent".into(), session: "s1".into() };
    engine.forget("tenant", s1, None, None).unwrap();
    assert!(!search(&engine, question, SearchOrder::Hybrid).contains(&DECISION.to_owned()));
    embedded(&engine);
    assert_eq!(engine.metrics().unwrap().vector_index_records, 2, "the s2 turn and the fact");
    assert!(!search(&engine, question, SearchOrder::Hybrid).contains(&DECISION.to_owned()));

    // Without a model, hybrid order is refused and nothing is embedded.
    let plain = open(Arc::new(SimDisk::new(81)), options());
    say(&plain, "s1", DECISION);
    let query = SearchQuery {
        query: question.into(),
        before: None,
        limit: 10,
        max_bytes: 1 << 20,
        visits: 1 << 20,
        order: SearchOrder::Hybrid,
        kind: None,
    };
    let error = plain.search("tenant", query).unwrap_err();
    assert!(matches!(error.kind, ErrorKind::InvalidInput), "{error:?}");
    assert!(!plain.semantic() && engine.semantic());
    let m = plain.metrics().unwrap();
    assert_eq!((m.vector_index_lsn, m.vector_index_stopped.as_deref()), (0, Some("off")));
}

/// Hybrid order fuses only what the view sees. Hidden records weigh no word and take no rank
/// in either list, so the order of 2 visible hits says nothing about them.
#[test]
fn semantic_hybrid_ranks_only_what_the_view_sees() {
    let model = TestEmbedder::new("test-1");
    let engine = open(Arc::new(SimDisk::new(87)), with_model(&model));
    for _ in 0..3 {
        say(&engine, "secret", "acquisition");
    }
    say(&engine, "mine", "zebra");
    say(&engine, "mine", "acquisition merger");
    embedded(&engine);
    // The word index gives each word's weight. Wait for it too.
    indexed(&engine);
    let view = Only("mine");
    // Each list ranks both hits, 1 first in each, so they tie. Ties go newest first.
    let want = ["acquisition merger", "zebra"];
    let probe = search_in(&engine, "zebra acquisition", SearchOrder::Hybrid, &view);
    assert_eq!(probe, want, "the probed word is in hidden records");
    assert_eq!(search_in(&engine, "zebra merger", SearchOrder::Hybrid, &view), want);
    let owner = search(&engine, "zebra acquisition", SearchOrder::Hybrid);
    assert_eq!(owner.len(), 5, "the owner sees the hidden records: {owner:?}");
}

/// A husk takes no rank for a scoped view, even when a saved vector file still holds its
/// vector: the word index keeps no owner for a record without text, and the walk never reads
/// its text. Husked without a forget, the strictest case.
#[test]
fn semantic_hybrid_skips_husks_for_a_view() {
    let model = TestEmbedder::new("test-1");
    let disk = Arc::new(SimDisk::new(90));
    let engine = open(disk.clone(), with_model(&model));
    let at = |engine: &Engine, session: &str, text: &str| {
        let turn = NewTurn { role: Role::User, content: text.into(), meta: vec![] };
        engine.append(&scope(session), vec![turn], None).unwrap().first_lsn
    };
    let mut husked = vec![at(&engine, "secret", "acquisition")];
    say(&engine, "secret", "acquisition");
    husked.push(at(&engine, "mine", "acquisition deal"));
    say(&engine, "mine", "zebra");
    say(&engine, "mine", "acquisition merger");
    embedded(&engine);
    drop(engine);
    crate::support::husk(&disk, &husked);
    let engine = open(disk.clone(), with_model(&model));
    embedded(&engine);
    indexed(&engine);
    let m = engine.metrics().unwrap();
    let loaded = (m.vector_index_rebuilt, m.vector_index_records);
    assert_eq!(loaded, (None, 5), "the saved file loads with the husks' vectors");
    let view = Only("mine");
    let want = ["acquisition merger", "zebra"];
    let probe = search_in(&engine, "zebra acquisition", SearchOrder::Hybrid, &view);
    assert_eq!(probe, want, "no husk weighs a word or takes a vector rank");
    assert_eq!(search_in(&engine, "zebra merger", SearchOrder::Hybrid, &view), want);
    let owner = search(&engine, "acquisition deal", SearchOrder::Hybrid);
    assert!(!owner.iter().any(|hit| hit.contains("deal")), "a husk never shows: {owner:?}");
}

fn read_file(io: &dyn Io, path: &Path) -> Vec<u8> {
    let file = io.open(path).unwrap();
    let mut bytes = vec![0; io.len(file).unwrap() as usize];
    assert_eq!(io.read_at(file, 0, &mut bytes).unwrap(), bytes.len());
    io.close(file).unwrap();
    bytes
}

fn write_file(io: &dyn Io, path: &Path, bytes: &[u8]) {
    if io.exists(path).unwrap() {
        io.remove(path).unwrap();
    }
    let file = io.create(path).unwrap();
    io.write_at(file, 0, bytes).unwrap();
    io.close(file).unwrap();
}

/// What happens to `VECTORS` between 2 opens.
#[derive(Clone, Copy, Debug)]
enum Damage {
    None,
    Deleted,
    Corrupted,
    OtherModel,
    /// Replaced by the file of a store whose tape is longer.
    AheadOfTape,
    /// Replaced by the file of a store with as many records, written at other times.
    OtherTape,
    /// Cut short, as a torn write leaves it.
    Torn(Cut),
}

/// Where a torn `VECTORS` file ends.
#[derive(Clone, Copy, Debug)]
enum Cut {
    /// Inside the magic number.
    Header,
    /// Inside the last row, before the CRC.
    Rows,
    /// 1 byte short.
    Crc,
}

const NOTES: [&str; 3] = [DECISION, "lunch was fine", "the kitten slept"];
const LATER: &str = "the sqlite file grew";
const QUERIES: [&str; 4] =
    ["database", "what did we decide about the database", "kitten", "lunch was fine"];

/// Hybrid results for [`QUERIES`] from a store built fresh with [`NOTES`] then `later`.
fn fresh_build(io: &Arc<dyn Io>, model: &Arc<TestEmbedder>, later: &[&str]) -> Vec<Vec<String>> {
    let clock = Arc::new(SimClock::new(7));
    let engine = Engine::open_with(io.clone(), clock, "fresh", with_model(model)).unwrap();
    for text in NOTES {
        say(&engine, "s1", text);
    }
    for text in later {
        say(&engine, "s2", text);
    }
    embedded(&engine);
    QUERIES.iter().map(|query| search(&engine, query, SearchOrder::Hybrid)).collect()
}

/// Saves the index of a store holding [`NOTES`], damages `VECTORS` and opens the store again.
/// `rebuilt` is why that open must rebuild, or None when the file must load. Either way the
/// index catches up a new turn, and hybrid search then equals a fresh build's.
fn reopen_after(damage: Damage, rebuilt: Option<&str>) {
    let case = format!("{damage:?}");
    let disk = Arc::new(SimDisk::new(82));
    let io: Arc<dyn Io> = disk.clone();
    let model = TestEmbedder::new("test-1");
    let engine = open(io.clone(), with_model(&model));
    for text in NOTES {
        say(&engine, "s1", text);
    }
    embedded(&engine);
    let written = engine.metrics().unwrap().durable_lsn;
    // Drop saves the index. The tape is never touched by it.
    drop(engine);
    let file = Path::new("db").join("VECTORS");
    let saved = read_file(io.as_ref(), &file);
    let other = |clock: u64, turns: usize| {
        let clock = Arc::new(SimClock::new(clock));
        let engine = Engine::open_with(io.clone(), clock, "other", with_model(&model)).unwrap();
        for turn in 0..turns {
            say(&engine, "s1", &format!("note {turn}"));
        }
        embedded(&engine);
        drop(engine);
        read_file(io.as_ref(), &Path::new("other").join("VECTORS"))
    };
    match damage {
        Damage::None | Damage::OtherModel => {}
        Damage::Deleted => io.remove(&file).unwrap(),
        Damage::Corrupted => {
            let mut bytes = saved.clone();
            let middle = bytes.len() / 2;
            bytes[middle] ^= 0x10;
            write_file(io.as_ref(), &file, &bytes);
        }
        Damage::AheadOfTape => write_file(io.as_ref(), &file, &other(0, 5)),
        Damage::OtherTape => write_file(io.as_ref(), &file, &other(1 << 40, 3)),
        Damage::Torn(cut) => {
            // Magic 8, version 4, dim 4, name length 2, the name, LSN 8, mark 22. Then rows
            // of LSN 8, scale 4 and 16 codes, and a 4-byte CRC.
            let (header, row) = (48 + "test-1".len(), 8 + 4 + 16);
            let at = match cut {
                Cut::Header => 4,
                Cut::Rows => saved.len() - 4 - row / 2,
                Cut::Crc => saved.len() - 1,
            };
            if matches!(cut, Cut::Rows) {
                assert!(header + row < at, "{case}: the cut is past the header and a row");
            }
            write_file(io.as_ref(), &file, &saved[..at]);
        }
    }
    let model =
        TestEmbedder::new(if matches!(damage, Damage::OtherModel) { "test-2" } else { "test-1" });
    let engine = open(io.clone(), with_model(&model));
    embedded(&engine);
    let m = engine.metrics().unwrap();
    assert_eq!(m.durable_lsn, written, "{case}: the tape is unchanged");
    assert_eq!(m.vector_index_rebuilt.as_deref(), rebuilt, "{case}");
    assert_eq!(m.vector_index_records, 3, "{case}");
    let embeds = if rebuilt.is_some() { 3 } else { 0 };
    assert_eq!(model.calls(), embeds, "{case}: a loaded index embeds nothing again");

    // New writes are caught up from the index's LSN.
    say(&engine, "s2", LATER);
    embedded(&engine);
    let m = engine.metrics().unwrap();
    assert_eq!((m.vector_index_lsn, m.vector_index_records), (m.durable_lsn, 4), "{case}");
    assert_eq!(model.calls(), embeds + 1, "{case}: only the new turn");
    let found = search(&engine, "database", SearchOrder::Hybrid);
    assert_eq!(found[..2], [LATER, DECISION], "{case}");
    let got: Vec<_> =
        QUERIES.iter().map(|query| search(&engine, query, SearchOrder::Hybrid)).collect();
    assert_eq!(got, fresh_build(&io, &model, &[LATER]), "{case}: search equals a fresh build's");
    drop(engine);
    assert_ne!(read_file(io.as_ref(), &file), saved, "{case}: the new turn was saved");
    assert!(!io.exists(&Path::new("db").join("VECTORS.next")).unwrap(), "{case}");
}

#[test]
fn the_vector_index_reloads_or_rebuilds_and_catches_up() {
    reopen_after(Damage::None, None);
    reopen_after(Damage::Deleted, Some("no index file"));
    reopen_after(Damage::Corrupted, Some("corrupt index file"));
}

#[test]
fn a_vectors_file_ahead_of_the_tape_rebuilds() {
    reopen_after(Damage::AheadOfTape, Some("index ahead of the tape"));
}

#[test]
fn a_vectors_file_with_a_mismatched_mark_rebuilds() {
    reopen_after(Damage::OtherTape, Some("index from another tape"));
}

#[test]
fn a_vectors_file_for_another_model_rebuilds() {
    reopen_after(Damage::OtherModel, Some("another model"));
}

#[test]
fn a_torn_vectors_file_rebuilds() {
    for cut in [Cut::Header, Cut::Rows, Cut::Crc] {
        reopen_after(Damage::Torn(cut), Some("corrupt index file"));
    }
}

/// A file saved before the last writes, as a crash before the next save leaves it, loads as
/// is. Only the records after it are embedded.
#[test]
fn a_vectors_file_behind_the_tape_loads_and_catches_up() {
    let io: Arc<dyn Io> = Arc::new(SimDisk::new(84));
    let model = TestEmbedder::new("test-1");
    let engine = open(io.clone(), with_model(&model));
    for text in NOTES {
        say(&engine, "s1", text);
    }
    embedded(&engine);
    drop(engine);
    let file = Path::new("db").join("VECTORS");
    let old = read_file(io.as_ref(), &file);
    let engine = open(io.clone(), with_model(&model));
    say(&engine, "s2", LATER);
    say(&engine, "s2", "the cat sat");
    embedded(&engine);
    let durable = engine.metrics().unwrap().durable_lsn;
    drop(engine);
    write_file(io.as_ref(), &file, &old);

    let model = TestEmbedder::new("test-1");
    let engine = open(io.clone(), with_model(&model));
    embedded(&engine);
    let m = engine.metrics().unwrap();
    assert_eq!(m.vector_index_rebuilt, None, "the older file loads");
    assert_eq!((m.durable_lsn, m.vector_index_lsn, m.vector_index_records), (durable, durable, 5));
    assert_eq!(model.calls(), 2, "only the 2 records after the file are embedded");
    let got: Vec<_> =
        QUERIES.iter().map(|query| search(&engine, query, SearchOrder::Hybrid)).collect();
    let fresh = TestEmbedder::new("test-1");
    assert_eq!(got, fresh_build(&io, &fresh, &[LATER, "the cat sat"]), "equal to a fresh build");
}

#[test]
fn vector_saves_stay_off_the_write_path_and_may_fail() {
    let hook = Arc::new(HookIo::sim(83));
    let log = writes(&hook);
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fail = failing.clone();
    hook.add(move |op, next| match op {
        Op::SyncData(_) if op.name() == "VECTORS.next" && fail.load(Ordering::Relaxed) => {
            Err(atticdb_tape::Error::Io(std::io::ErrorKind::Other, "sync failed".into()))
        }
        _ => next(),
    });
    let io: Arc<dyn Io> = hook.clone();
    let model = TestEmbedder::new("test-1");
    let engine = open(io.clone(), with_model(&model));
    say(&engine, "s1", DECISION);
    say(&engine, "s1", "lunch was fine");
    embedded(&engine);
    assert_eq!(search(&engine, "database", SearchOrder::Hybrid)[0], DECISION);
    // The save at drop fails. Writes and search never saw it.
    drop(engine);
    assert!(!io.exists(&Path::new("db").join("VECTORS")).unwrap());
    failing.store(false, Ordering::Relaxed);
    let engine = open(io.clone(), with_model(&model));
    embedded(&engine);
    let m = engine.metrics().unwrap();
    assert_eq!(m.vector_index_rebuilt.as_deref(), Some("no index file"));
    assert_eq!((m.vector_index_records, m.vector_index_stopped), (2, None));
    say(&engine, "s1", "the kitten slept");
    embedded(&engine);
    drop(engine);
    assert!(io.exists(&Path::new("db").join("VECTORS")).unwrap());
    let log = log.lock().unwrap();
    let vectors: Vec<_> = log.iter().filter(|(_, file)| file.starts_with("VECTORS")).collect();
    assert!(!vectors.is_empty(), "both saves wrote: {log:?}");
    for (thread, file) in vectors {
        assert_eq!((thread.as_str(), file.as_str()), ("atticdb-vectors", "VECTORS.next"));
    }
}

/// Waits up to 20 s for `done`.
#[track_caller]
fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let started = std::time::Instant::now();
    while !done() {
        assert!(started.elapsed().as_secs() < 20, "never: {what}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A forget the builder hasn't reached when the engine drops still keeps its vectors off
/// disk. The drop must not save an index that holds them.
#[test]
fn a_forget_just_before_shutdown_leaves_no_vectors_on_disk() {
    let io: Arc<dyn Io> = Arc::new(SimDisk::new(84));
    let file = Path::new("db").join("VECTORS");
    let model = TestEmbedder::new("test-1");
    let engine = open(io.clone(), with_model(&model));
    say(&engine, "s1", DECISION);
    embedded(&engine);
    // The builder reads the next turn, then waits inside the model while the forget lands.
    model.hold();
    say(&engine, "s1", "lunch was fine");
    model.held();
    let s1 = Selector::Session { agent: "agent".into(), session: "s1".into() };
    engine.forget("tenant", s1, None, None).unwrap();
    let dropping = std::thread::spawn(move || drop(engine));
    // Let the drop raise the stop flag before the builder goes on.
    std::thread::sleep(std::time::Duration::from_millis(200));
    model.release();
    dropping.join().unwrap();
    assert!(!io.exists(&file).unwrap(), "the drop saved vectors of forgotten turns");
}

/// An index stopped by its budget keeps no file, and still drops its vectors on a forget.
#[test]
fn a_stopped_index_keeps_no_file_and_still_follows_forgets() {
    let io: Arc<dyn Io> = Arc::new(SimDisk::new(85));
    let file = Path::new("db").join("VECTORS");
    let model = TestEmbedder::new("test-1");
    let engine = open(io.clone(), with_model(&model));
    for text in [DECISION, "lunch was fine", "the kitten slept"] {
        say(&engine, "s1", text);
    }
    embedded(&engine);
    drop(engine);
    assert!(io.exists(&file).unwrap(), "the drop saved the index");
    // 16 dimensions and 16 bytes of overhead per vector: the 3 loaded fill the budget.
    let opts = EngineOptions { vector_index_bytes: 3 * 32, ..with_model(&model) };
    let engine = open(io.clone(), opts);
    say(&engine, "s2", "we ship the release on friday");
    eventually("the budget stops the index", || {
        engine.metrics().unwrap().vector_index_stopped.is_some_and(|why| why.contains("budget"))
    });
    eventually("the stopped index deletes its file", || !io.exists(&file).unwrap());
    assert_eq!(engine.metrics().unwrap().vector_index_records, 3);
    let s1 = Selector::Session { agent: "agent".into(), session: "s1".into() };
    engine.forget("tenant", s1, None, None).unwrap();
    eventually("the forget clears the vectors", || {
        engine.metrics().unwrap().vector_index_records == 0
    });
    assert!(!search(&engine, "database", SearchOrder::Hybrid).contains(&DECISION.to_owned()));
    drop(engine);
    assert!(!io.exists(&file).unwrap(), "a stopped index is never saved");
}

/// A save the builder starts before a forget lands must not publish the vectors it hides.
#[test]
fn a_due_save_never_publishes_vectors_a_new_forget_hides() {
    use std::sync::{Condvar, Mutex};
    let hook = Arc::new(HookIo::sim(87));
    // 0 passes, 1 holds the next VECTORS.next sync, 2 is holding it, 3 has let it go.
    let gate = Arc::new((Mutex::new(0u8), Condvar::new()));
    // What the held save did next with VECTORS.next: renamed it over VECTORS, or removed it.
    let outcome = Arc::new(Mutex::new(None));
    let (held, seen) = (gate.clone(), outcome.clone());
    hook.add(move |op, next| {
        let builder = std::thread::current().name() == Some("atticdb-vectors");
        if !builder || op.name() != "VECTORS.next" {
            return next();
        }
        let (state, turn) = &*held;
        let mut state = state.lock().unwrap();
        match op {
            Op::SyncData(_) if *state == 1 => {
                *state = 2;
                turn.notify_all();
                state = turn.wait_while(state, |state| *state == 2).unwrap();
            }
            Op::Rename(..) | Op::Remove(_) if *state == 3 => {
                let mut seen = seen.lock().unwrap();
                seen.get_or_insert(if matches!(op, Op::Rename(..)) {
                    "renamed"
                } else {
                    "removed"
                });
            }
            _ => {}
        }
        drop(state);
        next()
    });
    let io: Arc<dyn Io> = hook.clone();
    let model = TestEmbedder::new("test-1");
    let engine = open(io.clone(), with_model(&model));
    say(&engine, "s1", DECISION);
    // The first save is due after 4,096 records. It waits at its sync.
    *gate.0.lock().unwrap() = 1;
    for batch in 0..9 {
        let turns = (0..500)
            .map(|n| NewTurn {
                role: Role::User,
                content: format!("note {batch} {n}").into(),
                meta: vec![],
            })
            .collect();
        engine.append(&scope("s2"), turns, None).unwrap();
    }
    drop(gate.1.wait_while(gate.0.lock().unwrap(), |state| *state != 2).unwrap());
    let s1 = Selector::Session { agent: "agent".into(), session: "s1".into() };
    engine.forget("tenant", s1, None, None).unwrap();
    *gate.0.lock().unwrap() = 3;
    gate.1.notify_all();
    eventually("the index drops the forgotten turn", || {
        let m = engine.metrics().unwrap();
        m.vector_index_lsn == m.durable_lsn && m.vector_index_records == 4500
    });
    let outcome = *outcome.lock().unwrap();
    assert_eq!(outcome, Some("removed"), "the save begun before the forget");
    drop(engine);
    // What the drop saved holds the s2 turns only.
    let engine = open(io, with_model(&model));
    embedded(&engine);
    let m = engine.metrics().unwrap();
    assert_eq!((m.vector_index_rebuilt, m.vector_index_records), (None, 4500));
}

/// A saved index older than a forget, left when no model could delete it, is never loaded.
#[test]
fn a_saved_index_older_than_a_forget_is_rebuilt() {
    let hook = Arc::new(HookIo::sim(88));
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail = failing.clone();
    hook.add(move |op, next| match op {
        Op::Remove(_) if op.name() == "VECTORS" && fail.load(Ordering::SeqCst) => {
            Err(atticdb_tape::Error::Io(std::io::ErrorKind::Other, "remove failed".into()))
        }
        _ => next(),
    });
    let io: Arc<dyn Io> = hook.clone();
    let file = Path::new("db").join("VECTORS");
    let model = TestEmbedder::new("test-1");
    let engine = open(io.clone(), with_model(&model));
    say(&engine, "s1", DECISION);
    say(&engine, "s2", "lunch was fine");
    embedded(&engine);
    drop(engine);
    // A store without a model can't delete the file, at open or after the forget.
    failing.store(true, Ordering::SeqCst);
    let engine = open(io.clone(), options());
    let s1 = Selector::Session { agent: "agent".into(), session: "s1".into() };
    engine.forget("tenant", s1, None, None).unwrap();
    drop(engine);
    assert!(io.exists(&file).unwrap(), "the deletes failed");
    failing.store(false, Ordering::SeqCst);
    let engine = open(io.clone(), with_model(&model));
    embedded(&engine);
    let m = engine.metrics().unwrap();
    assert_eq!(m.vector_index_rebuilt.as_deref(), Some("a forget after the index"));
    assert_eq!(m.vector_index_records, 1, "only the s2 turn");
    assert!(!io.exists(&file).unwrap(), "the rejected file is deleted");
}

/// A maintenance open, as `atticdb purge` takes, starts no model and keeps a current index
/// file, so the next server start re-embeds nothing. A file older than a forget goes.
#[test]
fn a_maintenance_open_keeps_a_current_vector_index() {
    let disk = Arc::new(SimDisk::new(89));
    let io: Arc<dyn Io> = disk.clone();
    let (file, next) = (Path::new("db/VECTORS"), Path::new("db/VECTORS.next"));
    let read = |path: &Path| {
        let handle = io.open(path).unwrap();
        let mut bytes = vec![0; io.len(handle).unwrap() as usize];
        assert_eq!(io.read_at(handle, 0, &mut bytes).unwrap(), bytes.len());
        io.close(handle).unwrap();
        bytes
    };
    let model = TestEmbedder::new("test-1");
    let maintain = || {
        let clock = Arc::new(SimClock::default());
        Engine::open_maintenance_with(io.clone(), clock, "db", with_model(&model)).unwrap()
    };
    let engine = open(io.clone(), with_model(&model));
    say(&engine, "s1", DECISION);
    say(&engine, "s2", "lunch was fine");
    let s1 = Selector::Session { agent: "agent".into(), session: "s1".into() };
    engine.forget("tenant", s1, None, None).unwrap();
    embedded(&engine);
    drop(engine);
    let (saved, calls) = (read(file), model.calls());
    let stray = io.create(next).unwrap();
    io.close(stray).unwrap();
    let engine = maintain();
    assert!(!engine.semantic(), "no model starts");
    drop(engine);
    assert_eq!(read(file), saved, "VECTORS is byte-identical");
    assert!(!io.exists(next).unwrap(), "a leftover VECTORS.next goes");
    assert_eq!(model.calls(), calls);
    let engine = open(io.clone(), with_model(&model));
    embedded(&engine);
    assert_eq!(engine.metrics().unwrap().vector_index_rebuilt, None, "the file loads");
    assert_eq!(model.calls(), calls, "and nothing is embedded again");
    drop(engine);
    // A purge keeps a current file too, with the server's model in its options.
    let clock = Arc::new(SimClock::default());
    let plan = atticdb_core::Purge::plan(io.clone(), clock, "db", with_model(&model)).unwrap();
    assert_eq!(plan.run().unwrap().records, 1, "the forgotten turn");
    assert_eq!(read(file), saved, "VECTORS is byte-identical after a purge");
    let engine = open(io.clone(), with_model(&model));
    embedded(&engine);
    assert_eq!(engine.metrics().unwrap().vector_index_rebuilt, None, "it loads");
    assert_eq!(model.calls(), calls, "the purge cost no embedding");
    let s2 = Selector::Session { agent: "agent".into(), session: "s2".into() };
    engine.forget("tenant", s2, None, None).unwrap();
    let durable = engine.metrics().unwrap().durable_lsn;
    drop(engine);
    if io.exists(file).unwrap() {
        io.remove(file).unwrap();
    }
    let handle = io.create(file).unwrap();
    io.write_at(handle, 0, &saved).unwrap();
    io.close(handle).unwrap();
    drop(maintain());
    assert!(!io.exists(file).unwrap(), "a file older than a forget is deleted");

    // A file whose header looks current but holds a vector of a record the purge husks goes:
    // its header alone would keep it. Here: the old rows, under the header of the tape's end.
    let mut crafted = saved.clone();
    let at = 8 + 4 + 4 + 2 + "test-1".len();
    let [kind, txn, time, tenant] = mark(&disk, durable);
    crafted[at..at + 8].copy_from_slice(&durable.to_le_bytes());
    assert_eq!(crafted[at + 8], 1, "the saved file has a mark");
    crafted[at + 9] = kind as u8;
    crafted[at + 10..at + 18].copy_from_slice(&txn.to_le_bytes());
    crafted[at + 18..at + 26].copy_from_slice(&time.to_le_bytes());
    crafted[at + 26..at + 30].copy_from_slice(&(tenant as u32).to_le_bytes());
    let end = crafted.len() - 4;
    let crc = atticdb_tape::crc32c(&crafted[..end]);
    crafted[end..].copy_from_slice(&crc.to_le_bytes());
    let handle = io.create(file).unwrap();
    io.write_at(handle, 0, &crafted).unwrap();
    io.close(handle).unwrap();
    drop(maintain());
    assert_eq!(read(file), crafted, "its header passes the maintenance check");
    assert_eq!(purge(io.clone()).records, 1, "the turn s2's forget hides");
    assert!(!io.exists(file).unwrap(), "a file with a purged record's vector is deleted");
}
