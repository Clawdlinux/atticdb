use crate::checkpoint::{self, Worker};
use crate::dedup::{self, digest, DedupKey};
use crate::error::{lock, Result};
use crate::fact::Fact;
use crate::facts::{visible, Rev};
use crate::forget::Selector;
use crate::machine::{Machine, REPLY_DEDUPLICATED};
use crate::rank::Candidate;
use crate::session::{address, Key};
use crate::state::State;
use crate::turn::{decode_ref, encode, ParsedTurn};
use crate::{CompressionMode, EngineError, EngineOptions, ErrorKind, NewTurn, Role};
use atticdb_tape::{
    Clock, Committed, Digest, Durability, Frame, Header, Io, Kind, RecordInput, StdIo, SystemClock,
    Tape,
};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

/// A session's isolation boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Scope {
    /// Tenant name, at most 255 UTF-8 bytes.
    pub tenant: String,
    /// Agent identifier, at most 255 UTF-8 bytes.
    pub agent: String,
    /// Session identifier, at most 255 UTF-8 bytes.
    pub session: String,
}
/// A durable append receipt. LSNs cover turns only, excluding tenant creation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Appended {
    /// Original transaction, including on retries.
    pub txn: u64,
    /// First turn's LSN.
    pub first_lsn: u64,
    /// Last turn's LSN.
    pub last_lsn: u64,
    /// Dense session sequences, starting at 1.
    pub seqs: Vec<u64>,
    /// True when a retry key returned an earlier receipt and nothing new was written.
    pub deduplicated: bool,
}
/// A fact revision to store under a tenant-scoped key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewFact {
    /// UTF-8 key, 1 to 1024 bytes. Hierarchy is addressing only.
    pub key: String,
    /// Opaque content, at most 4 MiB.
    pub content: Vec<u8>,
    /// Opaque metadata, at most 64 KiB.
    pub meta: Vec<u8>,
    /// Attribution only, at most 255 bytes. It does not change the key.
    pub agent: String,
}
/// A durable fact write receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FactWritten {
    /// Original transaction, including on retries.
    pub txn: u64,
    /// The revision's LSN. A later conditional write passes it as `if_lsn`.
    pub lsn: u64,
    /// True when a retry key returned an earlier receipt and nothing new was written.
    pub deduplicated: bool,
}
/// A durable forget receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Forgotten {
    /// Original transaction, including on retries.
    pub txn: u64,
    /// The forget record's LSN.
    pub lsn: u64,
    /// Records at or below this LSN are hidden: `up_to_lsn` when given and lower, else `lsn`.
    pub cutoff: u64,
    /// True when a retry key returned an earlier receipt and nothing new was written.
    pub deduplicated: bool,
}
/// A fact's current value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredFact {
    /// Tenant-scoped key.
    pub key: String,
    /// The revision's LSN, usable as `if_lsn`.
    pub lsn: u64,
    /// Commit timestamp from the tape.
    pub commit_time_ns: u64,
    /// Attribution of this revision.
    pub agent: String,
    /// Opaque content.
    pub content: Vec<u8>,
    /// Opaque metadata.
    pub meta: Vec<u8>,
}
/// One revision of a fact key. A deleted revision has empty content and meta. A forgotten one
/// is a placeholder: `redacted`, its LSN, and every other field empty, false or 0. A purged
/// one is a placeholder too, with `purged` set and its tombstone bit in `deleted`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Revision {
    /// The revision's LSN.
    pub lsn: u64,
    /// Commit timestamp from the tape.
    pub commit_time_ns: u64,
    /// Attribution of this revision.
    pub agent: String,
    /// True for a tombstone.
    pub deleted: bool,
    /// Opaque content.
    pub content: Vec<u8>,
    /// Opaque metadata.
    pub meta: Vec<u8>,
    /// True when a forget hides this revision, or a purge erased it.
    pub redacted: bool,
    /// True when `atticdb purge` erased this revision's content from disk. It is hidden with or
    /// without the forget that purged it.
    pub purged: bool,
}
/// A key's revisions, newest first, at most `fact_history`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FactHistory {
    /// Whole revisions, newest first.
    pub revisions: Vec<Revision>,
    /// More may exist. Equals `next.is_some()`. From the index, it's set when older revisions
    /// exist or the budget cut the reply.
    pub truncated: bool,
    /// Pass it to `fact_history_before` for the next page. Set exactly when `truncated` is.
    pub next: Option<u64>,
}
/// A key-ordered listing of current facts under a byte prefix.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FactQuery {
    /// Byte prefix. End it with `/` for path semantics.
    pub prefix: String,
    /// Exclusive cursor: a previous page's `next`.
    pub after: Option<String>,
    /// Maximum facts per page, at least 1.
    pub limit: usize,
    /// Key, agent, content and meta bytes per page. The first fact is always returned.
    pub max_bytes: usize,
}
/// One page of current facts in key order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FactPage {
    /// Current facts. Deleted keys are skipped.
    pub facts: Vec<StoredFact>,
    /// The last key the walk finished with, returned or skipped. None once it left the prefix.
    pub next: Option<String>,
}
/// A durable turn returned in sequence order. A forgotten turn is a placeholder: `redacted`,
/// its LSN and seq, role `System`, empty content and meta, and `commit_time_ns` 0 (I5). A
/// purged turn is the same placeholder, with `purged` set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Turn {
    /// Stable tape address.
    pub lsn: u64,
    /// Dense sequence within the scope.
    pub seq: u64,
    /// Commit timestamp from the tape.
    pub commit_time_ns: u64,
    /// Speaker role.
    pub role: Role,
    /// Opaque content.
    pub content: Vec<u8>,
    /// Opaque metadata.
    pub meta: Vec<u8>,
    /// True when a forget hides this turn, or a purge erased it.
    pub redacted: bool,
    /// True when `atticdb purge` erased this turn's content from disk. It is hidden with or
    /// without the forget that purged it.
    pub purged: bool,
}
impl Turn {
    /// The placeholder of a forgotten turn, or of a purged one.
    fn redacted(lsn: u64, seq: u64, purged: bool) -> Self {
        let (role, content, meta) = (Role::System, Vec::new(), Vec::new());
        Self { lsn, seq, commit_time_ns: 0, role, content, meta, redacted: true, purged }
    }
}
impl Revision {
    /// The placeholder of a forgotten revision.
    fn redacted(lsn: u64) -> Self {
        let (agent, content, meta) = (String::new(), Vec::new(), Vec::new());
        let (deleted, purged) = (false, false);
        Self { lsn, commit_time_ns: 0, agent, deleted, content, meta, redacted: true, purged }
    }

    /// The placeholder of a purged revision. The husk keeps its tombstone bit.
    fn purged(lsn: u64, deleted: bool) -> Self {
        Self { deleted, purged: true, ..Self::redacted(lsn) }
    }
}
/// An ordered session window.
#[derive(Clone, Copy, Debug)]
pub enum WindowQuery {
    /// Return at most this many recent turns.
    Last(usize),
    /// Return from this inclusive sequence, capped by limit. Sequence 0 starts at 1.
    Since {
        /// Inclusive starting sequence.
        seq: u64,
        /// Maximum number of turns.
        limit: usize,
    },
}
/// How `search` orders and matches records.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SearchOrder {
    /// Every whitespace-separated word must match. Newest first, in pages.
    #[default]
    Newest,
    /// At least 1 query word must match. Ranked by summed IDF, then newest first. 1 page of
    /// the top hits, with no `next`. Hits come from the walked newest records, plus as many
    /// indexed ones as `visits` allows, in score order.
    Relevance,
    /// Relevance order fused with vector similarity by reciprocal rank fusion (D121). A hit
    /// needs no query word: it can match by meaning. Needs [`crate::EngineOptions::embedder`],
    /// else `InvalidInput`. Records the vector index hasn't reached yet rank by words only.
    #[cfg(feature = "semantic")]
    Hybrid,
}
/// Which records `search` returns (D131).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchKind {
    /// Current facts only.
    Fact,
    /// Turns only.
    Turn,
}

impl SearchKind {
    /// Whether a search for `kind` reads a record of tape kind `record`. None reads both.
    fn reads(kind: Option<Self>, record: Kind) -> bool {
        match kind {
            None => matches!(record, Kind::Turn | Kind::Fact),
            Some(Self::Fact) => record == Kind::Fact,
            Some(Self::Turn) => record == Kind::Turn,
        }
    }
}
/// What a reader may see. A record outside it is skipped as if it weren't there: it fills no
/// page and costs no byte budget, and no cursor names it. Calls run under the state lock, so
/// they must be quick.
pub trait View {
    /// Whether fact `key` is visible.
    fn key(&self, key: &str) -> bool;
    /// Whether the turns of `agent`'s `session` are visible.
    fn session(&self, agent: &str, session: &str) -> bool;
    /// Whether every record is visible. Ranked search then skips the work of weighing words
    /// by visible records only. Return true only when `key` and `session` always do.
    fn all(&self) -> bool {
        false
    }
}

/// A ranked page with its current facts moved above its turns (D131). The sort is stable, so
/// each kind keeps its ranked order. It only reorders the page. A fact outside it isn't pulled
/// in, so the page holds the same hits and bytes.
fn facts_first(mut hits: Vec<Hit>) -> Vec<Hit> {
    hits.sort_by_key(|hit| !matches!(hit, Hit::Fact(_)));
    hits
}

/// A [`View`] of every record.
#[derive(Clone, Copy, Debug, Default)]
pub struct Everything;

impl View for Everything {
    fn key(&self, _: &str) -> bool {
        true
    }

    fn session(&self, _: &str, _: &str) -> bool {
        true
    }

    fn all(&self) -> bool {
        true
    }
}

/// A search: every word of `query` must appear, ignoring case, in a record. In relevance
/// order, at least 1 of its query words.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SearchQuery {
    /// Words separated by whitespace. Matched as substrings, so `deploy` finds `deployment`.
    /// A plural word also matches its singular, so `keys` finds `key`. In relevance order, the
    /// query splits on every char that isn't alphanumeric. Stopwords and words under 3 chars
    /// are dropped. A whitespace-delimited token of 3 or more chars with a digit, such as
    /// `fin-88`, is also kept whole. If that leaves none, every split word is kept.
    pub query: String,
    /// Exclusive cursor: only records below this LSN. A previous page's `next`.
    pub before: Option<u64>,
    /// Maximum hits per page, at least 1.
    pub limit: usize,
    /// Content, meta and key bytes per page. The first hit is always returned.
    pub max_bytes: usize,
    /// Records to visit at most, which bounds the call's record reads. `next` resumes below
    /// them. Word index work isn't counted. It grows with the postings of the query words. In
    /// relevance order, the walk spends visits first. What is left reads the best indexed
    /// records. Walked hits always count, and there is still no `next`.
    pub visits: usize,
    /// How hits are matched and ordered.
    pub order: SearchOrder,
    /// Only this kind of record, or both when None. The other kind is skipped as it is read:
    /// it fills no page, but it still costs its visit. Newest order keeps its order and cursor.
    /// Ranked orders score both kinds, then skip. So the kept kind's order is as with None.
    pub kind: Option<SearchKind>,
}
/// One search result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Hit {
    /// A turn and the session it belongs to.
    Turn {
        /// Agent identifier.
        agent: String,
        /// Session identifier.
        session: String,
        /// The turn.
        turn: Turn,
    },
    /// A fact's current value.
    Fact(StoredFact),
}
/// 1 page of hits, in the query's order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SearchPage {
    /// Matching turns and current facts, in the query's order.
    pub hits: Vec<Hit>,
    /// Pass as `before` to continue. A page can be empty while it is set. None once the walk
    /// reached the oldest record.
    pub next: Option<u64>,
}
/// A listing of a tenant's sessions in byte order of agent, then session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionQuery {
    /// Exclusive cursor as (agent, session): a previous page's `next`.
    pub after: Option<(String, String)>,
    /// Maximum sessions per page, at least 1.
    pub limit: usize,
}
/// A session with at least 1 published turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionInfo {
    /// Agent identifier.
    pub agent: String,
    /// Session identifier.
    pub session: String,
    /// Published turns, forgotten ones included. Sequences are dense, so this is also the
    /// newest turn's sequence.
    pub turns: u64,
    /// The session forget's cutoff: its turns at or below this LSN are hidden.
    pub forgotten_up_to: Option<u64>,
}
/// One page of sessions, with totals over all of the tenant's sessions.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionPage {
    /// Sessions in byte order of agent, then session.
    pub sessions: Vec<SessionInfo>,
    /// The page's last session as (agent, session) when more follow. Pass it as `after`.
    pub next: Option<(String, String)>,
    /// The tenant's sessions with a published turn, not only this page's.
    pub total_sessions: usize,
    /// The tenant's published turns, not only this page's. Forgotten turns count.
    pub total_turns: u64,
    /// The durable LSN read right after the state lock. Counts may include a turn above it.
    pub as_of_lsn: u64,
}
/// Which records a [`RecordQuery`] returns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordKind {
    /// Turns only.
    Turn,
    /// Fact revisions only, deletes included.
    Fact,
}
/// A newest-first walk over a tenant's turns and fact revisions, each as written.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecordQuery {
    /// Exclusive cursor: only records below this LSN. A previous page's `next`.
    pub before: Option<u64>,
    /// Maximum records per page, at least 1.
    pub limit: usize,
    /// Only this kind. None returns both.
    pub kind: Option<RecordKind>,
    /// Agent, session, key, content and meta bytes per page. The first record is always
    /// returned.
    pub max_bytes: usize,
    /// Records to visit at most, which bounds the call's cost. Other tenants' records and
    /// skipped kinds count too. `next` resumes below them.
    pub visits: usize,
}
/// One record as written.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Record {
    /// A turn and the session it belongs to.
    Turn {
        /// Agent identifier.
        agent: String,
        /// Session identifier.
        session: String,
        /// The turn.
        turn: Turn,
    },
    /// A fact revision, current or not. A delete has `deleted` set and empty content and meta.
    Fact {
        /// Tenant-scoped key.
        key: String,
        /// The revision.
        revision: Revision,
    },
}
/// One page of records, newest first.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecordPage {
    /// Turns and fact revisions, newest first.
    pub records: Vec<Record>,
    /// Pass as `before` to continue. A page can be empty while it is set. None once the walk
    /// reached the oldest record.
    pub next: Option<u64>,
}
/// A session window cut by a byte budget.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Window {
    /// Whole turns in sequence order.
    pub turns: Vec<Turn>,
    /// True when the budget stopped the window before the query's own bound.
    pub truncated: bool,
    /// The durable LSN the window read at. Every turn shown is at or below it, and no turn
    /// above it shows. Pass it as `up_to_lsn` to forget only what this window saw.
    pub as_of_lsn: u64,
}
/// Where an export page starts, inclusive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExportPos {
    /// A fact key. Facts come first, in byte order of key.
    Fact {
        /// Tenant-scoped key.
        key: String,
    },
    /// A turn. Turns follow the facts, in byte order of agent, then session, each by seq.
    Turn {
        /// Agent identifier.
        agent: String,
        /// Session identifier.
        session: String,
        /// Sequence within the session. 0 starts at 1.
        seq: u64,
    },
}
/// One page of a tenant's export: facts, then every session's turns.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExportQuery {
    /// The LSN the export reads at. None pins the durable LSN, for a first page.
    pub at: Option<u64>,
    /// The entry this page starts at, inclusive. None starts at the first fact.
    pub after: Option<ExportPos>,
    /// Content and meta bytes. The page stops after the entry that passes it, so the first
    /// entry always comes.
    pub max_bytes: usize,
    /// Entries per page, at least 1.
    pub max_items: usize,
}
/// One export entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExportEntry {
    /// A fact's value at the export's LSN. Forgotten and deleted facts are left out.
    Fact(StoredFact),
    /// A turn, or a forgotten turn's placeholder.
    Turn {
        /// Agent identifier.
        agent: String,
        /// Session identifier.
        session: String,
        /// The turn.
        turn: Turn,
    },
}
/// One page of an export.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExportPage {
    /// The LSN the page read at. Pass it as `at` for every later page.
    pub at: u64,
    /// Entries in export order.
    pub entries: Vec<ExportEntry>,
    /// The entry after the last one returned. Pass it as `after`. None once the export is done.
    /// It may name an entry the next page leaves out, such as a deleted key.
    pub next: Option<ExportPos>,
}
impl ExportEntry {
    /// The entry's position, to pass as `after`.
    pub fn pos(&self) -> ExportPos {
        match self {
            Self::Fact(fact) => ExportPos::Fact { key: fact.key.clone() },
            Self::Turn { agent, session, turn } => {
                ExportPos::Turn { agent: agent.clone(), session: session.clone(), seq: turn.seq }
            }
        }
    }
}
/// Observable bounds and recovery counters.
#[derive(Clone, Debug)]
pub struct Metrics {
    /// Highest readable tape LSN.
    pub durable_lsn: u64,
    /// Tape-index resident memory, reloads and eviction counters.
    pub tape_index: atticdb_tape::LsnIndexStats,
    /// Resident session-slot capacity.
    pub hot_page_bytes: usize,
    /// Retained published retry keys.
    pub dedup_entries: usize,
    /// Smallest retained per-tenant key count.
    pub dedup_window_effective: usize,
    /// Installed checkpoint boundary.
    pub checkpoint_watermark: u64,
    /// Installed incremental files.
    pub checkpoint_files: usize,
    /// Completed checkpoint installs during this open.
    pub checkpoint_saves: u64,
    /// Maximum occupied encoding buffer among completed checkpoints, bounded at 4 MiB.
    pub checkpoint_buffer_peak_bytes: usize,
    /// Published bytes since the installed checkpoint, turns uncompressed, within this process.
    pub checkpoint_pending_bytes: u64,
    /// Writer steps containing queued requests.
    pub writer_groups: u64,
    /// Requests handled by those steps, including cached replies and rejections.
    pub writer_group_requests: u64,
    /// Writer time per stage, summed over committed groups during this open.
    pub writer_stages: atticdb_tape::StageTimes,
    /// Successful runtime superblock installs during this open.
    pub superblock_installs: u64,
    /// Spare fills skipped because the file was not fully allocated.
    pub spare_fills_skipped: u64,
    /// Application records replayed during this open.
    pub replayed_records: u64,
    /// Checkpoints rejected during this open.
    pub checkpoint_warnings: u64,
    /// Maximum checkpoint snapshot lock hold, in nanoseconds. Excludes lock acquisition.
    pub checkpoint_snapshot_lock_ns: u64,
    /// Maximum State hold across checkpoint snapshot, install chunks, and watermark publication.
    /// Excludes lock acquisition and includes all work inside each critical section.
    pub checkpoint_state_lock_ns: u64,
    /// Turns windows read, from the tape or the hot cache, excluding append receipts.
    /// A budget-cut window adds 1 read for the turn it left out.
    pub window_reads: u64,
    /// Registered tenants.
    pub tenants: usize,
    /// Tape::read calls issued by fact reads. A budget-cut call adds 1 read for the entry it
    /// left out.
    pub fact_reads: u64,
    /// Fact keys held, tombstones included.
    pub facts: usize,
    /// Revision pointers held, at most `fact_history + 2` per key.
    pub fact_revisions: usize,
    /// MANIFEST version: 3 once the store may hold compressed turns.
    pub manifest_version: u32,
    /// Whether new turns are compressed.
    pub compressing: bool,
    /// Turns this process wrote compressed.
    pub compressed_turns: u64,
    /// Every record at or below this LSN is in the word index. Search walks those above it.
    pub search_index_lsn: u64,
    /// Approximate memory the word index holds.
    pub search_index_bytes: usize,
    /// Distinct lowercase tokens in the word index.
    pub search_index_terms: usize,
    /// Why the word index stopped growing, if it did: `off`, its memory budget, or an error.
    pub search_index_stopped: Option<String>,
    /// Bytes the hot cache of decoded turns holds.
    pub hot_cache_bytes: usize,
    /// Window turns served from the hot cache.
    pub hot_cache_hits: u64,
    /// Window turns the hot cache didn't hold, read from the tape.
    pub hot_cache_misses: u64,
    /// Hot cache entries whose checksum failed on a hit. They were read from the tape instead.
    pub hot_cache_dropped: u64,
    /// Sessions with a forget cutoff.
    pub forgotten_sessions: usize,
    /// Fact keys with a forget cutoff.
    pub forgotten_fact_keys: usize,
    /// `(tenant, LSN)` pairs LSN-list forgets hold, inert ones included.
    pub forgotten_lsns: usize,
    /// `Forget` records above the last purge's `done_through`, whose content may still be on
    /// disk. Counted from recovery's walk of every frame at open. `None` on a maintenance open.
    pub forgets_unpurged: Option<u64>,
    /// Every record at or below this LSN is in the vector index. 0 without a model.
    #[cfg(feature = "semantic")]
    pub vector_index_lsn: u64,
    /// Vectors the index holds.
    #[cfg(feature = "semantic")]
    pub vector_index_records: usize,
    /// Approximate memory the vector index holds.
    #[cfg(feature = "semantic")]
    pub vector_index_bytes: usize,
    /// Why the vector index stopped growing, if it did: `off`, its memory budget, or an error.
    #[cfg(feature = "semantic")]
    pub vector_index_stopped: Option<String>,
    /// Why this open rebuilt the vector index from the tape instead of loading `VECTORS`,
    /// such as `no index file` or `corrupt index file`. None after a clean load.
    #[cfg(feature = "semantic")]
    pub vector_index_rebuilt: Option<String>,
    /// Hybrid searches that scanned the vector index, since it was built, loaded or reset.
    #[cfg(feature = "semantic")]
    pub vector_index_searches: u64,
    /// Rows those searches scored exactly after the integer pass (D132). Divided by
    /// `vector_index_searches` it is the survivors per search.
    #[cfg(feature = "semantic")]
    pub vector_index_rows_rescored: u64,
    /// The integer dot product this CPU runs: `avx2` or `portable`.
    #[cfg(feature = "semantic")]
    pub vector_index_dot_kernel: &'static str,
}

