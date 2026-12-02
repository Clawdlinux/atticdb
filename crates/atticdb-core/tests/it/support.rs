use atticdb_core::{
    fact, Appended, Engine, EngineOptions, FactQuery, NewFact, NewTurn, Role, Scope, View,
};
use atticdb_tape::sim::SimClock;
use atticdb_tape::{HookIo, Io, Kind, Op, SimDisk, TapeOptions};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) fn scope(session: &str) -> Scope {
    Scope { tenant: "tenant".into(), agent: "agent".into(), session: session.into() }
}

/// A [`View`] of 1 session's turns, for every agent, and no fact.
pub(crate) struct Only(pub(crate) &'static str);

impl View for Only {
    fn key(&self, _: &str) -> bool {
        false
    }

    fn session(&self, _: &str, session: &str) -> bool {
        session == self.0
    }
}

pub(crate) fn turn(value: u64) -> NewTurn {
    NewTurn { role: Role::User, content: value.to_le_bytes().to_vec(), meta: vec![] }
}

pub(crate) fn options() -> EngineOptions {
    EngineOptions {
        tape: TapeOptions { segment_size: 64 * 1024, ..TapeOptions::default() },
        checkpoint_interval: Duration::from_secs(3600),
        checkpoint_bytes: u64::MAX,
        ..EngineOptions::default()
    }
}

#[track_caller]
pub(crate) fn open(io: Arc<dyn Io>, opts: EngineOptions) -> Engine {
    Engine::open_with(io, Arc::new(SimClock::default()), "db", opts).unwrap()
}

/// Asserts a retry returned the original receipt and reported that it wrote nothing.
#[track_caller]
pub(crate) fn assert_deduplicated(original: &Appended, retried: Appended, case: &str) {
    assert!(retried.deduplicated, "{case}: a retry must report deduplicated");
    assert!(!original.deduplicated, "{case}: the original must be a fresh commit");
    assert_eq!(Appended { deduplicated: false, ..retried }, *original, "{case}");
}

/// Logs every later write as (thread name, file name).
pub(crate) fn writes(io: &HookIo) -> Arc<Mutex<Vec<(String, String)>>> {
    let log = Arc::new(Mutex::new(Vec::new()));
    let out = log.clone();
    io.add(move |op, next| {
        if let Op::Write(..) = op {
            let thread = std::thread::current().name().unwrap_or("unnamed").to_owned();
            out.lock().unwrap().push((thread, op.name().to_owned()));
        }
        next()
    });
    log
}

pub(crate) fn query(prefix: &str, limit: usize, max_bytes: usize) -> FactQuery {
    FactQuery { prefix: prefix.into(), after: None, limit, max_bytes }
}

pub(crate) fn new_fact(key: &str, value: u64, agent: &str) -> NewFact {
    NewFact {
        key: key.into(),
        content: value.to_le_bytes().to_vec(),
        meta: vec![],
        agent: agent.into(),
    }
}

pub(crate) fn fact() -> fact::Fact {
    fact::Fact {
        key: String::new(),
        content: vec![],
        meta: vec![],
        agent: String::new(),
        source_refs: vec![],
        idem_key: None,
        tombstone: false,
    }
}

/// Rewrites the turns and facts at `lsns` into husks in place, as `atticdb purge` leaves them:
/// same length, new frame CRCs and a new footer `records_crc`. The store must be closed.
pub(crate) fn husk(disk: &Arc<SimDisk>, lsns: &[u64]) {
    use atticdb_tape::sim::{frame, DataDir};
    let dir = DataDir::open(disk.clone(), "db", None, 1).unwrap();
    let mut husked = 0;
    for &segment in dir.segments() {
        let file = disk.open(&dir.segment_path(segment)).unwrap();
        let mut bytes = vec![0; disk.len(file).unwrap() as usize];
        assert_eq!(disk.read_at(file, 0, &mut bytes).unwrap(), bytes.len());
        let (mut at, mut records, mut changed) = (0, Vec::new(), false);
        while let Ok((mut found, len)) = frame::decode(&bytes[at..], segment, at as u64) {
            if found.header.kind == Kind::Footer {
                let crcs: Vec<u8> =
                    records.iter().flat_map(|&r: &usize| bytes[r..r + 4].to_vec()).collect();
                let mut footer = frame::Footer::decode(&found.payload).unwrap();
                footer.records_crc = atticdb_tape::crc32c(&crcs);
                found.payload = footer.encode().to_vec();
                bytes[at..at + len]
                    .copy_from_slice(&frame::encode(&found, segment, at as u64).unwrap());
                records.clear();
            } else {
                if lsns.contains(&found.header.lsn) {
                    found.payload = match found.header.kind {
                        Kind::Turn => atticdb_core::turn::husk(&found.payload),
                        Kind::Fact => fact::husk(&found.payload),
                        kind => panic!("LSN {} is a {kind:?}", found.header.lsn),
                    }
                    .unwrap();
                    let encoded = frame::encode(&found, segment, at as u64).unwrap();
                    assert_eq!(encoded.len(), len, "a husk keeps the frame's length");
                    bytes[at..at + len].copy_from_slice(&encoded);
                    (changed, husked) = (true, husked + 1);
                }
                records.push(at);
            }
            at += len;
        }
        if changed {
            disk.write_at(file, 0, &bytes).unwrap();
            disk.sync_data(file).unwrap();
        }
        disk.close(file).unwrap();
    }
    assert_eq!(husked, lsns.len(), "every LSN is a turn or a fact");
}

/// Runs `atticdb purge` on the closed store at `db`, as planned.
#[track_caller]
pub(crate) fn purge(io: Arc<dyn Io>) -> atticdb_core::PurgePlan {
    let clock = Arc::new(SimClock::default());
    atticdb_core::Purge::plan(io, clock, "db", options()).unwrap().run().unwrap()
}

/// A `PURGE` file as the core README lays it out. `mark` is the header of the record at
/// `done_through`: kind, txn, commit time and tenant.
pub(crate) fn purge_file(running: bool, target: u64, done_through: u64, mark: [u64; 4]) -> Vec<u8> {
    let mut bytes = b"ATTICPRG".to_vec();
    bytes.extend_from_slice(&1u32.to_le_bytes());
    for value in [u64::from(running), target, done_through].into_iter().chain(mark) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let crc = atticdb_tape::crc32c(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    bytes
}

/// Installs `bytes` as the closed store's `PURGE`.
pub(crate) fn install_purge(disk: &Arc<SimDisk>, bytes: &[u8]) {
    atticdb_tape::sim::atomic_install(disk.clone(), std::path::Path::new("db"), "PURGE", bytes)
        .unwrap();
}

/// The header of the record at `lsn` of a closed store, as `PURGE` keeps it.
pub(crate) fn mark(disk: &Arc<SimDisk>, lsn: u64) -> [u64; 4] {
    let clock = Arc::new(SimClock::default());
    let (tape, _) = atticdb_tape::Tape::open(disk.clone(), clock, "db", options().tape).unwrap();
    let header = tape.read(lsn).unwrap().unwrap().header;
    [header.kind as u64, header.txn, header.commit_time_ns, u64::from(header.tenant_id)]
}

/// Waits until the word index covers every durable record or stopped growing.
pub(crate) fn indexed(engine: &Engine) {
    let started = std::time::Instant::now();
    loop {
        let m = engine.metrics().unwrap();
        if m.search_index_lsn == m.durable_lsn || m.search_index_stopped.is_some() {
            return;
        }
        assert!(started.elapsed().as_secs() < 20, "the index never caught up: {m:?}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

mod fs {
    const ROOT: &str = env!("CARGO_TARGET_TMPDIR");
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/support.rs"));
}
pub(crate) use fs::TestDir;

/// A model for hybrid search tests, with no download. Words in the same group share 1
/// dimension, so "database" and "postgres" match by meaning. Other words hash into the rest.
/// It counts its calls, and [`TestEmbedder::hold`] can stop the next one.
#[cfg(feature = "semantic")]
#[derive(Debug)]
pub(crate) struct TestEmbedder {
    pub(crate) id: String,
    pub(crate) calls: std::sync::atomic::AtomicU64,
    /// 0 runs calls, 1 holds the next one, 2 is holding one.
    gate: Mutex<u8>,
    turn: std::sync::Condvar,
}

#[cfg(feature = "semantic")]
impl TestEmbedder {
    const GROUPS: [&[&str]; 3] =
        [&["database", "postgres", "sqlite"], &["deploy", "release", "ship"], &["cat", "kitten"]];

    pub(crate) fn new(id: &str) -> Arc<Self> {
        let calls = std::sync::atomic::AtomicU64::new(0);
        Arc::new(Self { id: id.into(), calls, gate: Mutex::new(0), turn: Default::default() })
    }

    /// Makes the next call wait inside the model until [`TestEmbedder::release`].
    pub(crate) fn hold(&self) {
        *self.gate.lock().unwrap() = 1;
    }

    /// Waits until a call is held.
    pub(crate) fn held(&self) {
        let gate = self.gate.lock().unwrap();
        drop(self.turn.wait_while(gate, |gate| *gate != 2).unwrap());
    }

    pub(crate) fn release(&self) {
        *self.gate.lock().unwrap() = 0;
        self.turn.notify_all();
    }

    pub(crate) fn calls(&self) -> u64 {
        self.calls.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(feature = "semantic")]
impl atticdb_core::Embedder for TestEmbedder {
    fn id(&self) -> &str {
        &self.id
    }

    fn dim(&self) -> usize {
        16
    }

    fn embed(&self, text: &str) -> Vec<f32> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut gate = self.gate.lock().unwrap();
        if *gate == 1 {
            *gate = 2;
            self.turn.notify_all();
            gate = self.turn.wait_while(gate, |gate| *gate == 2).unwrap();
        }
        drop(gate);
        let mut vector = vec![0.0; 16];
        let lower = text.to_lowercase();
        for word in lower.split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() >= 3) {
            let group = Self::GROUPS.iter().position(|group| group.contains(&word));
            let dim =
                group.unwrap_or_else(|| 3 + word.bytes().map(usize::from).sum::<usize>() % 13);
            vector[dim] += if group.is_some() { 4.0 } else { 1.0 };
        }
        vector
    }
}
