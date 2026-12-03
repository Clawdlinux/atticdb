//! The word index behind `Engine::search`.
//!
//! Search keeps a record when every query word, or its singular, is a substring of the
//! record's lowercased text. A query word holds no whitespace, so any match lies inside 1
//! whitespace-delimited token of that text. So each tenant keeps a dictionary of the lowercase
//! tokens of its turns and facts, and per token the LSNs that hold it. A query scans the
//! dictionary, not the records.
//!
//! The index only proposes candidates. Search reads each one through the normal read path and
//! checks it again, so a stale, partial or stopped index can make a search slower, never
//! wrong. It's built off the writer from durable records in LSN order, from plain text, so it
//! never inflates at query time. It lives in memory. After a restart it rebuilds in the
//! background, and search scans the records above its watermark.
//!
//! The builder skips a record that the forget set hides when it reads it. Open loads that
//! set before the builder starts, so a rebuild never holds forgotten text. Hides never undo,
//! so a skipped record stays hidden. A forget of a record already indexed keeps its tokens
//! until the next restart.
//!
//! It also keeps each record's owner: its session or fact key. Ranked search uses it to weigh
//! words, and to pick candidates, only from the records a [`View`] sees.
//!
//! Those weights depend on how far the index got. So ranked search first waits, bounded, for
//! the index to reach its snapshot. The builder notifies `moved` after each batch.

use crate::engine::View;
use crate::facts::FactKey;
use crate::forgets::Forgets;
use crate::session::Key;
use crate::state::State;
use atticdb_tape::{DurableReads, Kind};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The text search matches: lossy UTF-8, lowercased as a whole, as `found` in `search` does.
pub(crate) fn lower(field: &[u8]) -> String {
    String::from_utf8_lossy(field).to_lowercase()
}

/// Records indexed per lock hold.
const BATCH: usize = 256;
/// How long the builder sleeps when it has caught up.
const IDLE: Duration = Duration::from_millis(20);

#[derive(Debug, Default)]
pub(crate) struct Index {
    tenants: HashMap<u32, Terms>,
    /// Every record at or below this LSN is indexed, or skipped as hidden.
    pub(crate) lsn: u64,
    /// Approximate heap bytes held.
    pub(crate) bytes: usize,
    pub(crate) terms: usize,
    budget: usize,
    /// Why indexing stopped. Search then scans everything above `lsn`.
    pub(crate) stopped: Option<String>,
}

#[derive(Debug, Default)]
struct Terms {
    /// Token hash to id. The token's text lives once, in `blob`, and is compared on lookup.
    ids: HashMap<u64, u32>,
    /// Tokens whose hash an earlier token already holds.
    collided: HashMap<Box<str>, u32>,
    hasher: std::collections::hash_map::RandomState,
    /// Every token, each followed by `\n`, in id order. A query word has no whitespace, so a
    /// match never crosses a separator.
    blob: String,
    /// Where each token starts in `blob`.
    starts: Vec<u32>,
    postings: Vec<Postings>,
    /// Per 3-byte window, the ids of the tokens holding it.
    grams: HashMap<u32, Postings>,
    /// Records added with at least 1 token. Ranked search's `N`.
    records: u64,
    /// The LSNs of those records with an owner, ascending, and each one's owner id.
    record_lsns: Vec<u64>,
    record_owners: Vec<u32>,
    /// Each owner of a record once, with its id.
    owners: HashMap<Name, u32>,
    /// Records per owner id.
    owner_records: Vec<u64>,
    /// Gives every token the same hash, so tests reach `collided`.
    #[cfg(test)]
    collide: bool,
}

/// A record's owner, as a [`View`] checks it.
#[derive(Debug, Eq, Hash, PartialEq)]
enum Name {
    Session(Box<str>, Box<str>),
    Key(Box<str>),
}