/// Writer availability. Reads retain the last durable view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Health {
    /// No write-blocking failure has been observed.
    Ok,
    /// A space check failed or preallocation ran out of space. A later write retries.
    ReadOnly,
    /// Storage or shared state failed. Reopen before writing again.
    Poisoned,
}

/// How many word and vector candidates hybrid search fuses, from each list.
#[cfg(feature = "semantic")]
const FUSE_DEPTH: usize = 100;
/// Reciprocal rank fusion's `k`. 60 is the value its paper uses.
#[cfg(feature = "semantic")]
const RRF_K: f64 = 60.0;

/// The vector index file in the store's folder. Only the `semantic` feature writes it, but
/// every build deletes it after a forget when no model maintains it.
pub(crate) const VECTORS_FILE: &str = crate::vector_file::FILE;

/// Durable session storage. Drop joins the checkpoint worker before closing the tape.
pub struct Engine {
    /// Declared first so its thread stops before the tape it reads is dropped.
    indexer: crate::search_index::Indexer,
    /// The vector index behind hybrid search, when a model is set. Its thread also reads the
    /// tape, so it stops first too.
    #[cfg(feature = "semantic")]
    vectors: Option<crate::vector_index::VectorIndexer>,
    /// See [`EngineOptions::search_walk_first`].
    walk_first: u64,
    /// See [`EngineOptions::search_index_wait`].
    index_wait: std::time::Duration,
    /// Decoded recent turns for `window`, checked on every hit.
    hot: crate::hot_cache::HotCache,
    worker: Worker,
    tape: Tape<Machine>,
    state: Arc<Mutex<State>>,
    failed: Arc<AtomicBool>,
    io: Arc<dyn Io>,
    dir: PathBuf,
    tenant_creation: Mutex<()>,
    reads: AtomicU64,
    fact_reads: AtomicU64,
    /// Deflate level and smallest content, when this store compresses turns.
    compress: Option<(u8, usize)>,
    manifest_version: u32,
    compressed_turns: AtomicU64,
    /// Opened for `atticdb purge`: no writes, no model, and `VECTORS` kept when current.
    maintenance: bool,
    /// Forgets at open above the last purge's `done_through`. `None` on a maintenance open.
    unpurged: Option<u64>,
}
impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("path", &self.dir)
            .field("tape", &self.tape)
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Returns writer health without blocking or performing I/O.
    /// Poisoning takes precedence over read-only mode.
    ///
    /// Only a later write that passes its space check clears `Health::ReadOnly`.
    /// Keep sending writes or retries to read-only instances. Don't drain them.
    pub fn health(&self) -> Health {
        if self.tape.is_poisoned()
            || self.failed.load(Ordering::Acquire)
            || matches!(self.state.try_lock(), Err(TryLockError::Poisoned(_)))
        {
            Health::Poisoned
        } else if self.tape.read_only() {
            Health::ReadOnly
        } else {
            Health::Ok
        }
    }

    /// The device and inode of the held `LOCK`, from its handle. `None` when the I/O backend
    /// has none, as on Windows and on `SimDisk`.
    pub fn lock_identity(&self) -> Option<(u64, u64)> {
        self.tape.lock_identity()
    }

    /// Creates the directory, recovers its tape, and starts background workers using real filesystem I/O.
    pub fn open(path: impl AsRef<Path>, opts: EngineOptions) -> Result<Self> {
        std::fs::create_dir_all(path.as_ref()).map_err(atticdb_tape::Error::from)?;
        Self::open_with(Arc::new(StdIo::new()), Arc::new(SystemClock), path, opts)
    }
    /// Opens through injected storage and time. Real directories must already exist.
    pub fn open_with(
        io: Arc<dyn Io>,
        clock: Arc<dyn Clock>,
        path: impl AsRef<Path>,
        opts: EngineOptions,
    ) -> Result<Self> {
        Self::open_mode(io, clock, path.as_ref(), opts, false)
    }

    /// Opens for maintenance, as `atticdb purge` does. Recovery runs as at any open. Then every
    /// write is refused with a `Configuration` error and `NotCommitted`. It starts no model and
    /// no word index, and never raises the MANIFEST. It keeps `VECTORS` when the file's header
    /// shows it current, and deletes it otherwise. Real directories must already exist.
    pub fn open_maintenance_with(
        io: Arc<dyn Io>,
        clock: Arc<dyn Clock>,
        path: impl AsRef<Path>,
        opts: EngineOptions,
    ) -> Result<Self> {
        Self::open_mode(io, clock, path.as_ref(), opts, true)
    }

    fn open_mode(
        io: Arc<dyn Io>,
        clock: Arc<dyn Clock>,
        path: &Path,
        mut opts: EngineOptions,
        maintenance: bool,
    ) -> Result<Self> {
        if opts.hot_page_bytes < 128
            || opts.max_sessions == 0
            || opts.max_pages == 0
            || opts.max_tenants == 0
            || opts.max_tenants > 10_000
            || opts.dedup_per_tenant == 0
            || opts.dedup_global == 0
            || opts.checkpoint_interval.is_zero()
            || opts.max_facts == 0
            || !(1..=4096).contains(&opts.fact_history)
            || opts.compression.level > 10
        {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        (opts.tape.manifest_new, opts.tape.manifest_min) = match opts.compression.mode {
            CompressionMode::Auto => (3, 2),
            CompressionMode::On => (3, 3),
            CompressionMode::Off => (2, 2),
        };
        if maintenance {
            opts.tape.manifest_min = 2;
            opts.search_index_bytes = 0;
            #[cfg(feature = "semantic")]
            {
                opts.embedder = None;
            }
        }
        let dir = path.to_owned();
        // Before any checkpoint loads. While a purge is unfinished, a checkpoint may hold retry
        // digests or fact bits of segments it has since swapped (0011).
        let marker = crate::purge::read(io.as_ref(), &dir);
        let state = match &marker {
            Ok(None | Some(crate::purge::Marker { running: false, .. })) => {
                checkpoint::load(io.as_ref(), &dir, &opts)
            }
            Ok(Some(_)) => {
                // Under purge's own lock, the running marker is that purge's. It says so itself.
                if !(maintenance && opts.tape.held_lock.is_some()) {
                    eprintln!("atticdb: a purge was interrupted, replaying the whole tape");
                }
                State::new(&opts)
            }
            Err(error) => {
                eprintln!("atticdb: {error}, replaying the whole tape");
                State::new(&opts)
            }
        };
        let state = Arc::new(Mutex::new(state));
        opts.tape.replay_from_lsn = lock(&state)?.watermark;
        let machine = Machine::new(state.clone(), io.clone(), dir.clone(), opts.clone())?;
        let opened = Tape::open_with(machine, io.clone(), clock.clone(), &dir, opts.tape.clone());
        // `PURGE` was read before the lock. A whole purge can run in between, so read it again
        // under the lock. A change, a running purge or an unreadable file voids the checkpoint.
        let locked = opened.as_ref().ok().map(|_| crate::purge::read(io.as_ref(), &dir));
        let purged_since = locked.as_ref().is_some_and(|locked| match locked {
            Ok(now) => *locked != marker || now.is_some_and(|now| now.running),
            Err(_) => true,
        });
        let inconsistent = match &opened {
            Ok((_, report)) => report.durable_lsn < opts.tape.replay_from_lsn,
            Err(_) => lock(&state)?.replay_failed,
        };
        let retry = opts.tape.replay_from_lsn > 0 && (inconsistent || purged_since);
        let (tape, marker) = if retry {
            drop(opened);
            let mut fresh = State::new(&opts);
            fresh.warnings = u64::from(inconsistent);
            {
                let mut previous = lock(&state)?;
                fresh.checkpoint_attempt = previous.checkpoint_attempt;
                *previous = fresh;
            }
            match inconsistent {
                true => eprintln!(
                    "atticdb: checkpoint inconsistent with recovered tape, replaying tape"
                ),
                false => eprintln!("atticdb: a purge ran during open, replaying the whole tape"),
            }
            opts.tape.replay_from_lsn = 0;
            let tape = Tape::open_with(
                Machine::new(state.clone(), io.clone(), dir.clone(), opts.clone())?,
                io.clone(),
                clock,
                &dir,
                opts.tape.clone(),
            )?;
            // A full replay is right whatever `PURGE` says. Its watermark check needs the
            // file as it is under this lock.
            (tape, crate::purge::read(io.as_ref(), &dir))
        } else {
            (opened?, locked.unwrap_or(marker))
        };
        let (tape, manifest_version, forget_lsns) =
            (tape.0, tape.1.manifest_version, tape.1.forget_lsns);
        let compress = (opts.compression.mode != CompressionMode::Off && manifest_version >= 3)
            .then_some((opts.compression.level, opts.compression.min_content));
        let chain = lock(&state)?.chain.clone();
        // With no chain loaded, this removes every checkpoint file too.
        checkpoint::sweep(io.as_ref(), &dir, &chain)?;
        // An interrupted purge may have husked records `VECTORS` holds. On Windows its removal
        // may not have reached the disk before a crash. So the model embeds again.
        let interrupted =
            !matches!(marker, Ok(None | Some(crate::purge::Marker { running: false, .. })));
        let vectors_file = dir.join(VECTORS_FILE);
        if interrupted && !maintenance && io.exists(&vectors_file)? {
            eprintln!("atticdb: a purge was interrupted, rebuilding {VECTORS_FILE}");
            io.remove(&vectors_file)?;
        }
        let done_through = match marker {
            Ok(Some(marker)) => {
                let durable = tape.durable_lsn();
                let mut reader = tape.reader();
                crate::purge::check_watermark(io.clone(), &dir, marker, durable, &mut reader)?
            }
            _ => 0,
        };
        let worker = Worker::start(io.clone(), dir.clone(), state.clone(), &opts)?;
        lock(&state)?.notify = worker.sender.clone();
        let failed = lock(&state)?.failed.clone();
        // Recovery has loaded every durable forget into `state`, so the rebuild skips hidden
        // records and forgotten text never reaches the word index after a restart.
        #[cfg(feature = "sim")]
        let inline = opts.tape.inline_sim;
        #[cfg(not(feature = "sim"))]
        let inline = false;
        let indexer = crate::search_index::Indexer::start(
            tape.durable_reads(),
            state.clone(),
            opts.search_index_bytes,
            inline,
        )
        .map_err(atticdb_tape::Error::from)?;
        // Forgets at open that no finished purge covered. Published ones add to it.
        let waiting = forget_lsns.iter().filter(|&&lsn| lsn > done_through).count() as u64;
        let unpurged = (!maintenance).then_some(waiting);
        // Like the word index, it starts after recovery, so a rebuild skips hidden records.
        #[cfg(feature = "semantic")]
        let vectors = match opts.embedder.clone() {
            Some(embedder) => Some(
                crate::vector_index::VectorIndexer::start(
                    tape.durable_reads(),
                    state.clone(),
                    io.clone(),
                    dir.clone(),
                    embedder,
                    opts.vector_index_bytes,
                )
                .map_err(atticdb_tape::Error::from)?,
            ),
            None => None,
        };
        let engine = Self {
            indexer,
            #[cfg(feature = "semantic")]
            vectors,
            walk_first: opts.search_walk_first,
            index_wait: opts.search_index_wait,
            hot: crate::hot_cache::HotCache::new(opts.hot_cache_bytes),
            worker,
            tape,
            state,
            failed,
            io,
            dir,
            tenant_creation: Mutex::new(()),
            reads: AtomicU64::new(0),
            fact_reads: AtomicU64::new(0),
            compress,
            manifest_version,
            compressed_turns: AtomicU64::new(0),
            maintenance,
            unpurged,
        };
        if maintenance {
            let reads = engine.tape.durable_reads();
            if let Some(why) = crate::vector_file::keep(engine.io.as_ref(), &engine.dir, &reads)? {
                eprintln!("atticdb: deleted {VECTORS_FILE}: {why}");
            }
        } else {
            // A file a forget couldn't delete, as after a crash between its ack and the delete.
            engine.drop_vectors();
        }
        Ok(engine)
    }

    /// Refuses a write on a maintenance open, before it reaches the tape.
    fn writable(&self) -> Result<()> {
        match self.maintenance {
            true => Err(EngineError::from(atticdb_tape::Error::Configuration(
                "opened for maintenance, which takes no writes".into(),
            ))),
            false => Ok(()),
        }
    }

    /// Compresses turn payloads when this store allows it. Runs on the caller's thread, after
    /// the retry digest, which covers the version 1 bytes.
    fn pack(&self, payloads: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>> {
        let Some((level, min)) = self.compress else { return Ok(payloads) };
        let packed = payloads.into_iter().map(|payload| crate::turn::compress(payload, level, min));
        Ok(packed.collect::<std::result::Result<_, _>>()?)
    }

    /// Atomically appends turns and returns only after durable publication.
    ///
    /// Retry keys are scoped by tenant and session, not agent. A changed payload is a conflict.
    pub fn append(
        &self,
        scope: &Scope,
        turns: Vec<NewTurn>,
        idem_key: Option<&str>,
    ) -> Result<Appended> {
        match self.append_gated(scope, turns, idem_key, || false)? {
            Some(appended) => Ok(appended),
            None => unreachable!("the gate never refuses"),
        }
    }

    /// [`Engine::append`], with `refuse` asked once the write would go to the tape: after a
    /// retry key missed its receipt. When it answers true, nothing is written and this returns
    /// `Ok(None)`. A retry of a committed key gets its original receipt, and `refuse` is never
    /// asked. A server's capture pause runs here, so a lost answer can still be retried.
    pub fn append_gated(
        &self,
        scope: &Scope,
        turns: Vec<NewTurn>,
        idem_key: Option<&str>,
        refuse: impl FnOnce() -> bool,
    ) -> Result<Option<Appended>> {
        if scope.tenant.len() > 255 || turns.is_empty() {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let encode_all = || {
            turns
                .iter()
                .map(|turn| encode(&scope.agent, &scope.session, 0, turn, idem_key))
                .collect::<std::result::Result<Vec<_>, _>>()
        };
        let payloads = encode_all()?;
        let digest = idem_key.map(|_| digest(payloads.iter().map(Vec::as_slice)));
        let payloads = self.pack(payloads)?;
        let compressed = payloads.iter().filter(|payload| payload[0] == 2).count() as u64;
        let retry = idem_key
            .zip(digest)
            .map(|(id, digest)| (dedup::Scope::Session(scope.session.clone()), id, digest));
        let (tenant, _creation) = match self.start(&scope.tenant, retry)? {
            Start::Cached(Committed::Durable { txn, last_lsn, reply, .. }) => {
                return self.receipt(turns.len() as u64, txn, last_lsn, &reply, true).map(Some);
            }
            Start::Write(_, _, false) if refuse() => return Ok(None),
            Start::Write(tenant, creation, _) => (tenant, creation),
        };
        let records = |payloads: Vec<Vec<u8>>| {
            let mut records = Vec::with_capacity(payloads.len() + 1);
            if tenant.is_none() {
                records.push(RecordInput {
                    kind: Kind::TenantCreate,
                    tenant_id: 0,
                    content: scope.tenant.as_bytes().to_vec(),
                });
            }
            records.extend(payloads.into_iter().map(|content| RecordInput {
                kind: Kind::Turn,
                tenant_id: tenant.unwrap_or(0),
                content,
            }));
            records
        };
        // The first write moves the payloads. A hot-page retry re-encodes and re-packs the same
        // inputs, which yields the same bytes, so the common path never copies a payload.
        let mut payloads = Some(payloads);
        for attempt in 0..2 {
            let pin = tenant
                .map(|id| self.pin(Key(id, scope.agent.clone(), scope.session.clone())))
                .transpose();
            let pin = match pin {
                Err(EngineError { kind: ErrorKind::ResourceExhausted("hot_pages"), .. })
                    if attempt == 0 =>
                {
                    self.worker.flush()?;
                    continue;
                }
                result => result?,
            };
            let payloads = match payloads.take() {
                Some(payloads) => payloads,
                None => self.pack(encode_all()?)?,
            };
            let result = self
                .tape
                .append_with_digest(records(payloads), Durability::Durable, digest, None)
                .map_err(EngineError::write);
            drop(pin);
            match result {
                Err(EngineError { kind: ErrorKind::ResourceExhausted("hot_pages"), .. })
                    if attempt == 0 =>
                {
                    self.worker.flush()?;
                }
                Err(error) => return Err(error),
                Ok(Committed::Durable { txn, last_lsn, reply, .. }) => {
                    self.compressed_turns.fetch_add(compressed, Ordering::Relaxed);
                    return self
                        .receipt(turns.len() as u64, txn, last_lsn, &reply, false)
                        .map(Some);
                }
            }
        }
        Err(EngineError::rejected(ErrorKind::ResourceExhausted("hot_pages")))
    }

    /// Answers a covered retry from published state, else resolves the tenant.
    /// An unknown tenant holds the creation guard until the write returns. `Write` says whether
    /// the retry key has a receipt not yet published, which the tape then answers.
    fn start(
        &self,
        tenant: &str,
        retry: Option<(dedup::Scope, &str, Digest)>,
    ) -> Result<Start<'_>> {
        self.writable()?;
        let mut covered = false;
        {
            let state = lock(&self.state)?;
            let id = state.tenants.get(tenant);
            if let (Some(id), Some((scope, idem_key, digest))) = (id, retry) {
                if let Some(entry) = state.dedup.get(&DedupKey(id, scope, idem_key.to_owned())) {
                    if let Some(error) = &state.failure {
                        return Err(error.clone());
                    }
                    let committed = entry.resolve(digest)?;
                    let Committed::Durable { last_lsn, .. } = committed;
                    // Read the tape watermark after taking the state lock, like window_snapshot.
                    // Machine publication releases this lock before the tape advances its watermark.
                    // Only covered receipts bypass the writer, so the next read cannot lag this ack.
                    if last_lsn <= self.tape.durable_lsn() {
                        return Ok(Start::Cached(committed));
                    }
                    covered = true;
                }
            }
            if id.is_some() {
                return Ok(Start::Write(id, None, covered));
            }
        }
        let guard = lock(&self.tenant_creation)?;
        Ok(Start::Write(lock(&self.state)?.tenants.get(tenant), Some(guard), covered))
    }

    /// Stores a fact revision. It supersedes the key's current value by LSN.
    ///
    /// `if_lsn` makes the write conditional on the key's current LSN, 0 meaning no current
    /// value. A mismatch is `Conflict`. A retry key returns the original receipt before the
    /// condition is checked, so `if_lsn` is not part of a retry's identity.
    pub fn fact_put(
        &self,
        tenant: &str,
        fact: NewFact,
        idem_key: Option<&str>,
        if_lsn: Option<u64>,
    ) -> Result<FactWritten> {
        match self.write_fact(tenant, fact, false, idem_key, if_lsn, || false)? {
            Some(written) => Ok(written),
            None => unreachable!("the gate never refuses"),
        }
    }

    /// Writes a tombstone. The key then has no current value. A tombstone keeps its key slot.
    pub fn fact_delete(
        &self,
        tenant: &str,
        key: &str,
        agent: &str,
        idem_key: Option<&str>,
        if_lsn: Option<u64>,
    ) -> Result<FactWritten> {
        let fact = NewFact { key: key.into(), content: vec![], meta: vec![], agent: agent.into() };
        match self.write_fact(tenant, fact, true, idem_key, if_lsn, || false)? {
            Some(written) => Ok(written),
            None => unreachable!("the gate never refuses"),
        }
    }

    /// [`Engine::fact_put`], or [`Engine::fact_delete`] with `tombstone`, gated like
    /// [`Engine::append_gated`]: `refuse` is asked after a retry key missed its receipt, and
    /// before `if_lsn` is checked. When it answers true, nothing is written and this returns
    /// `Ok(None)`.
    pub fn fact_write_gated(
        &self,
        tenant: &str,
        fact: NewFact,
        tombstone: bool,
        idem_key: Option<&str>,
        if_lsn: Option<u64>,
        refuse: impl FnOnce() -> bool,
    ) -> Result<Option<FactWritten>> {
        self.write_fact(tenant, fact, tombstone, idem_key, if_lsn, refuse)
    }

    fn write_fact(
        &self,
        tenant: &str,
        fact: NewFact,
        tombstone: bool,
        idem_key: Option<&str>,
        if_lsn: Option<u64>,
        refuse: impl FnOnce() -> bool,
    ) -> Result<Option<FactWritten>> {
        if tenant.len() > 255 {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let (key, payload, digest) = fact_payload(fact, tombstone, idem_key)?;
        let retry = idem_key.zip(digest).map(|(id, digest)| (dedup::Scope::Fact(key), id, digest));
        let (committed, cached) = match self.start(tenant, retry)? {
            Start::Cached(committed) => (committed, true),
            Start::Write(_, _, false) if refuse() => return Ok(None),
            Start::Write(id, _creation, _) => {
                let mut records = Vec::with_capacity(2);
                if id.is_none() {
                    records.push(RecordInput {
                        kind: Kind::TenantCreate,
                        tenant_id: 0,
                        content: tenant.as_bytes().to_vec(),
                    });
                }
                records.push(RecordInput {
                    kind: Kind::Fact,
                    tenant_id: id.unwrap_or(0),
                    content: payload,
                });
                let committed = self
                    .tape
                    .append_with_digest(records, Durability::Durable, digest, if_lsn)
                    .map_err(EngineError::write)?;
                (committed, false)
            }
        };
        self.fact_written(committed, cached).map(Some)
    }

    fn fact_written(&self, committed: Committed, cached: bool) -> Result<FactWritten> {
        let Committed::Durable { txn, last_lsn, reply, .. } = committed;
        let deduplicated = cached || reply == [REPLY_DEDUPLICATED];
        self.published(|| Ok(FactWritten { txn, lsn: last_lsn, deduplicated }))
    }

    /// Queues a fact write for a later inline step. Register its tenant first.
    #[cfg(feature = "sim")]
    pub fn enqueue_fact_sim(
        &self,
        tenant: &str,
        fact: NewFact,
        tombstone: bool,
        idem_key: Option<&str>,
        if_lsn: Option<u64>,
    ) -> Result<SimFact<'_>> {
        self.writable()?;
        let id = lock(&self.state)?
            .tenants
            .get(tenant)
            .ok_or_else(|| EngineError::rejected(ErrorKind::InvalidInput))?;
        let (_, content, digest) = fact_payload(fact, tombstone, idem_key)?;
        let records = vec![RecordInput { kind: Kind::Fact, tenant_id: id, content }];
        Ok(SimFact { engine: self, reply: self.tape.enqueue_sim(records, digest, if_lsn)? })
    }

    /// Hides a session, a fact key or listed LSNs inside 1 tenant, durably and idempotently.
    ///
    /// It covers records at or below its cutoff: `up_to_lsn` when given and lower, else the
    /// forget's own LSN. So later writes stay visible and a retry can't move the cutoff. After
    /// the ack no reader returns covered content. Windows, `fact_history` and `records` show
    /// placeholders; `fact_get`, `fact_list` and `search` skip it. A forgotten newest revision
    /// leaves the key with no current value (I9). It hides and does not erase.
    ///
    /// An empty LSN list, LSN 0 and `up_to_lsn = 0` are `InvalidInput`. Past
    /// `max_forgotten_lsns` it is `ResourceExhausted("forgets")`. Retry keys are scoped by
    /// tenant (I6).
    pub fn forget(
        &self,
        tenant: &str,
        selector: Selector,
        idem_key: Option<&str>,
        up_to_lsn: Option<u64>,
    ) -> Result<Forgotten> {
        if tenant.len() > 255 {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let (payload, digest) = forget_payload(&selector, idem_key, up_to_lsn)?;
        let retry = idem_key.zip(digest).map(|(id, digest)| (dedup::Scope::Forget, id, digest));
        let (committed, cached) = match self.start(tenant, retry)? {
            Start::Cached(committed) => (committed, true),
            Start::Write(id, _creation, _) => {
                let mut records = Vec::with_capacity(2);
                if id.is_none() {
                    records.push(RecordInput {
                        kind: Kind::TenantCreate,
                        tenant_id: 0,
                        content: tenant.as_bytes().to_vec(),
                    });
                }
                records.push(RecordInput {
                    kind: Kind::Forget,
                    tenant_id: id.unwrap_or(0),
                    content: payload,
                });
                let committed = self
                    .tape
                    .append_with_digest(records, Durability::Durable, digest, None)
                    .map_err(EngineError::write)?;
                (committed, false)
            }
        };
        let forgotten = self.forgotten(committed, cached, up_to_lsn);
        // The forget committed even when its receipt fails, so the file goes either way.
        self.drop_vectors();
        let forgotten = forgotten?;
        self.evict_hidden(tenant, &selector, forgotten.cutoff);
        Ok(forgotten)
    }

    /// Deletes a vector index file no running indexer can update, as a build without the
    /// `semantic` feature or an engine without a model leaves it. It may hold vectors of what
    /// a forget hid. It runs at open and after each forget's ack. A failure is logged, and
    /// leaves the open or the forget as it was.
    fn drop_vectors(&self) {
        #[cfg(feature = "semantic")]
        if self.vectors.is_some() {
            return;
        }
        let path = self.dir.join(VECTORS_FILE);
        if let Err(error) = self.io.exists(&path).and_then(|held| match held {
            true => self.io.remove(&path),
            false => Ok(()),
        }) {
            eprintln!("atticdb: cannot delete {} after a forget: {error}", path.display());
        }
    }

    fn forgotten(
        &self,
        committed: Committed,
        cached: bool,
        up_to_lsn: Option<u64>,
    ) -> Result<Forgotten> {
        let Committed::Durable { txn, last_lsn, reply, .. } = committed;
        let deduplicated = cached || reply == [REPLY_DEDUPLICATED];
        let cutoff = crate::forgets::cutoff(up_to_lsn, last_lsn);
        self.published(|| Ok(Forgotten { txn, lsn: last_lsn, cutoff, deduplicated }))
    }

    /// Drops hot cache entries a forget covers. Readers check forgets before the cache, so
    /// this is hygiene. It runs after the ack, outside the state lock.
    fn evict_hidden(&self, tenant: &str, selector: &Selector, cutoff: u64) {
        let Some(id) = lock(&self.state).ok().and_then(|state| state.tenants.get(tenant)) else {
            return;
        };
        match selector {
            Selector::Session { agent, session } => self.hot.evict_hidden(|lsn, cached| {
                cached.tenant == id
                    && lsn <= cutoff
                    && *cached.agent == **agent
                    && *cached.session == **session
            }),
            Selector::Lsns(lsns) => {
                let lsns: std::collections::HashSet<u64> = lsns.iter().copied().collect();
                self.hot.evict_hidden(|lsn, cached| {
                    cached.tenant == id && lsn <= cutoff && lsns.contains(&lsn)
                });
            }
            // The cache holds turns only.
            Selector::FactKey(_) => {}
        }
    }

    /// Queues a forget for a later inline step. Register its tenant first.
    #[cfg(feature = "sim")]
    pub fn enqueue_forget_sim(
        &self,
        tenant: &str,
        selector: Selector,
        idem_key: Option<&str>,
        up_to_lsn: Option<u64>,
    ) -> Result<SimForget<'_>> {
        self.writable()?;
        let id = lock(&self.state)?
            .tenants
            .get(tenant)
            .ok_or_else(|| EngineError::rejected(ErrorKind::InvalidInput))?;
        let (content, digest) = forget_payload(&selector, idem_key, up_to_lsn)?;
        let records = vec![RecordInput { kind: Kind::Forget, tenant_id: id, content }];
        let reply = self.tape.enqueue_sim(records, digest, None)?;
        Ok(SimForget { engine: self, up_to_lsn, reply })
    }

    /// Runs a receipt builder after the writer acknowledged a commit. Publication failures
    /// and receipt errors report `Committed`.
    fn published<T>(&self, build: impl FnOnce() -> Result<T>) -> Result<T> {
        (|| {
            if let Some(error) = &lock(&self.state)?.failure {
                return Err(error.clone());
            }
            build()
        })()
        .map_err(|mut error: EngineError| {
            error.outcome = atticdb_tape::Outcome::Committed;
            error
        })
    }

    /// Builds a receipt from a writer reply: the 8-byte first sequence, plus the
    /// cached-reply marker when preparation answered from the dedup table. A purged write's
    /// entry adds its u32 turn count after the sequence. That count wins over `count`, the
    /// retry's own, which a retry with no digest to match proves nothing about (0011).
    fn receipt(
        &self,
        count: u64,
        txn: u64,
        last_lsn: u64,
        reply: &[u8],
        cached: bool,
    ) -> Result<Appended> {
        self.published(|| {
            let corrupt = || EngineError::rejected(ErrorKind::CorruptIndex);
            let (body, marked) = match reply {
                [body @ .., REPLY_DEDUPLICATED] if matches!(body.len(), 8 | 12) => (body, true),
                body => (body, false),
            };
            let (seq, count) = match body.split_at_checked(8) {
                Some((seq, [])) => (seq, count),
                Some((seq, stored)) => {
                    let stored = u32::from_le_bytes(stored.try_into().map_err(|_| corrupt())?);
                    (seq, u64::from(stored))
                }
                None => return Err(corrupt()),
            };
            let seq = u64::from_le_bytes(seq.try_into().map_err(|_| corrupt())?);
            let end = seq
                .checked_add(count)
                .ok_or_else(|| EngineError::rejected(ErrorKind::CorruptIndex))?;
            if seq == 0 || count == 0 || last_lsn < count {
                return Err(corrupt());
            }
            Ok(Appended {
                txn,
                first_lsn: last_lsn - count + 1,
                last_lsn,
                seqs: (seq..end).collect(),
                deduplicated: cached || marked,
            })
        })
    }

    /// Queues an append for a later inline step. Register its tenant with append first.
    #[cfg(feature = "sim")]
    pub fn enqueue_sim(
        &self,
        scope: &Scope,
        turns: Vec<NewTurn>,
        idem_key: Option<&str>,
    ) -> Result<SimAppend<'_>> {
        self.writable()?;
        if turns.is_empty() || scope.tenant.len() > 255 {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let tenant = lock(&self.state)?
            .tenants
            .get(&scope.tenant)
            .ok_or_else(|| EngineError::rejected(ErrorKind::InvalidInput))?;
        let records = turns
            .iter()
            .map(|turn| Ok(encode(&scope.agent, &scope.session, 0, turn, idem_key)?))
            .collect::<Result<Vec<_>>>()?;
        let digest = idem_key.map(|_| digest(records.iter().map(Vec::as_slice)));
        let records = self
            .pack(records)?
            .into_iter()
            .map(|content| RecordInput { kind: Kind::Turn, tenant_id: tenant, content })
            .collect();
        let key = Key(tenant, scope.agent.clone(), scope.session.clone());
        let pin = match self.pin(key.clone()) {
            Err(EngineError { kind: ErrorKind::ResourceExhausted("hot_pages"), .. }) => {
                self.worker.flush()?;
                self.pin(key)?
            }
            result => result?,
        };
        let reply = self.tape.enqueue_sim(records, digest, None)?;
        Ok(SimAppend { engine: self, _pin: pin, count: turns.len() as u64, reply })
    }

    /// Runs the queued inline group. Replies become available after sync and publication.
    #[cfg(feature = "sim")]
    pub fn step_sim(&self) -> Result<()> {
        self.tape.step_sim().map_err(EngineError::from)
    }

    /// Services one pending byte-threshold checkpoint through the production wake logic.
    #[cfg(feature = "sim")]
    pub fn checkpoint_step_sim(&self) -> Result<u64> {
        self.worker.wake_sim()
    }

    fn pin(&self, key: Key) -> Result<Pin<'_>> {
        let mut state = lock(&self.state)?;
        let mut active = false;
        let len = if let Some(entry) = state.index.sessions.get_mut(&key) {
            entry.pins += 1;
            active = true;
            entry.reserved
        } else {
            0
        };
        drop(state);
        let pin = Pin { engine: self, key, active };
        if len > 0 {
            self.load_page(&pin.key, address(len).0)?;
        }
        Ok(pin)
    }

    fn load_page(&self, key: &Key, page: usize) -> Result<Arc<Vec<u64>>> {
        loop {
            let backing = {
                let mut state = lock(&self.state)?;
                if let Some(slots) = state.index.resident(key, page)? {
                    return Ok(slots);
                }
                state.index.backing(key, page)?
            };
            let read = checkpoint::read_page(self.io.as_ref(), &self.dir, &backing);
            let mut state = lock(&self.state)?;
            if let Some(slots) = state.index.resident(key, page)? {
                return Ok(slots);
            }
            if state.index.backing(key, page)? != backing {
                continue;
            }
            if state.index.install_loaded(key, page, &backing, read?)? {
                return state
                    .index
                    .resident(key, page)?
                    .ok_or_else(|| EngineError::rejected(ErrorKind::CorruptIndex));
            }
        }
    }

    /// Reads an ordered window at a pinned durable boundary, with one tape read per returned turn.
    pub fn window(&self, scope: &Scope, query: WindowQuery) -> Result<Vec<Turn>> {
        self.window_budget(scope, query, usize::MAX).map(|window| window.turns)
    }

    /// Reads a window whose turns' `content` and `meta` bytes total at most `max_bytes`.
    ///
    /// `Last` keeps the newest turns and `Since` the oldest. Turns are never cut, so a first
    /// turn over budget returns no turns. Tape reads are at most returned turns plus 1.
    pub fn window_budget(
        &self,
        scope: &Scope,
        query: WindowQuery,
        max_bytes: usize,
    ) -> Result<Window> {
        self.window_at(scope, query, max_bytes, None)
    }

    /// [`Self::window_budget`]. With `export` set to an LSN, it reads as an export does. It
    /// reads at that LSN and keeps the turn that passes `max_bytes`. It never inserts into the
    /// hot cache, so an export doesn't evict agents' recent turns.
    fn window_at(
        &self,
        scope: &Scope,
        query: WindowQuery,
        max_bytes: usize,
        export: Option<u64>,
    ) -> Result<Window> {
        match self.window_snapshot(scope, query, max_bytes, export) {
            Err(EngineError { kind: ErrorKind::ResourceExhausted("hot_pages"), .. }) => {
                self.worker.flush()?;
                self.window_snapshot(scope, query, max_bytes, export)
            }
            result => result,
        }
    }
    fn window_snapshot(
        &self,
        scope: &Scope,
        query: WindowQuery,
        max_bytes: usize,
        export: Option<u64>,
    ) -> Result<Window> {
        let state = lock(&self.state)?;
        let snapshot = export.unwrap_or_else(|| self.tape.durable_lsn());
        let empty = Window { turns: Vec::new(), truncated: false, as_of_lsn: snapshot };
        let Some(tenant) = state.tenants.get(&scope.tenant) else {
            return Ok(empty);
        };
        let key = Key(tenant, scope.agent.clone(), scope.session.clone());
        let Some(entry) = state.index.sessions.get(&key) else {
            return Ok(empty);
        };
        let end = entry.len.saturating_add(1);
        let (start, end) = match query {
            WindowQuery::Last(n) => (end.saturating_sub(n as u64).max(1), end),
            WindowQuery::Since { seq, limit } => {
                (seq.max(1).min(end), end.min(seq.max(1).saturating_add(limit as u64)))
            }
        };
        // Read under the same lock as the session, so a forget acked before this window started
        // hides here. A window that started before the ack linearizes before it.
        let cut = state.forgets.session_cutoff(&key).unwrap_or(0);
        drop(state);
        // Lazy, in query order: a budget stop loads no further pages and reads no more turns.
        let seqs: Box<dyn Iterator<Item = u64>> = match query {
            WindowQuery::Last(_) => Box::new((start..end).rev()),
            WindowQuery::Since { .. } => Box::new(start..end),
        };
        let mut turns = Vec::with_capacity((end - start).min(64) as usize);
        let mut bytes = 0usize;
        let mut truncated = false;
        let mut current: Option<(usize, Arc<Vec<u64>>, HashSet<u64>)> = None;
        let mut reader = self.tape.reader();
        for seq in seqs {
            let (page, offset) = address(seq);
            if current.as_ref().is_none_or(|(loaded, _, _)| *loaded != page) {
                let slots = self.load_page(&key, page)?;
                // 1 short lock per page. Only the query's slots in this page are checked.
                let first = seq - offset as u64;
                let lo = start.max(first) - first;
                let hi = (end - first).min(slots.len() as u64);
                let hidden = {
                    let state = lock(&self.state)?;
                    match slots.get(lo as usize..hi as usize) {
                        Some(range) if !state.forgets.lsns.is_empty() => range
                            .iter()
                            .map(|&slot| crate::session::slot(slot).0)
                            .filter(|&lsn| state.forgets.hides_lsn(tenant, lsn))
                            .collect(),
                        _ => HashSet::new(),
                    }
                };
                current = Some((page, slots, hidden));
            }
            let (slot, hidden) = current
                .as_ref()
                .and_then(|(_, slots, hidden)| slots.get(offset).map(|slot| (*slot, hidden)))
                .ok_or_else(|| EngineError::rejected(ErrorKind::CorruptIndex))?;
            let (lsn, purged) = crate::session::slot(slot);
            // Session LSNs grow with seq, so turns past the snapshot form a suffix.
            if lsn > snapshot {
                match query {
                    WindowQuery::Last(_) => continue,
                    WindowQuery::Since { .. } => break,
                }
            }
            // Checked before the hot cache and the tape: a hidden or purged turn gets no read,
            // no inflate, and costs no budget bytes. The slot says purged even under a forget.
            if purged || lsn <= cut || hidden.contains(&lsn) {
                turns.push(Turn::redacted(lsn, seq, purged));
                continue;
            }
            self.reads.fetch_add(1, Ordering::Relaxed);
            let turn = match self.hot.get(lsn) {
                Some(cached) => {
                    // The same identity checks as a tape read. A cached entry passed them once,
                    // so a mismatch here means a wrong session index, not a bad entry.
                    if cached.tenant != tenant
                        || *cached.agent != *scope.agent
                        || *cached.session != *scope.session
                        || cached.seq != seq
                    {
                        return Err(EngineError::rejected(ErrorKind::CorruptIndex));
                    }
                    Turn {
                        lsn,
                        seq,
                        commit_time_ns: cached.commit_time_ns,
                        role: cached.role,
                        content: cached.content.clone(),
                        meta: cached.meta.clone(),
                        redacted: false,
                        purged: false,
                    }
                }
                None => {
                    let frame = reader
                        .read(lsn)?
                        .ok_or_else(|| EngineError::rejected(ErrorKind::CorruptIndex))?;
                    let parsed = parse_turn(&frame)?;
                    if frame.header.kind != Kind::Turn
                        || frame.header.tenant_id != tenant
                        || parsed.agent_id != scope.agent
                        || parsed.session_id != scope.session
                        || parsed.seq != seq
                    {
                        return Err(EngineError::rejected(ErrorKind::CorruptIndex));
                    }
                    // The slot marks every husk replay saw. Check the payload as well.
                    if parsed.purged {
                        turns.push(Turn::redacted(lsn, seq, true));
                        continue;
                    }
                    let commit_time_ns = frame.header.commit_time_ns;
                    let corrupt = |_| EngineError::rejected(ErrorKind::CorruptIndex);
                    let content = parsed.content.bytes().map_err(corrupt)?.into_owned();
                    let (role, meta) = (parsed.role, parsed.meta.to_vec());
                    if export.is_none() {
                        self.hot.insert(
                            lsn,
                            crate::hot_cache::Cached::new(
                                tenant,
                                &scope.agent,
                                &scope.session,
                                seq,
                                commit_time_ns,
                                role,
                                content.clone(),
                                meta.clone(),
                            ),
                        );
                    }
                    let redacted = false;
                    Turn { lsn, seq, commit_time_ns, role, content, meta, redacted, purged: false }
                }
            };
            let size = turn.content.len().saturating_add(turn.meta.len());
            if export.is_some() {
                // An export keeps the turn that passes the budget, then stops.
                bytes = bytes.saturating_add(size);
                turns.push(turn);
                if bytes > max_bytes {
                    truncated = true;
                    break;
                }
                continue;
            }
            match bytes.checked_add(size).filter(|&total| total <= max_bytes) {
                Some(total) => bytes = total,
                None => {
                    truncated = true;
                    break;
                }
            }
            turns.push(turn);
        }
        if matches!(query, WindowQuery::Last(_)) {
            turns.reverse();
        }
        Ok(Window { turns, truncated, as_of_lsn: snapshot })
    }
    /// Returns a key's current value at a durable snapshot, or None when it has none.
    pub fn fact_get(&self, tenant: &str, key: &str) -> Result<Option<StoredFact>> {
        let (id, rev) = {
            let Some((state, snapshot, id)) = self.fact_snapshot(tenant)? else {
                return Ok(None);
            };
            let fact_key = (id, key.to_owned());
            let revs = state.facts.map.get(&fact_key);
            // A forgotten newest revision means no current value, never an older one (I9).
            match revs
                .and_then(|revs| visible(revs, snapshot).last())
                .filter(|rev| rev.live() && !state.forgets.hides_fact(&fact_key, rev.lsn))
            {
                Some(rev) => (id, *rev),
                None => return Ok(None),
            }
        };
        let (mut read, _) = self.read_facts(id, [(key, rev)], usize::MAX)?;
        Ok(read.pop().map(stored))
    }

    /// Returns up to `fact_history` revisions, newest first, within `max_bytes` but at least one.
    /// When older revisions exist or the budget cut the reply, `next` is the oldest LSN returned.
    pub fn fact_history(&self, tenant: &str, key: &str, max_bytes: usize) -> Result<FactHistory> {
        let (id, newest, truncated) = {
            let Some((state, snapshot, id)) = self.fact_snapshot(tenant)? else {
                return Ok(FactHistory::default());
            };
            let fact_key = (id, key.to_owned());
            let Some(revs) = state.facts.map.get(&fact_key) else {
                return Ok(FactHistory::default());
            };
            let (shown, history) = (visible(revs, snapshot), state.facts.history);
            let truncated = shown.len() > history || (revs.dropped && !shown.is_empty());
            let newest = shown.iter().rev().take(history);
            let hidden = |rev: &Rev| rev.purged || state.forgets.hides_fact(&fact_key, rev.lsn);
            (id, newest.map(|rev| (*rev, hidden(rev))).collect::<Vec<_>>(), truncated)
        };
        // Hidden and purged revisions are placeholders and get no tape read.
        let shown = newest.iter().filter(|(_, hidden)| !hidden).map(|(rev, _)| (key, *rev));
        let (read, cut) = self.read_facts(id, shown, max_bytes)?;
        let mut read = read.into_iter();
        let mut revisions = Vec::with_capacity(newest.len());
        for (rev, hidden) in newest {
            if rev.purged {
                revisions.push(Revision::purged(rev.lsn, rev.deleted));
                continue;
            }
            if hidden {
                revisions.push(Revision::redacted(rev.lsn));
                continue;
            }
            // Past a budget cut, the history ends at the last revision read.
            let Some((rev, commit_time_ns, fact)) = read.next() else { break };
            revisions.push(Revision {
                lsn: rev.lsn,
                commit_time_ns,
                agent: fact.agent,
                deleted: rev.deleted,
                content: fact.content,
                meta: fact.meta,
                redacted: false,
                purged: false,
            });
        }
        let truncated = cut || truncated;
        let next = revisions.last().map(|rev| rev.lsn).filter(|_| truncated);
        Ok(FactHistory { revisions, truncated, next })
    }

    /// Walks a key's revisions below `before`, newest first, past the index cap. It reads the
    /// tape through `newest_first`, so `next` and `visits` work as in `records`. A page holds
    /// up to `fact_history` revisions and can be empty with `next` set.
    pub fn fact_history_before(
        &self,
        tenant: &str,
        key: &str,
        before: u64,
        max_bytes: usize,
        visits: usize,
    ) -> Result<FactHistory> {
        let limit = lock(&self.state)?.facts.history;
        let walk = Walk { before: Some(before), limit, max_bytes, visits };
        let wanted = |header: &Header| header.kind == Kind::Fact;
        let (revisions, next) = self.newest_first(tenant, walk, wanted, |frame| {
            let corrupt = |_| EngineError::rejected(ErrorKind::CorruptIndex);
            // The key is in the payload, so other keys are skipped here, not in `wanted`.
            let header = crate::fact::header(&frame.payload).map_err(corrupt)?;
            if header.key != key {
                return Ok(None);
            }
            let rev = self.fact_revision(frame, header)?;
            let size = key.len() + rev.agent.len() + rev.content.len() + rev.meta.len();
            Ok(Some((rev, size)))
        })?;
        Ok(FactHistory { revisions, truncated: next.is_some(), next })
    }

    /// Lists current facts under a prefix in key order, visiting at most 1,024 keys per call.
    pub fn fact_list(&self, tenant: &str, query: FactQuery) -> Result<FactPage> {
        if query.limit == 0 {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let (id, picked, mut next) = {
            let Some((state, snapshot, id)) = self.fact_snapshot(tenant)? else {
                return Ok(FactPage::default());
            };
            let start = match &query.after {
                Some(after) if *after >= query.prefix => Bound::Excluded((id, after.clone())),
                _ => Bound::Included((id, query.prefix.clone())),
            };
            let (mut picked, mut next, mut last, mut visited) =
                (Vec::new(), None, None::<&String>, 0);
            for (fact_key, revs) in state.facts.map.range((start, Bound::Unbounded)) {
                let (owner, key) = fact_key;
                if *owner != id || !key.starts_with(&query.prefix) {
                    break;
                }
                if picked.len() == query.limit || visited == 1024 {
                    next = last.cloned();
                    break;
                }
                visited += 1;
                last = Some(key);
                let newest = visible(revs, snapshot).last();
                if let Some(rev) =
                    newest.filter(|rev| rev.live() && !state.forgets.hides_fact(fact_key, rev.lsn))
                {
                    picked.push((key.clone(), *rev));
                }
            }
            (id, picked, next)
        };
        let pairs = picked.iter().map(|(key, rev)| (key.as_str(), *rev));
        let (read, cut) = self.read_facts(id, pairs, query.max_bytes)?;
        let facts: Vec<_> = read.into_iter().map(stored).collect();
        if cut {
            next = facts.last().map(|fact| fact.key.clone());
        }
        Ok(FactPage { facts, next })
    }

    /// Returns turns and current facts that contain every word of the query, newest first.
    /// Records above the word index's watermark are walked; below it, only its candidates.
    /// Visits at most `query.visits` records; `next` resumes below them.
    ///
    /// In relevance order, a hit needs only 1 query word. Hits are ranked by summed IDF in 1
    /// page of at most `query.limit`, with no `next`. Current facts in that page come first
    /// (D131). It first waits up to
    /// [`EngineOptions::search_index_wait`] for the word index to cover the snapshot.
    pub fn search(&self, tenant: &str, query: SearchQuery) -> Result<SearchPage> {
        self.search_in(tenant, query, &Everything)
    }

    /// [`Engine::search`] over only what `view` sees.
    pub fn search_in(
        &self,
        tenant: &str,
        query: SearchQuery,
        view: &dyn View,
    ) -> Result<SearchPage> {
        if query.order == SearchOrder::Relevance {
            return self.search_ranked(tenant, query, view);
        }
        #[cfg(feature = "semantic")]
        if query.order == SearchOrder::Hybrid {
            if self.vectors.is_none() {
                return Err(EngineError::rejected(ErrorKind::InvalidInput));
            }
            return self.search_ranked(tenant, query, view);
        }
        let words: Vec<String> = query.query.split_whitespace().map(str::to_lowercase).collect();
        let stems: Vec<Option<String>> = words.iter().map(|word| singular(word)).collect();
        if words.is_empty() {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let found = |fields: &[&[u8]]| {
            let text: Vec<String> =
                fields.iter().map(|field| crate::search_index::lower(field)).collect();
            let has = |word: &str| text.iter().any(|field| field.contains(word));
            words
                .iter()
                .zip(&stems)
                .all(|(word, stem)| has(word) || stem.as_deref().is_some_and(has))
        };
        if query.limit == 0 || query.visits == 0 {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let Some((state, snapshot, id)) = self.fact_snapshot(tenant)? else {
            return Ok(SearchPage { hits: Vec::new(), next: None });
        };
        // Release the state lock before any tape read.
        drop(state);
        let top = query.before.map_or(snapshot, |before| before.saturating_sub(1).min(snapshot));
        // The newest records and those above the index watermark are walked 1 by 1. A common
        // word fills its page there without the index. Below, only candidates are walked.
        // Every visited record is checked by `pick`, so the result is the same either way.
        let watermark = self.indexer.current(|index| index.lsn).unwrap_or(0);
        let indexed = watermark.min(top.saturating_sub(self.walk_first));
        let mine =
            |header: &Header| header.tenant_id == id && SearchKind::reads(query.kind, header.kind);
        let (mut hits, mut bytes, mut visited, mut reader) =
            (Vec::new(), 0usize, 0usize, self.tape.reader());
        // The last LSN visited. Out of visits, `next` resumes below it: in the walk that's
        // `lsn + 1`. Among the index's candidates, `lsn + 1` would name a candidate no check
        // has read.
        let mut last = top + 1;
        // Visits 1 record. `Some(next)` ends the page.
        let mut visit = |lsn: u64| -> Result<Option<Option<u64>>> {
            if visited == query.visits {
                return Ok(Some(Some(last)));
            }
            (visited, last) = (visited + 1, lsn);
            let Some(frame) = reader.read_if(lsn, mine)? else { return Ok(None) };
            let Some((hit, size)) = self.search_pick(&frame, view, found)? else {
                return Ok(None);
            };
            bytes = bytes.saturating_add(size);
            if bytes > query.max_bytes && !hits.is_empty() {
                return Ok(Some(Some(lsn + 1)));
            }
            hits.push(hit);
            Ok((hits.len() == query.limit).then_some(Some(lsn).filter(|&lsn| lsn > 1)))
        };
        let mut next = None;
        for lsn in (indexed + 1..=top).rev() {
            next = visit(lsn)?;
            if next.is_some() {
                break;
            }
        }
        if next.is_none() && indexed > 0 {
            let terms: Vec<(String, Option<String>)> =
                words.iter().cloned().zip(stems.iter().cloned()).collect();
            // A candidate `view` can't see is never visited, so it uses no visit.
            let candidates = self.indexer.with(|index| {
                let mut found = index.candidates(id, &terms, indexed + 1);
                if !view.all() {
                    let seen = index.seen(id, view);
                    found.retain(|&lsn| index.sees(id, &seen, lsn));
                }
                found
            });
            for lsn in candidates.unwrap_or_default() {
                next = visit(lsn)?;
                if next.is_some() {
                    break;
                }
            }
        }
        drop(visit);
        Ok(SearchPage { hits, next: next.flatten() })
    }

    /// Turns and current facts holding at least 1 query word, best first. A record scores the
    /// summed IDF of the words it holds. Ties go newest first. Returns at most `query.limit`
    /// hits in 1 page, with no `next`. Hits come from the walked records, plus as many indexed
    /// ones as the rest of `visits` allows, in score order. The full page is then ordered
    /// facts first, as [`facts_first`] says.
    ///
    /// `visits` bounds record reads. The index work grows with the query words' postings.
    ///
    /// The word index gives `N` and each word's `df`, and scores the records below its
    /// watermark from postings. Every word is scored, however common. The newest records are
    /// walked and scored from their text, with the same `df`. Then the best are read in order
    /// through the same checks as newest order.
    ///
    /// Unless `view` sees [`View::all`], `N`, `df` and the index's candidates count only the
    /// records it sees. Else the order of 2 visible hits would say whether a word is in hidden
    /// records. That asks `view` once per session and fact key the index holds.
    fn search_ranked(
        &self,
        tenant: &str,
        query: SearchQuery,
        view: &dyn View,
    ) -> Result<SearchPage> {
        let words = ranked_terms(&query.query);
        if words.is_empty() || query.limit == 0 || query.visits == 0 {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let Some((state, snapshot, id)) = self.fact_snapshot(tenant)? else {
            return Ok(SearchPage { hits: Vec::new(), next: None });
        };
        // Release the state lock before any tape read.
        drop(state);
        let top = query.before.map_or(snapshot, |before| before.saturating_sub(1).min(snapshot));
        // `df` counts every indexed LSN `view` sees, so `before` and the walk don't change a
        // word's weight. The index first gets a short wait to reach the snapshot. Else a search
        // right after a write would weigh words by the part of the store indexed so far.
        let all = view.all();
        let (watermark, n, mut postings, seen) = self
            .indexer
            .current_at(snapshot, self.index_wait, |index| {
                let seen = (!all).then(|| index.seen(id, view));
                let lists: Vec<Vec<u64>> = words
                    .iter()
                    .map(|(word, stem)| {
                        let mut lsns = index.lsns(id, word, stem.as_deref(), u64::MAX);
                        if let Some(seen) = &seen {
                            lsns.retain(|&lsn| index.sees(id, seen, lsn));
                        }
                        lsns
                    })
                    .collect();
                let n = seen.as_ref().map_or_else(|| index.records(id), |seen| seen.records);
                (index.lsn, n, lists, seen)
            })
            .unwrap_or_default();
        // Without the index, a partial view sees nothing through it.
        #[cfg(feature = "semantic")]
        let seen = (!all).then(|| seen.unwrap_or_default());
        #[cfg(not(feature = "semantic"))]
        let _ = seen;
        postings.resize(words.len(), Vec::new());
        let indexed = watermark.min(top.saturating_sub(self.walk_first));
        // Below `indexed`, scores come from postings. Weights add in query order on both paths.
        // So a record scores the same from postings or text.
        let mut scored = Vec::new();
        let mut scores: HashMap<u64, f64> = HashMap::new();
        for ((word, stem), lsns) in words.iter().zip(&postings) {
            let weight = crate::rank::idf(n, lsns.len() as u64);
            scored.push((word.as_str(), stem.as_deref(), weight));
            for &lsn in &lsns[..lsns.partition_point(|&lsn| lsn <= indexed)] {
                *scores.entry(lsn).or_insert(0.0) += weight;
            }
        }
        drop(postings);
        // None when the fields hold no query word.
        let score = |fields: &[&[u8]]| -> Option<f64> {
            let text: Vec<String> =
                fields.iter().map(|field| crate::search_index::lower(field)).collect();
            let has = |word: &str| text.iter().any(|field| field.contains(word));
            let held = scored.iter().filter(|(word, stem, _)| has(word) || stem.is_some_and(has));
            held.map(|&(_, _, weight)| weight).reduce(|sum, weight| sum + weight)
        };
        let mine =
            |header: &Header| header.tenant_id == id && SearchKind::reads(query.kind, header.kind);
        // The index scores both kinds. So the walk scores both too, and `kind` applies only
        // when hits are read. Else a ranking would change with where the walk stops.
        let walkable =
            |header: &Header| header.tenant_id == id && SearchKind::reads(None, header.kind);
        let (mut visited, mut reader) = (0usize, self.tape.reader());
        // The lowest LSN the walk read. Hybrid search reads records at or above it for free.
        #[cfg(feature = "semantic")]
        let mut walked_floor = top + 1;
        // The walked records `view` sees, for hybrid search's vector list.
        #[cfg(feature = "semantic")]
        let mut walked_seen = HashSet::new();
        let mut ranked: Vec<Candidate> =
            scores.into_iter().map(|(lsn, score)| Candidate { score, lsn }).collect();
        let from_index = ranked.len();
        // Above `indexed`, records are walked newest first and scored from their text. The walk
        // counts toward `query.visits`, as in newest order, so a store without an index stays
        // bounded. Only the score is kept. The best hits are read again below.
        for lsn in (indexed + 1..=top).rev() {
            if visited == query.visits {
                break;
            }
            visited += 1;
            #[cfg(feature = "semantic")]
            {
                walked_floor = lsn;
            }
            let Some(frame) = reader.read_if(lsn, walkable)? else { continue };
            // `search_pick` calls `found` only for a record `view` sees.
            let (got, reached) = (std::cell::Cell::new(None), std::cell::Cell::new(false));
            let found = |fields: &[&[u8]]| {
                reached.set(true);
                got.set(score(fields));
                got.get().is_some()
            };
            if self.search_pick(&frame, view, found)?.is_some() {
                ranked.extend(got.get().map(|score| Candidate { score, lsn }));
            }
            #[cfg(feature = "semantic")]
            if reached.get() && seen.is_some() {
                walked_seen.insert(lsn);
            }
        }
        // Below, each index candidate costs 1 visit and a walked one costs none. So phase 2
        // reads at most `k` = the visits left plus the walked count. Every walked candidate
        // stays. Of the index candidates, only the best ones the visits left can pay for stay.
        let remaining = query.visits - visited;
        let walked = ranked.split_off(from_index);
        if remaining < ranked.len() {
            ranked.select_nth_unstable_by(remaining, |a, b| b.cmp(a));
            ranked.truncate(remaining);
        }
        ranked.extend(walked);
        #[cfg(feature = "semantic")]
        if query.order == SearchOrder::Hybrid {
            // Every candidate is read through the same checks. One the walk didn't read costs
            // a visit, as in relevance order. A vector candidate needs no query word.
            let (mut hits, mut bytes) = (Vec::new(), 0usize);
            let seen = seen.as_ref().map(|seen| (seen, &walked_seen));
            for lsn in self.fuse(id, &query.query, top, ranked, seen) {
                if lsn < walked_floor {
                    if visited == query.visits {
                        continue;
                    }
                    visited += 1;
                }
                let Some(frame) = reader.read_if(lsn, mine)? else { continue };
                let Some((hit, size)) = self.search_pick(&frame, view, |_| true)? else {
                    continue;
                };
                bytes = bytes.saturating_add(size);
                if bytes > query.max_bytes && !hits.is_empty() {
                    break;
                }
                hits.push(hit);
                if hits.len() == query.limit {
                    break;
                }
            }
            return Ok(SearchPage { hits: facts_first(hits), next: None });
        }
        // Heapify once. Only order the candidates we need to read.
        let mut ranked = BinaryHeap::from(ranked);
        let (mut hits, mut bytes) = (Vec::new(), 0usize);
        while let Some(Candidate { lsn, .. }) = ranked.pop() {
            // A walked record was counted when the walk read it. An index candidate needs a
            // visit. Without one it is skipped, and walked hits below it still count.
            if lsn <= indexed {
                if visited == query.visits {
                    continue;
                }
                visited += 1;
            }
            let Some(frame) = reader.read_if(lsn, mine)? else { continue };
            let found = |fields: &[&[u8]]| score(fields).is_some();
            let Some((hit, size)) = self.search_pick(&frame, view, found)? else { continue };
            bytes = bytes.saturating_add(size);
            if bytes > query.max_bytes && !hits.is_empty() {
                break;
            }
            hits.push(hit);
            if hits.len() == query.limit {
                break;
            }
        }
        Ok(SearchPage { hits: facts_first(hits), next: None })
    }

    /// The word ranking fused with the vector ranking for `text`, best first. Each list gives
    /// its top [`FUSE_DEPTH`]. A record scores `1 / (RRF_K + rank)` per list it is in, rank
    /// from 1. Ties go newest first. The constants are the usual ones, fixed before LoCoMo ran.
    ///
    /// With `seen`, the vector list holds only records the view sees: in the word index's
    /// owners or among the walked LSNs. So a hidden record takes no rank. `words` holds only
    /// visible records already.
    #[cfg(feature = "semantic")]
    fn fuse(
        &self,
        id: u32,
        text: &str,
        top: u64,
        mut words: Vec<Candidate>,
        seen: Option<(&crate::search_index::Seen, &HashSet<u64>)>,
    ) -> Vec<u64> {
        words.sort_unstable_by(|a, b| b.cmp(a));
        words.truncate(FUSE_DEPTH);
        let words: Vec<u64> = words.into_iter().map(|found| found.lsn).collect();
        // The query is embedded before the index lock is taken.
        let nearest = self.vectors.as_ref().and_then(|vectors| {
            let query = vectors.embedder().embed(text);
            let nearest = |keep: &dyn Fn(u64) -> bool| {
                vectors.with(|index| index.top(id, &query, top + 1, FUSE_DEPTH, keep))
            };
            match seen {
                None => nearest(&|_| true),
                // The word index's lock, then the vectors'. Nothing takes them the other way.
                Some((seen, walked)) => self
                    .indexer
                    .with(|index| {
                        nearest(&|lsn| walked.contains(&lsn) || index.sees(id, seen, lsn))
                    })
                    .flatten(),
            }
        });
        let mut fused: HashMap<u64, f64> = HashMap::new();
        for list in [words, nearest.unwrap_or_default()] {
            for (rank, lsn) in list.into_iter().enumerate() {
                *fused.entry(lsn).or_insert(0.0) += 1.0 / (RRF_K + rank as f64 + 1.0);
            }
        }
        let mut fused: Vec<Candidate> =
            fused.into_iter().map(|(lsn, score)| Candidate { score, lsn }).collect();
        fused.sort_unstable_by(|a, b| b.cmp(a));
        fused.into_iter().map(|found| found.lsn).collect()
    }

    /// Whether this engine has a model, so [`SearchOrder::Hybrid`] works.
    #[cfg(feature = "semantic")]
    pub fn semantic(&self) -> bool {
        self.vectors.is_some()
    }

    /// Reads 1 search candidate as a hit with its size, or None. A hidden turn is never
    /// inflated. A fact counts only while it is its key's current value. `found` says whether
    /// the record's text matches: turn content, or fact key and content. A record `view`
    /// doesn't see is None before its text is read.
    fn search_pick(
        &self,
        frame: &Frame,
        view: &dyn View,
        found: impl Fn(&[&[u8]]) -> bool,
    ) -> Result<Option<(Hit, usize)>> {
        // A fact counts only while it is its key's newest durable revision and not deleted,
        // checked when the walk reaches it. So a superseded value never shows. The index keeps
        // old revisions only for readers at the previous durable LSN, so a key changed during
        // the walk may be missing from this call, like any record written after it started.
        let current = |id: u32, key: &str, lsn: u64| -> Result<bool> {
            let state = lock(&self.state)?;
            let fact_key = (id, key.to_owned());
            let revs = state.facts.map.get(&fact_key);
            let newest = revs.and_then(|revs| visible(revs, self.tape.durable_lsn()).last());
            Ok(newest.is_some_and(|rev| {
                rev.lsn == lsn && rev.live() && !state.forgets.hides_fact(&fact_key, lsn)
            }))
        };
        let hit = match frame.header.kind {
            Kind::Turn => {
                // Parsed without inflating, checked, then inflated only when visible.
                let parsed = parse_turn(frame)?;
                if !view.session(parsed.agent_id, parsed.session_id)
                    || parsed.purged
                    || self.hides_turn(frame, &parsed)?
                {
                    return Ok(None);
                }
                let (agent, session, turn) = turn_parsed(frame, parsed)?;
                if !found(&[&turn.content]) {
                    return Ok(None);
                }
                Hit::Turn { agent, session, turn }
            }
            Kind::Fact => {
                let corrupt = |_| EngineError::rejected(ErrorKind::CorruptIndex);
                let header = crate::fact::header(&frame.payload).map_err(corrupt)?;
                // A husk has no text. A key `view` doesn't see is skipped before the decode.
                if header.purged || !view.key(&header.key) {
                    return Ok(None);
                }
                let fact = crate::fact::decode(&frame.payload).map_err(corrupt)?;
                let (id, lsn) = (frame.header.tenant_id, frame.header.lsn);
                let keep =
                    found(&[fact.key.as_bytes(), &fact.content]) && current(id, &fact.key, lsn)?;
                if !keep {
                    return Ok(None);
                }
                let rev = Rev::new(lsn, false);
                Hit::Fact(stored((rev, frame.header.commit_time_ns, fact)))
            }
            _ => return Ok(None),
        };
        let size = match &hit {
            Hit::Turn { turn, .. } => turn.content.len() + turn.meta.len(),
            Hit::Fact(fact) => fact.key.len() + fact.content.len() + fact.meta.len(),
        };
        Ok(Some((hit, size)))
    }

    /// Walks a tenant's turns and fact revisions newest first, each as written. Superseded
    /// revisions and deletes show too: it is the log, not the current state. Visits at most
    /// `query.visits` records; `next` resumes below them.
    pub fn records(&self, tenant: &str, query: RecordQuery) -> Result<RecordPage> {
        self.records_in(tenant, query, &Everything)
    }

    /// [`Engine::records`] over only what `view` sees.
    pub fn records_in(
        &self,
        tenant: &str,
        query: RecordQuery,
        view: &dyn View,
    ) -> Result<RecordPage> {
        let walk = Walk {
            before: query.before,
            limit: query.limit,
            max_bytes: query.max_bytes,
            visits: query.visits,
        };
        let wanted = |header: &Header| match query.kind {
            None => matches!(header.kind, Kind::Turn | Kind::Fact),
            Some(RecordKind::Turn) => header.kind == Kind::Turn,
            Some(RecordKind::Fact) => header.kind == Kind::Fact,
        };
        let (records, next) = self.newest_first(tenant, walk, wanted, |frame| {
            let corrupt = |_| EngineError::rejected(ErrorKind::CorruptIndex);
            let lsn = frame.header.lsn;
            // A hidden record is a placeholder with its kind, LSN and identifiers.
            let record = match frame.header.kind {
                Kind::Turn => {
                    let parsed = parse_turn(frame)?;
                    if !view.session(parsed.agent_id, parsed.session_id) {
                        return Ok(None);
                    }
                    if parsed.purged || self.hides_turn(frame, &parsed)? {
                        let (agent, session) = (parsed.agent_id.into(), parsed.session_id.into());
                        let turn = Turn::redacted(lsn, parsed.seq, parsed.purged);
                        Record::Turn { agent, session, turn }
                    } else {
                        let (agent, session, turn) = turn_parsed(frame, parsed)?;
                        Record::Turn { agent, session, turn }
                    }
                }
                Kind::Fact => {
                    let header = crate::fact::header(&frame.payload).map_err(corrupt)?;
                    if !view.key(&header.key) {
                        return Ok(None);
                    }
                    let key = header.key.clone();
                    let revision = self.fact_revision(frame, header)?;
                    Record::Fact { key, revision }
                }
                _ => return Ok(None),
            };
            // Every variable-length field counts, so `max_bytes` bounds all of a page's
            // variable bytes, not only content and meta.
            let size = match &record {
                Record::Turn { agent, session, turn } => {
                    agent.len() + session.len() + turn.content.len() + turn.meta.len()
                }
                Record::Fact { key, revision: rev } => {
                    key.len() + rev.agent.len() + rev.content.len() + rev.meta.len()
                }
            };
            Ok(Some((record, size)))
        })?;
        Ok(RecordPage { records, next })
    }

    /// Builds a fact frame's revision for `records` and `fact_history_before`. A forgotten or
    /// purged revision is a placeholder with its LSN and gets no full decode.
    fn fact_revision(&self, frame: &Frame, header: crate::fact::Header) -> Result<Revision> {
        let lsn = frame.header.lsn;
        if header.purged {
            return Ok(Revision::purged(lsn, header.tombstone));
        }
        if lock(&self.state)?.forgets.hides_fact(&(frame.header.tenant_id, header.key), lsn) {
            return Ok(Revision::redacted(lsn));
        }
        let fact = crate::fact::decode(&frame.payload)
            .map_err(|_| EngineError::rejected(ErrorKind::CorruptIndex))?;
        let Fact { content, meta, agent, tombstone, .. } = fact;
        let commit_time_ns = frame.header.commit_time_ns;
        Ok(Revision {
            lsn,
            commit_time_ns,
            agent,
            deleted: tombstone,
            content,
            meta,
            redacted: false,
            purged: false,
        })
    }

    /// The newest-first walk `search`, `records` and `fact_history_before` share, so they
    /// cannot drift. It reads the tenant's records below `before` at the snapshot other
    /// readers use.
    ///
    /// `wanted` filters frames by header. A frame of another tenant, or one `wanted` rejects,
    /// costs a 40-byte header read and gets no CRC check. So a flipped bit in a wanted frame's
    /// tenant or kind can drop it from `records` and `search` with no error. `window`, the fact
    /// reads and `atticdb verify` read in full and still catch it. `pick` keeps a wanted record
    /// as an item with its size, or skips it.
    ///
    /// Every LSN the walk visits counts toward `visits`, other tenants' records and skipped
    /// kinds included. The first item is kept even when it alone passes `max_bytes`. `next`
    /// says where the next page starts:
    /// - after an item over `max_bytes`: its LSN + 1, so that item comes first;
    /// - after `limit` items: the last item's LSN;
    /// - after `visits` LSNs: the lowest LSN visited. So a page can be empty while `next` is set.
    ///
    /// The last 2 give None when no LSN is left below.
    fn newest_first<T>(
        &self,
        tenant: &str,
        walk: Walk,
        wanted: impl Fn(&Header) -> bool,
        mut pick: impl FnMut(&Frame) -> Result<Option<(T, usize)>>,
    ) -> Result<(Vec<T>, Option<u64>)> {
        if walk.limit == 0 || walk.visits == 0 {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let Some((state, snapshot, id)) = self.fact_snapshot(tenant)? else {
            return Ok((Vec::new(), None));
        };
        // Release the state lock before any tape read.
        drop(state);
        let top = walk.before.map_or(snapshot, |before| before.saturating_sub(1).min(snapshot));
        let (mut items, mut bytes, mut reader) = (Vec::new(), 0usize, self.tape.reader());
        for lsn in (1..=top).rev().take(walk.visits) {
            // A kept frame passes its CRC check, so its header is the one this filter saw.
            let mine = |header: &Header| header.tenant_id == id && wanted(header);
            let Some(frame) = reader.read_if(lsn, mine)? else { continue };
            let Some((item, size)) = pick(&frame)? else { continue };
            bytes = bytes.saturating_add(size);
            if bytes > walk.max_bytes && !items.is_empty() {
                return Ok((items, Some(lsn + 1)));
            }
            items.push(item);
            if items.len() == walk.limit {
                return Ok((items, Some(lsn).filter(|&lsn| lsn > 1)));
            }
        }
        let low = top.saturating_sub(walk.visits as u64);
        Ok((items, (low > 0).then_some(low + 1)))
    }

    /// Lists a tenant's sessions that have a published turn, in byte order of agent, then
    /// session, with totals over all of them.
    ///
    /// `turns` counts published turns. The writer publishes after the sync, so a counted turn
    /// is durable. `window`, `records` and `search` can read it a few microseconds after it is
    /// counted.
    ///
    /// It makes 1 pass over the session index under the state lock. A max-heap keeps the
    /// `limit` smallest keys above the cursor. That is O(sessions) time and O(limit) memory.
    /// The index holds every tenant's sessions, so the pass covers them all. Writers wait for
    /// this pass. A first page over 100,000 sessions holds the lock about 1 to 4 ms at limit
    /// 100 to 1,000. A page after a cursor costs about 1.5x that. At the default cap of
    /// 1,000,000 sessions, a first page holds it about 25 to 30 ms. All figures are from
    /// release mode on an Apple M4.
    pub fn sessions(&self, tenant: &str, query: SessionQuery) -> Result<SessionPage> {
        self.sessions_in(tenant, query, &Everything)
    }

    /// [`Engine::sessions`] over only the sessions `view` sees, totals included.
    pub fn sessions_in(
        &self,
        tenant: &str,
        query: SessionQuery,
        view: &dyn View,
    ) -> Result<SessionPage> {
        if query.limit == 0 {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let state = lock(&self.state)?;
        // Read after the lock, as windows do. Publication can run ahead of it, so a count may
        // include a turn above it. A forget pinned to it then hides less, never more.
        let as_of_lsn = self.tape.durable_lsn();
        let Some(id) = state.tenants.get(tenant) else {
            return Ok(SessionPage { as_of_lsn, ..SessionPage::default() });
        };
        let after = query.after.as_ref().map(|(agent, session)| (agent.as_str(), session.as_str()));
        let mut page = SessionPage { as_of_lsn, ..SessionPage::default() };
        let (mut smallest, mut more) = (BinaryHeap::new(), false);
        for (Key(owner, agent, session), entry) in &state.index.sessions {
            // `len` counts published turns. A session with only reserved ones is skipped.
            if *owner != id || entry.len == 0 || !view.session(agent, session) {
                continue;
            }
            page.total_sessions += 1;
            page.total_turns = page.total_turns.saturating_add(entry.len);
            let key = (agent.as_str(), session.as_str());
            if after.is_some_and(|after| key <= after) {
                continue;
            }
            if smallest.len() < query.limit {
                smallest.push((key, entry.len));
                continue;
            }
            more = true;
            if let Some(mut largest) = smallest.peek_mut() {
                if key < largest.0 {
                    *largest = (key, entry.len);
                }
            }
        }
        let sessions = smallest.into_sorted_vec().into_iter();
        page.sessions = sessions
            .map(|((agent, session), turns)| {
                let key = Key(id, agent.to_owned(), session.to_owned());
                let forgotten_up_to = state.forgets.session_cutoff(&key);
                let Key(_, agent, session) = key;
                SessionInfo { agent, session, turns, forgotten_up_to }
            })
            .collect();
        if more {
            page.next = page.sessions.last().map(|last| (last.agent.clone(), last.session.clone()));
        }
        Ok(page)
    }

    /// Reads 1 page of a tenant's export: facts first, file refs included, keys in byte
    /// order. Then sessions in byte order of agent, then session, each by seq.
    ///
    /// The first page pins `at` to the durable LSN. Later pages pass it back, so every page
    /// reads the same state. Turns past `at` are left out. Forgets apply at the current state
    /// (D45). A forgotten fact is left out, and a forgotten turn is a placeholder. A key
    /// whose revision at `at` was trimmed gives `Conflict`. Reads use the hot cache but never
    /// insert into it, so an export doesn't evict agents' recent turns.
    pub fn export(&self, tenant: &str, query: ExportQuery) -> Result<ExportPage> {
        self.export_in(tenant, query, &Everything)
    }

    /// [`Engine::export`] over only what `view` sees. `next` names a visible entry, or none.
    pub fn export_in(
        &self,
        tenant: &str,
        query: ExportQuery,
        view: &dyn View,
    ) -> Result<ExportPage> {
        let durable = self.tape.durable_lsn();
        let at = query.at.unwrap_or(durable);
        if query.max_items == 0 || at > durable {
            return Err(EngineError::rejected(ErrorKind::InvalidInput));
        }
        let id = lock(&self.state)?.tenants.get(tenant);
        let Some(id) = id else {
            return Ok(ExportPage { at, ..ExportPage::default() });
        };
        let (max_bytes, max_items) = (query.max_bytes, query.max_items);
        let mut fill = Fill { at, entries: Vec::new(), bytes: 0, max_bytes, max_items };
        let start = query.after.unwrap_or(ExportPos::Fact { key: String::new() });
        let (agent, session, seq) = match start {
            ExportPos::Fact { key } => match self.export_facts(id, key, &mut fill, view)? {
                Some(next) => return Ok(ExportPage { at, entries: fill.entries, next }),
                None => (String::new(), String::new(), 0),
            },
            ExportPos::Turn { agent, session, seq } => (agent, session, seq),
        };
        let next = self.export_turns(tenant, id, (agent, session, seq), &mut fill, view)?;
        Ok(ExportPage { at, entries: fill.entries, next })
    }

    /// Fills facts from `key` on. `Some(next)` when the page is full, None when the facts ran
    /// out first. Holds the state lock for at most 1,024 keys at a time, as `fact_list` does.
    fn export_facts(
        &self,
        id: u32,
        key: String,
        fill: &mut Fill,
        view: &dyn View,
    ) -> Result<Option<Option<ExportPos>>> {
        let mut from = Bound::Included((id, key));
        loop {
            let (picks, last) = {
                let state = lock(&self.state)?;
                let (mut picks, mut last) = (Vec::new(), None);
                for (fact_key, revs) in state.facts.map.range((from, Bound::Unbounded)).take(1024) {
                    if fact_key.0 != id {
                        break;
                    }
                    last = Some(fact_key);
                    if !view.key(&fact_key.1) {
                        continue;
                    }
                    let Some(rev) = visible(revs, fill.at).last() else {
                        // The revision at `at` may be one the index no longer holds.
                        if revs.dropped {
                            return Err(EngineError::rejected(ErrorKind::Conflict));
                        }
                        continue;
                    };
                    if rev.live() && !state.forgets.hides_fact(fact_key, rev.lsn) {
                        picks.push((fact_key.1.clone(), *rev));
                    }
                }
                (picks, last.cloned())
            };
            let Some(last) = last else { return Ok(None) };
            for (i, (key, rev)) in picks.iter().enumerate() {
                let (mut read, _) = self.read_facts(id, [(key.as_str(), *rev)], usize::MAX)?;
                let fact = read.pop().ok_or_else(|| EngineError::rejected(ErrorKind::CorruptIndex));
                fill.push(ExportEntry::Fact(stored(fact?)));
                if fill.full() {
                    let next = match picks.get(i + 1) {
                        Some((key, _)) => Some(ExportPos::Fact { key: key.clone() }),
                        None => self.after_fact(id, key, view)?,
                    };
                    return Ok(Some(next));
                }
            }
            from = Bound::Excluded(last);
        }
    }

    /// The export position after fact `key`: the next key `view` sees, else the first session
    /// it sees. Holds the state lock for at most 1,024 keys at a time.
    fn after_fact(&self, id: u32, key: &str, view: &dyn View) -> Result<Option<ExportPos>> {
        let mut from = Bound::Excluded((id, key.to_owned()));
        loop {
            let (found, last) = {
                let state = lock(&self.state)?;
                let keys = state.facts.map.range((from, Bound::Unbounded)).take(1024);
                let (mut found, mut last) = (None, None);
                for ((owner, key), _) in keys {
                    if *owner != id {
                        last = None;
                        break;
                    }
                    last = Some(key.clone());
                    if view.key(key) {
                        found = Some(key.clone());
                        break;
                    }
                }
                (found, last)
            };
            if let Some(key) = found {
                return Ok(Some(ExportPos::Fact { key }));
            }
            let Some(last) = last else { break };
            from = Bound::Excluded((id, last));
        }
        self.after_session(id, ("", ""), true, view)
    }

    /// The first turn of the first session `view` sees at or after `from`, or after it.
    fn after_session(
        &self,
        id: u32,
        from: (&str, &str),
        inclusive: bool,
        view: &dyn View,
    ) -> Result<Option<ExportPos>> {
        let first = self.sessions_from(id, from, inclusive, 1, view)?.into_iter().next();
        Ok(first.map(|(agent, session, _)| ExportPos::Turn { agent, session, seq: 1 }))
    }

    /// Fills turns from `(agent, session, seq)` on. Returns the next position when the page is
    /// full, None when the turns ran out first.
    fn export_turns(
        &self,
        tenant: &str,
        id: u32,
        (agent, session, seq): (String, String, u64),
        fill: &mut Fill,
        view: &dyn View,
    ) -> Result<Option<ExportPos>> {
        let (mut from, mut inclusive) = ((agent, session), true);
        // 1 more than a page can fill, so the one after the last filled is known.
        let limit = fill.max_items.saturating_add(1);
        loop {
            let batch = self.sessions_from(id, (&from.0, &from.1), inclusive, limit, view)?;
            for (i, (agent, session, len)) in batch.iter().enumerate() {
                let start = match inclusive && (agent, session) == (&from.0, &from.1) {
                    true => seq.max(1),
                    false => 1,
                };
                if start > *len {
                    continue;
                }
                let scope = Scope {
                    tenant: tenant.to_owned(),
                    agent: agent.clone(),
                    session: session.clone(),
                };
                let query =
                    WindowQuery::Since { seq: start, limit: fill.max_items - fill.entries.len() };
                let room = fill.max_bytes.saturating_sub(fill.bytes);
                let window = self.window_at(&scope, query, room, Some(fill.at))?;
                let mut last = 0;
                for turn in window.turns {
                    last = turn.seq;
                    fill.push(ExportEntry::Turn {
                        agent: agent.clone(),
                        session: session.clone(),
                        turn,
                    });
                }
                if !fill.full() {
                    continue;
                }
                if last < *len {
                    let (agent, session) = (agent.clone(), session.clone());
                    return Ok(Some(ExportPos::Turn { agent, session, seq: last + 1 }));
                }
                return match batch.get(i + 1) {
                    Some((agent, session, _)) => {
                        let (agent, session) = (agent.clone(), session.clone());
                        Ok(Some(ExportPos::Turn { agent, session, seq: 1 }))
                    }
                    None => self.after_session(id, (agent, session), false, view),
                };
            }
            if batch.len() < limit {
                return Ok(None);
            }
            if let Some((agent, session, _)) = batch.into_iter().last() {
                (from, inclusive) = ((agent, session), false);
            }
        }
    }

    /// The `limit` smallest sessions of tenant `id` that have a published turn and that `view`
    /// sees, with their turn counts. They start at `from`, or after it when not `inclusive`. It makes 1 pass over
    /// the session index under the state lock, as `sessions` does.
    fn sessions_from(
        &self,
        id: u32,
        from: (&str, &str),
        inclusive: bool,
        limit: usize,
        view: &dyn View,
    ) -> Result<Vec<(String, String, u64)>> {
        let state = lock(&self.state)?;
        let mut smallest = BinaryHeap::new();
        for (Key(owner, agent, session), entry) in &state.index.sessions {
            let key = (agent.as_str(), session.as_str());
            let skip = *owner != id || entry.len == 0 || key < from || (!inclusive && key == from);
            if skip || !view.session(agent, session) {
                continue;
            }
            if smallest.len() < limit {
                smallest.push((key, entry.len));
            } else if let Some(mut largest) = smallest.peek_mut() {
                if key < largest.0 {
                    *largest = (key, entry.len);
                }
            }
        }
        let sorted = smallest.into_sorted_vec().into_iter();
        Ok(sorted
            .map(|((agent, session), len)| (agent.to_owned(), session.to_owned(), len))
            .collect())
    }

    /// True when a forget hides this turn frame. Uses the header's tenant id (I11).
    fn hides_turn(&self, frame: &Frame, parsed: &ParsedTurn<'_>) -> Result<bool> {
        let state = lock(&self.state)?;
        let forgets = &state.forgets;
        let (tenant, lsn) = (frame.header.tenant_id, frame.header.lsn);
        if forgets.hides_lsn(tenant, lsn) {
            return Ok(true);
        }
        if forgets.sessions.is_empty() {
            return Ok(false);
        }
        let key = Key(tenant, parsed.agent_id.to_owned(), parsed.session_id.to_owned());
        Ok(forgets.hides_turn(&key, lsn))
    }

    /// Takes the state lock, then the durable snapshot readers use, and resolves the tenant.
    fn fact_snapshot(&self, tenant: &str) -> Result<Option<(MutexGuard<'_, State>, u64, u32)>> {
        let state = lock(&self.state)?;
        let snapshot = self.tape.durable_lsn();
        Ok(state.tenants.get(tenant).map(|id| (state, snapshot, id)))
    }

    /// Reads frames until `max_bytes` would pass, keeping the first; counts the cut read too.
    fn read_facts<'k>(
        &self,
        tenant: u32,
        revs: impl IntoIterator<Item = (&'k str, Rev)>,
        max_bytes: usize,
    ) -> Result<(Vec<ReadFact>, bool)> {
        let corrupt = || EngineError::rejected(ErrorKind::CorruptIndex);
        let (mut read, mut bytes, mut reader) = (Vec::new(), 0usize, self.tape.reader());
        for (key, rev) in revs {
            self.fact_reads.fetch_add(1, Ordering::Relaxed);
            let frame = reader.read(rev.lsn)?.ok_or_else(corrupt)?;
            let fact = crate::fact::decode(&frame.payload).map_err(|_| corrupt())?;
            if frame.header.kind != Kind::Fact
                || frame.header.tenant_id != tenant
                || fact.key != key
                || fact.tombstone != rev.deleted
            {
                return Err(corrupt());
            }
            bytes = bytes.saturating_add(
                key.len() + fact.agent.len() + fact.content.len() + fact.meta.len(),
            );
            if bytes > max_bytes && !read.is_empty() {
                return Ok((read, true));
            }
            read.push((rev, frame.header.commit_time_ns, fact));
        }
        Ok((read, false))
    }

    /// Plans a purge (0011): every durable turn and fact revision a forget hides, that is not
    /// a husk yet, by segment and offset. The plan uses the readers' own checks, so I10 and
    /// I11 decide it. Returns the plan, its record count, the durable LSN it covers and the
    /// header of the record there.
    pub(crate) fn purge_plan(
        &self,
    ) -> Result<(crate::purge::Plan, u64, u64, Option<crate::vector_file::Mark>)> {
        let corrupt = || EngineError::rejected(ErrorKind::CorruptIndex);
        let target = self.tape.durable_lsn();
        let (mut plan, mut records) = (crate::purge::Plan::new(), 0);
        let mut reader = self.tape.reader();
        let mut mark = None;
        if target > 0 {
            reader.read_if(target, |header| {
                mark = Some(crate::vector_file::Mark::of(header));
                false
            })?;
        }
        let none = {
            let forgets = &lock(&self.state)?.forgets;
            forgets.sessions.is_empty() && forgets.keys.is_empty() && forgets.lsns.is_empty()
        };
        if none {
            return Ok((plan, 0, target, mark));
        }
        for lsn in 1..=target {
            let wanted = |header: &Header| matches!(header.kind, Kind::Turn | Kind::Fact);
            let Some(frame) = reader.read_if(lsn, wanted)? else { continue };
            let hidden = match frame.header.kind {
                Kind::Turn => {
                    let parsed = parse_turn(&frame)?;
                    !parsed.purged && self.hides_turn(&frame, &parsed)?
                }
                _ => {
                    let header = crate::fact::header(&frame.payload).map_err(|_| corrupt())?;
                    let key = (frame.header.tenant_id, header.key);
                    !header.purged && lock(&self.state)?.forgets.hides_fact(&key, lsn)
                }
            };
            if hidden {
                let (segment, offset) = self.tape.locate(lsn)?.ok_or_else(corrupt)?;
                plan.entry(segment).or_default().insert(offset, frame.header);
                records += 1;
            }
        }
        Ok((plan, records, target, mark))
    }

    /// Waits for the checkpoint worker to install a snapshot. Never runs checkpoint I/O on the writer.
    pub fn checkpoint(&self) -> Result<u64> {
        self.worker.flush()
    }

    /// Returns published memory, checkpoint, and query counters.
    pub fn metrics(&self) -> Result<Metrics> {
        let tape_index = self.tape.index_stats()?;
        let (search_index_lsn, search_index_bytes, search_index_terms, search_index_stopped) = self
            .indexer
            .with(|index| (index.lsn, index.bytes, index.terms, index.stopped.clone()))
            .ok_or_else(|| EngineError::rejected(ErrorKind::Poisoned))?;
        let hot = self.hot.counts();
        #[cfg(feature = "semantic")]
        let vectors = match &self.vectors {
            Some(vectors) => vectors
                .with(|index| {
                    let (lsn, records, bytes) = (index.lsn, index.records, index.bytes);
                    let searches = index.searches.load(Ordering::Relaxed);
                    let rescored = index.rescored.load(Ordering::Relaxed);
                    let why = (index.stopped.clone(), index.rebuilt.clone());
                    (lsn, records, bytes, why.0, why.1, searches, rescored)
                })
                .ok_or_else(|| EngineError::rejected(ErrorKind::Poisoned))?,
            None => (0, 0, 0, Some("off".to_owned()), None, 0, 0),
        };
        let state = lock(&self.state)?;
        Ok(Metrics {
            durable_lsn: self.tape.durable_lsn(),
            tape_index,
            hot_page_bytes: state.index.hot_bytes,
            dedup_entries: state.dedup.entries.len(),
            dedup_window_effective: state.dedup.effective_window(),
            checkpoint_watermark: state.watermark,
            checkpoint_files: state.chain.len(),
            checkpoint_saves: state.checkpoint_saves,
            checkpoint_buffer_peak_bytes: state.checkpoint_buffer_peak,
            checkpoint_pending_bytes: state.bytes.saturating_sub(state.checkpoint_bytes),
            writer_groups: self.tape.group_stats().0,
            writer_group_requests: self.tape.group_stats().1,
            writer_stages: self.tape.stage_times(),
            superblock_installs: self.tape.superblock_installs(),
            spare_fills_skipped: self.tape.spare_fills_skipped(),
            replayed_records: state.replayed,
            checkpoint_warnings: state.warnings,
            checkpoint_snapshot_lock_ns: state.snapshot_lock_ns,
            checkpoint_state_lock_ns: state.checkpoint_lock_ns,
            window_reads: self.reads.load(Ordering::Relaxed),
            tenants: state.tenants.entries.len(),
            fact_reads: self.fact_reads.load(Ordering::Relaxed),
            facts: state.facts.map.len(),
            fact_revisions: state.facts.revisions,
            manifest_version: self.manifest_version,
            compressing: self.compress.is_some(),
            compressed_turns: self.compressed_turns.load(Ordering::Relaxed),
            search_index_lsn,
            search_index_bytes,
            search_index_terms,
            search_index_stopped,
            hot_cache_bytes: hot.bytes,
            hot_cache_hits: hot.hits,
            hot_cache_misses: hot.misses,
            hot_cache_dropped: hot.dropped,
            forgotten_sessions: state.forgets.sessions.len(),
            forgotten_fact_keys: state.forgets.keys.len(),
            forgotten_lsns: state.forgets.lsns.len(),
            forgets_unpurged: self.unpurged.map(|n| n + state.forgets_published),
            #[cfg(feature = "semantic")]
            vector_index_lsn: vectors.0,
            #[cfg(feature = "semantic")]
            vector_index_records: vectors.1,
            #[cfg(feature = "semantic")]
            vector_index_bytes: vectors.2,
            #[cfg(feature = "semantic")]
            vector_index_stopped: vectors.3,
            #[cfg(feature = "semantic")]
            vector_index_rebuilt: vectors.4,
            #[cfg(feature = "semantic")]
            vector_index_searches: vectors.5,
            #[cfg(feature = "semantic")]
            vector_index_rows_rescored: vectors.6,
            #[cfg(feature = "semantic")]
            vector_index_dot_kernel: atticdb_sys::dot_i8_kernel(),
        })
    }
}

/// One queued simulation append. Finish it only after stepping its engine.
#[cfg(feature = "sim")]
pub struct SimAppend<'a> {
    engine: &'a Engine,
    _pin: Pin<'a>,
    count: u64,
    reply: std::sync::mpsc::Receiver<atticdb_tape::WriteResult>,
}
#[cfg(feature = "sim")]
impl std::fmt::Debug for SimAppend<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimAppend").field("count", &self.count).finish_non_exhaustive()
    }
}
#[cfg(feature = "sim")]
impl SimAppend<'_> {
    /// Receives the post-publication receipt without reading the tape.
    pub fn finish(self) -> Result<Appended> {
        let reply = self
            .reply
            .recv()
            .map_err(|_| EngineError {
                kind: ErrorKind::Poisoned,
                outcome: atticdb_tape::Outcome::Unknown,
            })?
            .map_err(EngineError::write)?;
        match reply {
            Committed::Durable { txn, last_lsn, reply, .. } => {
                self.engine.receipt(self.count, txn, last_lsn, &reply, false)
            }
        }
    }
}

enum Start<'a> {
    Cached(Committed),
    /// The tenant's id, the creation guard, and whether the retry key has a receipt that
    /// isn't published yet.
    Write(Option<u32>, Option<std::sync::MutexGuard<'a, ()>>, bool),
}

/// Encodes a fact payload and its retry digest. Returns the key for the retry scope.
fn fact_payload(
    fact: NewFact,
    tombstone: bool,
    idem_key: Option<&str>,
) -> Result<(String, Vec<u8>, Option<Digest>)> {
    let NewFact { key, content, meta, agent } = fact;
    let idem = idem_key.map(str::to_owned);
    let fact = Fact { key, content, meta, agent, source_refs: vec![], idem_key: idem, tombstone };
    let payload = crate::fact::encode(&fact)?;
    let digest = idem_key.map(|_| digest([payload.as_slice()]));
    Ok((fact.key, payload, digest))
}

/// One queued simulation fact write. Finish it only after stepping its engine.
#[cfg(feature = "sim")]
#[derive(Debug)]
pub struct SimFact<'a> {
    engine: &'a Engine,
    reply: std::sync::mpsc::Receiver<atticdb_tape::WriteResult>,
}
#[cfg(feature = "sim")]
impl SimFact<'_> {
    /// Receives the post-publication receipt without reading the tape.
    pub fn finish(self) -> Result<FactWritten> {
        let reply = self.reply.recv().map_err(|_| EngineError {
            kind: ErrorKind::Poisoned,
            outcome: atticdb_tape::Outcome::Unknown,
        })?;
        self.engine.fact_written(reply.map_err(EngineError::write)?, false)
    }
}

