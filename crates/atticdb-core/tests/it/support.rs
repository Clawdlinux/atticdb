use atticdb_core::{
    fact, Appended, Engine, EngineOptions, FactQuery, NewFact, NewTurn, Role, Scope,
};
use atticdb_tape::sim::SimClock;
use atticdb_tape::{HookIo, Io, Op, TapeOptions};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) fn scope(session: &str) -> Scope {
    Scope { tenant: "tenant".into(), agent: "agent".into(), session: session.into() }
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