/// The owners 1 [`View`] sees in 1 tenant, by owner id. Ids only grow, so it stays right for
/// the records indexed when it was made. A later owner reads as unseen.
#[derive(Debug, Default)]
pub(crate) struct Seen {
    owners: Vec<bool>,
    /// Indexed records the view sees. Ranked search's `N` for it.
    pub(crate) records: u64,
}

/// Ascending values, such as LSNs or token ids, as LEB128 deltas.
#[derive(Debug, Default)]
struct Postings {
    deltas: Vec<u8>,
    last: u64,
    count: u32,
}

impl Postings {
    /// Appends `value`, at least the last one. Returns the bytes added.
    fn push(&mut self, value: u64) -> usize {
        let (held, mut delta) = (self.deltas.len(), value - self.last);
        loop {
            let byte = (delta & 0x7f) as u8;
            delta >>= 7;
            if delta == 0 {
                self.deltas.push(byte);
                break;
            }
            self.deltas.push(byte | 0x80);
        }
        (self.last, self.count) = (value, self.count + 1);
        self.deltas.len() - held
    }

    /// The values, ascending.
    fn values(&self) -> impl Iterator<Item = u64> + '_ {
        let (mut value, mut shift, mut delta) = (0u64, 0, 0u64);
        self.deltas.iter().filter_map(move |&byte| {
            delta |= u64::from(byte & 0x7f) << shift;
            shift += 7;
            if byte & 0x80 != 0 {
                return None;
            }
            value += delta;
            (shift, delta) = (0, 0);
            Some(value)
        })
    }
}

/// A token's 3-byte window, as a key.
fn gram(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2])
}

/// Heap cost charged per new token beyond its text: the hash map entry, `starts` and
/// `Postings`.
const TERM_OVERHEAD: usize = 56;
/// Heap cost charged per new trigram: its map entry and `Postings`.
const GRAM_OVERHEAD: usize = 64;
/// Heap cost charged per record with a token: its LSN and owner id.
const RECORD_OVERHEAD: usize = 12;
/// Heap cost charged per new owner beyond its names: the map entry and its record count.
const OWNER_OVERHEAD: usize = 64;

impl Index {
    fn new(budget: usize) -> Self {
        Self { budget, ..Self::default() }
    }