/// Encodes a forget payload and its retry digest. Rejects what prepare would reject.
fn forget_payload(
    selector: &Selector,
    idem_key: Option<&str>,
    up_to_lsn: Option<u64>,
) -> Result<(Vec<u8>, Option<Digest>)> {
    let empty = matches!(selector, Selector::Lsns(lsns) if lsns.is_empty() || lsns.contains(&0));
    if empty || up_to_lsn == Some(0) {
        return Err(EngineError::rejected(ErrorKind::InvalidInput));
    }
    let idem = idem_key.map(str::to_owned);
    let forget = crate::forget::Forget { selector: selector.clone(), idem_key: idem, up_to_lsn };
    let payload = crate::forget::encode(&forget)?;
    let digest = idem_key.map(|_| digest([payload.as_slice()]));
    Ok((payload, digest))
}

/// One queued simulation forget. Finish it only after stepping its engine.
#[cfg(feature = "sim")]
#[derive(Debug)]
pub struct SimForget<'a> {
    engine: &'a Engine,
    up_to_lsn: Option<u64>,
    reply: std::sync::mpsc::Receiver<atticdb_tape::WriteResult>,
}
#[cfg(feature = "sim")]
impl SimForget<'_> {
    /// Receives the post-publication receipt without reading the tape.
    pub fn finish(self) -> Result<Forgotten> {
        let reply = self.reply.recv().map_err(|_| EngineError {
            kind: ErrorKind::Poisoned,
            outcome: atticdb_tape::Outcome::Unknown,
        })?;
        self.engine.forgotten(reply.map_err(EngineError::write)?, false, self.up_to_lsn)
    }
}

/// A fact frame read for a revision, with its commit time.
type ReadFact = (Rev, u64, Fact);

/// An export page being filled, with its bounds.
struct Fill {
    at: u64,
    entries: Vec<ExportEntry>,
    /// Content and meta bytes so far.
    bytes: usize,
    max_bytes: usize,
    max_items: usize,
}
impl Fill {
    fn push(&mut self, entry: ExportEntry) {
        let size = match &entry {
            ExportEntry::Fact(fact) => fact.content.len() + fact.meta.len(),
            ExportEntry::Turn { turn, .. } => turn.content.len() + turn.meta.len(),
        };
        self.bytes = self.bytes.saturating_add(size);
        self.entries.push(entry);
    }
    /// True once the page holds `max_items` entries, or its bytes passed `max_bytes`.
    fn full(&self) -> bool {
        self.entries.len() >= self.max_items || self.bytes > self.max_bytes
    }
}

/// The bounds of a newest-first walk, from a search or a records query.
struct Walk {
    before: Option<u64>,
    limit: usize,
    max_bytes: usize,
    visits: usize,
}

/// Parses a turn frame's identifiers without inflating its content.
fn parse_turn(frame: &Frame) -> Result<ParsedTurn<'_>> {
    decode_ref(&frame.payload).map_err(|_| EngineError::rejected(ErrorKind::CorruptIndex))
}