    /// Adds 1 record of `owner`. Returns false once the budget stops indexing; `lsn` then
    /// stays put.
    fn add(&mut self, tenant: u32, lsn: u64, owner: &Owner, fields: &[Vec<u8>]) -> bool {
        if self.stopped.is_some() {
            return false;
        }
        if self.bytes >= self.budget {
            self.stopped = Some(format!("memory budget of {} bytes reached", self.budget));
            return false;
        }
        let lowered: Vec<String> = fields.iter().map(|field| lower(field)).collect();
        let mut seen = HashSet::new();
        let terms = self.tenants.entry(tenant).or_default();
        for token in lowered.iter().flat_map(|text| text.split_whitespace()) {
            if !seen.insert(token) {
                continue;
            }
            let id = match terms.id(token) {
                Some(id) => id,
                None => {
                    let (Ok(id), Ok(start)) =
                        (u32::try_from(terms.postings.len()), u32::try_from(terms.blob.len()))
                    else {
                        self.stopped = Some("dictionary past 4 GiB".into());
                        return false;
                    };
                    let hash = terms.hash(token);
                    match terms.ids.entry(hash) {
                        std::collections::hash_map::Entry::Occupied(_) => {
                            terms.collided.insert(token.into(), id);
                            self.bytes += token.len() + TERM_OVERHEAD;
                        }
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            slot.insert(id);
                        }
                    }
                    terms.starts.push(start);
                    terms.blob.push_str(token);
                    terms.blob.push('\n');
                    terms.postings.push(Postings::default());
                    let mut keys: Vec<u32> = token.as_bytes().windows(3).map(gram).collect();
                    keys.sort_unstable();
                    keys.dedup();
                    for key in keys {
                        let list = terms.grams.entry(key).or_default();
                        if list.count == 0 {
                            self.bytes += GRAM_OVERHEAD;
                        }
                        self.bytes += list.push(u64::from(id));
                    }
                    self.bytes += token.len() + 1 + TERM_OVERHEAD;
                    self.terms += 1;
                    id
                }
            };
            let postings = &mut terms.postings[id as usize];
            self.bytes += postings.push(lsn);
        }
        // Only a record with at least 1 token counts. A hidden record arrives without fields,
        // like a kind that holds no text. Empty or blank text adds no token either.
        if !seen.is_empty() {
            terms.records += 1;
            let name = match owner {
                Owner::Session(Key(_, agent, session)) => {
                    Some(Name::Session(agent.as_str().into(), session.as_str().into()))
                }
                Owner::Fact((_, key)) => Some(Name::Key(key.as_str().into())),
                Owner::None => None,
            };
            if let Some(name) = name {
                let next = terms.owner_records.len() as u32;
                let id = *terms.owners.entry(name).or_insert_with_key(|name| {
                    self.bytes += OWNER_OVERHEAD
                        + match name {
                            Name::Session(agent, session) => agent.len() + session.len(),
                            Name::Key(key) => key.len(),
                        };
                    next
                });
                if id == next {
                    terms.owner_records.push(0);
                }
                terms.owner_records[id as usize] += 1;
                terms.record_lsns.push(lsn);
                terms.record_owners.push(id);
                self.bytes += RECORD_OVERHEAD;
            }
        }
        self.lsn = lsn;
        true
    }

    /// What `view` sees of `tenant`'s indexed records. Asks `view` once per session and fact
    /// key the index holds.
    pub(crate) fn seen(&self, tenant: u32, view: &dyn View) -> Seen {
        let Some(terms) = self.tenants.get(&tenant) else { return Seen::default() };
        let mut seen = Seen { owners: vec![false; terms.owner_records.len()], records: 0 };
        for (name, &id) in &terms.owners {
            let sees = match name {
                Name::Session(agent, session) => view.session(agent, session),
                Name::Key(key) => view.key(key),
            };
            if sees {
                seen.owners[id as usize] = true;
                seen.records += terms.owner_records[id as usize];
            }
        }
        seen
    }

    /// Whether `seen`, made for `tenant`, sees the record at `lsn`. False for a record the
    /// index doesn't hold.
    pub(crate) fn sees(&self, tenant: u32, seen: &Seen, lsn: u64) -> bool {
        let Some(terms) = self.tenants.get(&tenant) else { return false };
        let at = terms.record_lsns.partition_point(|&held| held < lsn);
        terms.record_lsns.get(at) == Some(&lsn)
            && seen.owners.get(terms.record_owners[at] as usize).copied().unwrap_or(false)
    }

    /// LSNs below `below` holding every word of `words`, or its singular, newest first. A
    /// superset only: unselective words are skipped, and search checks every candidate.
    pub(crate) fn candidates(
        &self,
        tenant: u32,
        words: &[(String, Option<String>)],
        below: u64,
    ) -> Vec<u64> {
        let Some(terms) = self.tenants.get(&tenant) else { return Vec::new() };
        let mut sets: Vec<(u64, Vec<u32>)> = words
            .iter()
            .map(|(word, stem)| {
                let ids = terms.holding(word, stem.as_deref());
                let total = ids.iter().map(|&id| u64::from(terms.postings[id as usize].count));
                (total.sum(), ids)
            })
            .collect();
        sets.sort_by_key(|(total, _)| *total);
        let Some(((_, first), rest)) = sets.split_first() else { return Vec::new() };
        let mut found = terms.union(first, below);
        for (total, ids) in rest {
            // Decoding a common word costs more than checking the few candidates left.
            if found.is_empty() || *total > 8 * found.len() as u64 {
                break;
            }
            let other = terms.union(ids, below);
            found.retain(|lsn| other.binary_search(lsn).is_ok());
        }
        found.reverse();
        found
    }

    /// How many records of `tenant` were added with at least 1 token. Hidden ones, kinds
    /// without text and blank text don't count.
    pub(crate) fn records(&self, tenant: u32) -> u64 {
        self.tenants.get(&tenant).map_or(0, |terms| terms.records)
    }

    /// Ascending distinct LSNs below `below` holding `word` or `stem`. Unlike `candidates`, it
    /// is exact, so its length is the word's `df`.
    pub(crate) fn lsns(&self, tenant: u32, word: &str, stem: Option<&str>, below: u64) -> Vec<u64> {
        let Some(terms) = self.tenants.get(&tenant) else { return Vec::new() };
        terms.union(&terms.holding(word, stem), below)
    }
}

impl Terms {
    fn hash(&self, token: &str) -> u64 {
        use std::hash::BuildHasher;
        #[cfg(test)]
        if self.collide {
            return 0;
        }
        self.hasher.hash_one(token)
    }

    /// The text of token `id`.
    fn text(&self, id: u32) -> &str {
        let start = self.starts[id as usize] as usize;
        let end = self.starts.get(id as usize + 1).map_or(self.blob.len(), |&end| end as usize);
        &self.blob[start..end - 1]
    }

    fn id(&self, token: &str) -> Option<u32> {
        match self.ids.get(&self.hash(token)) {
            Some(&id) if self.text(id) == token => Some(id),
            Some(_) => self.collided.get(token).copied(),
            None => None,
        }
    }

    /// Ids of the tokens containing `word`, ascending. A word of 3 bytes or more starts from
    /// its 2 rarest trigrams: a token holding the word holds all of them. Shorter words scan
    /// the dictionary. Every candidate is checked with `contains`, so both give the same ids.
    fn matching(&self, word: &str) -> Vec<u32> {
        let bytes = word.as_bytes();
        if bytes.len() < 3 {
            let mut ids: Vec<u32> = self
                .blob
                .match_indices(word)
                .map(|(at, _)| (self.starts.partition_point(|&s| s as usize <= at) - 1) as u32)
                .collect();
            ids.dedup();
            return ids;
        }
        let mut keys: Vec<u32> = bytes.windows(3).map(gram).collect();
        keys.sort_unstable();
        keys.dedup();
        let Some(mut lists) =
            keys.iter().map(|key| self.grams.get(key)).collect::<Option<Vec<_>>>()
        else {
            return Vec::new();
        };
        lists.sort_by_key(|list| list.count);
        let mut ids: Vec<u64> = lists[0].values().collect();
        if let Some(second) = lists.get(1) {
            let mut other = second.values().peekable();
            ids.retain(|id| {
                while other.next_if(|next| next < id).is_some() {}
                other.peek() == Some(id)
            });
        }
        ids.into_iter().map(|id| id as u32).filter(|&id| self.text(id).contains(word)).collect()
    }

    /// Ids of the tokens containing `word` or `stem`, ascending.
    fn holding(&self, word: &str, stem: Option<&str>) -> Vec<u32> {
        let mut ids = self.matching(word);
        if let Some(stem) = stem {
            ids.extend(self.matching(stem));
            ids.sort_unstable();
            ids.dedup();
        }
        ids
    }

    /// Ascending, deduplicated LSNs below `below` of the tokens `ids`.
    fn union(&self, ids: &[u32], below: u64) -> Vec<u64> {
        let mut lsns = Vec::new();
        for &id in ids {
            lsns.extend(self.postings[id as usize].values().take_while(|&lsn| lsn < below));
        }
        lsns.sort_unstable();
        lsns.dedup();
        lsns
    }
}

/// What a forget can hide a record by: its session or its fact key. Other kinds hold no text.
pub(crate) enum Owner {
    Session(Key),
    Fact(FactKey),
    None,
}

impl Owner {
    /// True when `forgets` hides the record at `lsn`, as the engine's readers check it (I11).
    pub(crate) fn hidden(&self, forgets: &Forgets, lsn: u64) -> bool {
        match self {
            Self::Session(key) => forgets.hides_turn(key, lsn),
            Self::Fact(key) => forgets.hides_fact(key, lsn),
            Self::None => false,
        }
    }
}