/// Builds a parsed turn's agent, session and turn. Inflates version 2 content.
fn turn_parsed(frame: &Frame, parsed: ParsedTurn<'_>) -> Result<(String, String, Turn)> {
    let corrupt = |_| EngineError::rejected(ErrorKind::CorruptIndex);
    let turn = Turn {
        lsn: frame.header.lsn,
        seq: parsed.seq,
        commit_time_ns: frame.header.commit_time_ns,
        role: parsed.role,
        content: parsed.content.bytes().map_err(corrupt)?.into_owned(),
        meta: parsed.meta.to_vec(),
        redacted: false,
        purged: false,
    };
    Ok((parsed.agent_id.to_owned(), parsed.session_id.to_owned(), turn))
}

impl Hit {
    /// The record's LSN.
    pub fn lsn(&self) -> u64 {
        match self {
            Self::Turn { turn, .. } => turn.lsn,
            Self::Fact(fact) => fact.lsn,
        }
    }
}

/// Each distinct word ranked search scores, paired with its optional singular.
pub fn ranked_terms(query: &str) -> Vec<(String, Option<String>)> {
    crate::rank::query_words(query)
        .into_iter()
        .map(|word| {
            let stem = singular(&word);
            (word, stem)
        })
        .collect()
}

/// Harman's S-stemmer, as Lucene's `EnglishMinimalStemmer` implements it: plurals only.
/// `keys` gives `key` and `policies` gives `policy`. None when the word is unchanged.
fn singular(word: &str) -> Option<String> {
    let (b, n) = (word.as_bytes(), word.len());
    if n < 3 || b[n - 1] != b's' {
        return None;
    }
    match b[n - 2] {
        b'u' | b's' => None,
        b'e' if n > 3 && b[n - 3] == b'i' && !matches!(b[n - 4], b'a' | b'e') => {
            Some(format!("{}y", &word[..n - 3]))
        }
        b'e' if matches!(b[n - 3], b'i' | b'a' | b'o' | b'e') => None,
        _ => Some(word[..n - 1].to_owned()),
    }
}