/// The text of a durable record that search matches: turn content, or fact key and content.
/// Also its owner, keyed by the header's tenant id.
pub(crate) fn fields(
    tenant: u32,
    kind: Kind,
    payload: &[u8],
) -> Result<(Owner, Vec<Vec<u8>>), String> {
    let bad = |what: &str| format!("undecodable {what} payload");
    Ok(match kind {
        // A husk has no text. It is hidden anyway, with or without a forget.
        Kind::Turn => {
            let turn = crate::turn::decode_ref(payload).map_err(|_| bad("turn"))?;
            let key = Key(tenant, turn.agent_id.to_owned(), turn.session_id.to_owned());
            let text = match turn.purged {
                true => Vec::new(),
                false => vec![turn.content.bytes().map_err(|_| bad("turn"))?.into_owned()],
            };
            (Owner::Session(key), text)
        }
        Kind::Fact if crate::fact::is_husk(payload) => {
            let header = crate::fact::header(payload).map_err(|_| bad("fact"))?;
            (Owner::Fact((tenant, header.key)), Vec::new())
        }
        Kind::Fact => {
            let fact = crate::fact::decode(payload).map_err(|_| bad("fact"))?;
            let owner = Owner::Fact((tenant, fact.key.clone()));
            (owner, vec![fact.key.into_bytes(), fact.content])
        }
        _ => (Owner::None, Vec::new()),
    })
}

/// Where the builder reads records, and the forget set it checks them against.
#[derive(Debug)]
struct Source {
    reads: DurableReads,
    state: Arc<Mutex<State>>,
}