fn stored((rev, commit_time_ns, fact): ReadFact) -> StoredFact {
    let Fact { key, agent, content, meta, .. } = fact;
    StoredFact { key, lsn: rev.lsn, commit_time_ns, agent, content, meta }
}

struct Pin<'a> {
    engine: &'a Engine,
    key: Key,
    active: bool,
}
impl Drop for Pin<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Ok(mut state) = self.engine.state.lock() {
            if let Some(entry) = state.index.sessions.get_mut(&self.key) {
                entry.pins = entry.pins.saturating_sub(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use atticdb_tape::sim::SimClock;
    use atticdb_tape::{CommittedRecord, SimDisk, StateMachine, TapeOptions};
    use std::sync::mpsc;
    use std::time::Duration;

    /// A forget that commits, then fails to publish, still deletes a vector index no model
    /// maintains. Its vectors may cover what the forget hides.
    #[test]
    fn a_forget_that_fails_after_its_commit_still_drops_the_vector_index() {
        let hook = Arc::new(atticdb_tape::HookIo::sim(9));
        let io: Arc<dyn Io> = hook.clone();
        let opts = EngineOptions {
            checkpoint_interval: Duration::from_secs(3600),
            checkpoint_bytes: u64::MAX,
            ..EngineOptions::default()
        };
        let engine =
            Engine::open_with(io.clone(), Arc::new(SimClock::default()), "db", opts).unwrap();
        let scope = Scope { tenant: "t".into(), agent: "a".into(), session: "s".into() };
        let turn =
            NewTurn { role: Role::User, content: b"we picked postgres".to_vec(), meta: vec![] };
        engine.append(&scope, vec![turn], None).unwrap();
        let file = Path::new("db").join(VECTORS_FILE);
        let handle = io.create(&file).unwrap();
        io.write_at(handle, 0, b"vectors of every turn").unwrap();
        io.close(handle).unwrap();
        // The forget's segment sync commits it. Its publication fails right after.
        let (armed, state) = (Arc::new(AtomicBool::new(true)), engine.state.clone());
        hook.add(move |op, next| {
            let done = next();
            if matches!(op, atticdb_tape::Op::SyncData(_))
                && op.is_segment()
                && armed.swap(false, Ordering::SeqCst)
            {
                state.lock().unwrap().fail(EngineError::rejected(ErrorKind::CorruptIndex));
            }
            done
        });
        let selector = Selector::Session { agent: "a".into(), session: "s".into() };
        let error = engine.forget("t", selector, None, None).unwrap_err();
        assert_eq!(error.outcome, atticdb_tape::Outcome::Committed, "{error:?}");
        assert!(!io.exists(&file).unwrap());
    }

    /// A purged write's entry has no digest. A retry the tape answers carries the stored turn
    /// count in its reply, so the receipt keeps the original seqs whatever the retry's size.
    #[test]
    fn a_purged_retry_reply_carries_the_original_turn_count() {
        use crate::dedup::{DedupKey, Entry, Scope as Retry};
        use atticdb_tape::{Prepare, PreparedBatch};
        let opts = EngineOptions::default();
        let mut state = State::new(&opts);
        state.tenants.insert("t", 1, 1, 10_000).unwrap();
        (state.published_lsn, state.txn) = (4, 1);
        let mut reply = 1u64.to_le_bytes().to_vec();
        reply.extend_from_slice(&3u32.to_le_bytes());
        let committed = Committed::Durable { txn: 1, first_lsn: 1, last_lsn: 4, reply };
        let key = DedupKey(1, Retry::Session("s".into()), "k".into());
        state.dedup.insert(Entry::digestless(key, committed));
        let disk = Arc::new(SimDisk::new(3));
        let shared = Arc::new(Mutex::new(state));
        let mut machine = Machine::new(shared, disk.clone(), "db".into(), opts.clone()).unwrap();
        let turn = NewTurn { role: Role::User, content: b"new".to_vec(), meta: vec![] };
        let content = encode("a", "s", 0, &turn, Some("k")).unwrap();
        let record = RecordInput { kind: Kind::Turn, tenant_id: 1, content };
        let mut batch = PreparedBatch::new(vec![record; 5], Durability::Durable).unwrap();
        let Prepare::Reply(Committed::Durable { txn, last_lsn, reply, .. }) =
            machine.prepare(&mut batch)
        else {
            panic!("a purged retry key is answered, never written");
        };
        assert_eq!(reply.len(), 13, "seq, turn count, then the cached marker");
        let engine = Engine::open_with(disk, Arc::new(SimClock::default()), "other", opts);
        let receipt = engine.unwrap().receipt(5, txn, last_lsn, &reply, false).unwrap();
        let expected =
            Appended { txn: 1, first_lsn: 2, last_lsn: 4, seqs: vec![1, 2, 3], deduplicated: true };
        assert_eq!(receipt, expected, "the tenant record at LSN 1 is not a turn");
    }

    #[test]
    fn health_never_waits_and_failures_override_read_only() {
        enum Failure {
            None,
            Publication,
            Lock,
        }
        for (case, read_only, failure, expected) in [
            ("healthy", false, Failure::None, Health::Ok),
            ("read-only", true, Failure::None, Health::ReadOnly),
            ("publication failure beats read-only", true, Failure::Publication, Health::Poisoned),
            ("poisoned lock beats read-only", true, Failure::Lock, Health::Poisoned),
        ] {
            let io = Arc::new(SimDisk::new(0));
            let opts = EngineOptions {
                tape: TapeOptions {
                    segment_size: 64 * 1024,
                    free_space_floor: Some(4096),
                    ..TapeOptions::default()
                },
                checkpoint_interval: Duration::from_secs(3600),
                checkpoint_bytes: u64::MAX,
                ..EngineOptions::default()
            };
            let engine =
                Engine::open_with(io.clone(), Arc::new(SimClock::default()), "db", opts.clone())
                    .unwrap();
            if read_only {
                io.set_capacity(0).unwrap();
                let error = engine
                    .append(
                        &Scope { tenant: "t".into(), agent: "a".into(), session: "s".into() },
                        vec![NewTurn { role: Role::User, content: vec![1], meta: vec![] }],
                        None,
                    )
                    .unwrap_err();
                assert_eq!(error.outcome, atticdb_tape::Outcome::NotCommitted, "{case}");
            }
            match failure {
                Failure::None => {}
                Failure::Publication => {
                    let mut machine =
                        Machine::new(engine.state.clone(), io, "db".into(), opts).unwrap();
                    machine.publish(&[CommittedRecord {
                        lsn: 1,
                        txn: 1,
                        kind: Kind::Fact,
                        tenant_id: 1,
                        commit_time_ns: 1,
                        payload: Arc::from([]),
                    }]);
                    assert!(engine.state.lock().unwrap().failure.is_some(), "{case}");
                }
                Failure::Lock => {
                    assert!(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let _state = engine.state.lock().unwrap();
                            panic!("injected state lock failure");
                        }))
                        .is_err(),
                        "{case}"
                    );
                }
            }
            assert_eq!(engine.tape.read_only(), read_only, "{case}");
            assert!(!engine.tape.is_poisoned(), "{case}");
            assert_eq!(engine.health(), expected, "{case}");
            if !matches!(failure, Failure::Lock) {
                std::thread::scope(|threads| {
                    let state = engine.state.lock().unwrap();
                    let (sender, receiver) = mpsc::sync_channel(1);
                    let engine = &engine;
                    threads.spawn(move || sender.send(engine.health()).unwrap());
                    let observed = receiver.recv_timeout(Duration::from_secs(5));
                    drop(state);
                    assert_eq!(observed, Ok(expected), "{case}: state lock held");
                });
            }
        }
    }
}