/// Indexes every durable record above the watermark, in batches. A record hidden when its
/// batch is checked is skipped: the watermark passes it, and none of its tokens are kept.
/// `moved` is notified after each batch, so a search waiting for an LSN wakes.
fn catch_up(source: &Source, index: &Mutex<Index>, moved: &Condvar) -> Result<(), String> {
    let lock = || index.lock().map_err(|_| "index lock poisoned".to_owned());
    let (from, end) = (lock()?.lsn + 1, source.reads.durable_lsn());
    let mut reader = source.reads.reader();
    let mut batch = Vec::with_capacity(BATCH);
    for lsn in from..=end {
        let frame = reader.read(lsn).map_err(|e| e.to_string())?;
        let frame = frame.ok_or_else(|| format!("durable LSN {lsn} is unreadable"))?;
        let header = &frame.header;
        let (owner, fields) = fields(header.tenant_id, header.kind, &frame.payload)?;
        batch.push((header.tenant_id, lsn, owner, fields));
        if batch.len() == BATCH || lsn == end {
            // The state lock and the index lock are never held together.
            {
                let state = source.state.lock().map_err(|_| "state lock poisoned".to_owned())?;
                for (_, lsn, owner, fields) in &mut batch {
                    if owner.hidden(&state.forgets, *lsn) {
                        fields.clear();
                    }
                }
            }
            let added = {
                let mut index = lock()?;
                batch
                    .drain(..)
                    .all(|(tenant, lsn, owner, fields)| index.add(tenant, lsn, &owner, &fields))
            };
            moved.notify_all();
            if !added {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Owns the index and the thread that builds it.
#[derive(Debug)]
pub(crate) struct Indexer {
    index: Arc<Mutex<Index>>,
    /// Notified when the watermark moves or indexing stops.
    moved: Arc<Condvar>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Simulations catch up inline, before each search, so runs stay deterministic.
    inline: Option<Source>,
}

impl Indexer {
    /// A zero `budget` turns the index off: search scans, as before it existed.
    ///
    /// `state` must already hold the forget set recovered at open, so the build skips every
    /// record hidden then.
    pub(crate) fn start(
        reads: DurableReads,
        state: Arc<Mutex<State>>,
        budget: usize,
        inline: bool,
    ) -> std::io::Result<Self> {
        let source = Source { reads, state };
        let index = Arc::new(Mutex::new(Index::new(budget)));
        let (moved, stop) = (Arc::new(Condvar::new()), Arc::new(AtomicBool::new(false)));
        let mut indexer = Self {
            index: index.clone(),
            moved: moved.clone(),
            stop: stop.clone(),
            thread: None,
            inline: None,
        };
        if budget == 0 {
            if let Ok(mut index) = index.lock() {
                index.stopped = Some("off".into());
            }
            return Ok(indexer);
        }
        if inline {
            indexer.inline = Some(source);
            return Ok(indexer);
        }
        let build = move || {
            while !stop.load(Ordering::Acquire) {
                if let Err(error) = catch_up(&source, &index, &moved) {
                    if let Ok(mut index) = index.lock() {
                        index.stopped = Some(error);
                    }
                    moved.notify_all();
                    return;
                }
                if index.lock().map_or(true, |index| index.stopped.is_some()) {
                    return;
                }
                std::thread::park_timeout(IDLE);
            }
        };
        indexer.thread =
            Some(std::thread::Builder::new().name("atticdb-index".into()).spawn(build)?);
        Ok(indexer)
    }

    /// Runs `f` on the index as it is.
    pub(crate) fn with<T>(&self, f: impl FnOnce(&Index) -> T) -> Option<T> {
        self.index.lock().ok().map(|index| f(&index))
    }

    /// Like [`Indexer::with`]. Inline, it first catches up, so search sees every durable
    /// record through the index.
    pub(crate) fn current<T>(&self, f: impl FnOnce(&Index) -> T) -> Option<T> {
        if let Some(source) = &self.inline {
            if let Err(error) = catch_up(source, &self.index, &self.moved) {
                self.index.lock().ok()?.stopped = Some(error);
            }
        }
        self.with(f)
    }

    /// Like [`Indexer::current`], but first waits up to `wait` for the watermark to reach
    /// `lsn`. It stops waiting early once indexing stops. Then `f` sees the index as it is.
    pub(crate) fn current_at<T>(
        &self,
        lsn: u64,
        wait: Duration,
        f: impl FnOnce(&Index) -> T,
    ) -> Option<T> {
        let Some(thread) = &self.thread else { return self.current(f) };
        let deadline = Instant::now().checked_add(wait);
        let mut index = self.index.lock().ok()?;
        while index.lsn < lsn && index.stopped.is_none() {
            let left = deadline.map_or(wait, |end| end.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                break;
            }
            // The builder may be idle. Each wake re-arms it, so it never sleeps out `IDLE`.
            thread.thread().unpark();
            index = self.moved.wait_timeout(index, left).ok()?.0;
        }
        Some(f(&index))
    }
}

impl Drop for Indexer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn turn_in(session: &str) -> Owner {
        Owner::Session(Key(1, "agent".into(), session.into()))
    }

    #[test]
    fn colliding_hashes_and_wide_lsn_gaps_keep_postings_exact() {
        let mut index = Index::new(usize::MAX);
        index.tenants.entry(1).or_default().collide = true;
        let records: [(u64, &[u8]); 5] = [
            (1, b"alpha beta"),
            (200, b"beta gamma"),
            (70_000, b"ALPHA"),
            (1 << 40, b"gamma alpha alpha"),
            ((1 << 40) + 1, b"\xffbeta"),
        ];
        for (lsn, text) in records {
            assert!(index.add(1, lsn, &turn_in("s"), &[text.to_vec()]));
        }
        let find = |word: &str, below| index.candidates(1, &[(word.into(), None)], below);
        assert_eq!(find("alpha", u64::MAX), [1 << 40, 70_000, 1]);
        // 3 bytes or more go through trigrams. Shorter words scan the dictionary.
        assert_eq!(find("lph", u64::MAX), [1 << 40, 70_000, 1]);
        assert_eq!(find("ph", u64::MAX), [1 << 40, 70_000, 1]);
        assert_eq!(find("amma", u64::MAX), [1 << 40, 200]);
        assert_eq!(find("\u{fffd}be", u64::MAX), [(1 << 40) + 1]);
        assert_eq!(find("alphab", u64::MAX), Vec::<u64>::new(), "every trigram, but no token");
        assert_eq!(find("beta", u64::MAX), [(1 << 40) + 1, 200, 1]);
        assert_eq!(find("gamma", 1 << 40), [200], "below is exclusive");
        assert_eq!(find("delta", u64::MAX), Vec::<u64>::new());
        assert_eq!(index.candidates(2, &[("alpha".into(), None)], u64::MAX), Vec::<u64>::new());
        let terms = &index.tenants[&1];
        // alpha, beta, gamma and "\u{fffd}beta": all hash to 0, so 3 go to `collided`.
        assert_eq!((terms.postings.len(), terms.collided.len()), (4, 3));
        assert_eq!((index.lsn, index.terms), ((1 << 40) + 1, 4));
    }

    #[test]
    fn records_and_lsns_count_what_was_added() {
        let mut index = Index::new(usize::MAX);
        for (lsn, text) in [(3, "Painted lake"), (5, "a lake"), (9, "the painters")] {
            assert!(index.add(1, lsn, &turn_in("s"), &[text.as_bytes().to_vec()]));
        }
        assert!(index.add(1, 10, &Owner::None, &[]), "a record without text");
        assert!(index.add(1, 12, &turn_in("s"), &[Vec::new()]), "an empty field");
        assert!(index.add(1, 13, &turn_in("s"), &[b" \t\n ".to_vec()]), "a blank field");
        assert!(index.add(2, 11, &turn_in("s"), &[b"lake".to_vec()]));
        assert_eq!((index.records(1), index.records(2), index.records(3)), (3, 1, 0));
        assert_eq!(index.lsns(1, "paint", None, u64::MAX), [3, 9]);
        assert_eq!(index.lsns(1, "paint", None, 9), [3], "below is exclusive");
        assert_eq!(index.lsns(1, "lakes", Some("lake"), u64::MAX), [3, 5], "the singular");
        assert_eq!(index.lsns(1, "zebra", None, u64::MAX), Vec::<u64>::new());
        assert_eq!(index.lsns(3, "lake", None, u64::MAX), Vec::<u64>::new());
    }

    /// Sees fact keys under `k/` and the turns of session `s1`.
    struct Part;

    impl View for Part {
        fn key(&self, key: &str) -> bool {
            key.starts_with("k/")
        }

        fn session(&self, _: &str, session: &str) -> bool {
            session == "s1"
        }
    }

    #[test]
    fn seen_counts_and_finds_only_what_a_view_sees() {
        let mut index = Index::new(usize::MAX);
        let fact = |key: &str| Owner::Fact((1, key.into()));
        let records = [
            (2, turn_in("s1"), "lake"),
            (4, turn_in("s2"), "lake"),
            (5, fact("k/a"), "k/a lake"),
            (7, fact("x/b"), "x/b lake"),
            (8, turn_in("s1"), "lake trip"),
            (9, turn_in("s1"), " "),
        ];
        for (lsn, owner, text) in &records {
            assert!(index.add(1, *lsn, owner, &[text.as_bytes().to_vec()]));
        }
        assert!(index.add(2, 3, &turn_in("s1"), &[b"lake".to_vec()]), "another tenant");
        let seen = index.seen(1, &Part);
        assert_eq!((seen.records, index.records(1)), (3, 5), "blank text isn't a record");
        let sees: Vec<u64> = (0..12).filter(|&lsn| index.sees(1, &seen, lsn)).collect();
        assert_eq!(sees, [2, 5, 8]);
        assert_eq!(index.seen(3, &Part).records, 0);
        let all = index.seen(1, &crate::engine::Everything);
        assert_eq!(all.records, 5);
    }
}
