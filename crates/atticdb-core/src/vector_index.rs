//! The vector index behind hybrid search (D119).
//!
//! It is derived state, like the word index. Writes never wait for it. A thread embeds
//! durable turns and facts in LSN order, off the writer, and keeps 1 vector per record. Search
//! scans a tenant's vectors exactly (D3) and reads each candidate through the normal read
//! path, so a stale or partial index can miss hits, never show a wrong one.
//!
//! The thread saves the index to `VECTORS` now and then and when the engine drops. The file
//! names the model and the LSN it covers, with that record's header. Open loads it in the
//! background and catches up from there. A missing, corrupt or foreign file, or one from
//! another model, is rebuilt from the tape. The tape is never changed.
//!
//! The builder skips a record hidden when it reads it. A forget it reads later resets the
//! index and deletes the file, so no vector of forgotten text stays in memory or on disk. The
//! rebuild skips the hidden records. Once the index stops, by its budget or an error, it is
//! never saved again, and its file is deleted. A restart then rebuilds it.

use crate::embed::Embedder;
use crate::error::lock;
use crate::rank::Candidate;
use crate::search_index::fields;
use crate::state::State;
use atticdb_tape::{DurableReads, Header, Io, Kind};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The saved index, in the store's folder.
pub(crate) const FILE: &str = "VECTORS";
/// Written first, then renamed over [`FILE`].
const NEXT: &str = "VECTORS.next";
const MAGIC: &[u8; 8] = b"ATTICVEC";
const VERSION: u32 = 1;
/// Records read and embedded per batch.
const BATCH: u64 = 256;
/// How long the builder sleeps when it has caught up.
const IDLE: Duration = Duration::from_millis(20);
/// Save once this many records were processed since the last save...
const SAVE_RECORDS: u64 = 4096;
/// ...or once this long passed with any unsaved record.
const SAVE_EVERY: Duration = Duration::from_secs(30);
/// Heap cost charged per vector beyond its codes: LSN, scale and growth slack.
const ROW_OVERHEAD: usize = 16;

/// What identifies the record at the index's LSN. A tape cut and rewritten past that LSN
/// gives it another header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Mark {
    kind: u8,
    txn: u64,
    commit_time_ns: u64,
    tenant: u32,
}

impl Mark {
    fn of(header: &Header) -> Self {
        Self {
            kind: header.kind as u8,
            txn: header.txn,
            commit_time_ns: header.commit_time_ns,
            tenant: header.tenant_id,
        }
    }
}

/// 1 tenant's vectors, ascending by LSN. Each is unit length, stored as `dim` signed bytes
/// times a scale.
#[derive(Debug, Default)]
struct Rows {
    lsns: Vec<u64>,
    scales: Vec<f32>,
    codes: Vec<i8>,
}

#[derive(Debug)]
pub(crate) struct Vectors {
    model: String,
    dim: usize,
    tenants: HashMap<u32, Rows>,
    /// Every record at or below this LSN is embedded, or skipped as hidden or empty.
    pub(crate) lsn: u64,
    mark: Option<Mark>,
    /// Vectors held.
    pub(crate) records: usize,
    /// Approximate heap bytes held.
    pub(crate) bytes: usize,
    budget: usize,
    /// Why the index stopped growing. Hybrid search then uses what it holds.
    pub(crate) stopped: Option<String>,
    /// Why this open rebuilt the index instead of loading it. None before the load ends, and
    /// after a clean load.
    pub(crate) rebuilt: Option<String>,
    /// A forget at or below this LSN was in the forget set when the index started from 0, or
    /// is covered by the loaded file. A later one resets the index.
    forget_floor: u64,
    /// Records processed since the last save.
    unsaved: u64,
}

impl Vectors {
    fn new(model: &str, dim: usize, budget: usize) -> Self {
        Self {
            model: model.to_owned(),
            dim,
            tenants: HashMap::new(),
            lsn: 0,
            mark: None,
            records: 0,
            bytes: 0,
            budget,
            stopped: None,
            rebuilt: None,
            forget_floor: 0,
            unsaved: 0,
        }
    }

    /// Drops every vector. The next catch-up starts from LSN 1.
    fn reset(&mut self, forget_floor: u64) {
        let (model, dim, budget, rebuilt) =
            (std::mem::take(&mut self.model), self.dim, self.budget, self.rebuilt.take());
        *self = Self { rebuilt, forget_floor, unsaved: 1, ..Self::new(&model, dim, budget) };
    }

    /// Adds the record at `lsn`. `vector` is None for a record without text. Returns false
    /// once the budget stops the index; `lsn` then stays put.
    fn add(&mut self, tenant: u32, lsn: u64, mark: Mark, vector: Option<&[f32]>) -> bool {
        if self.stopped.is_some() {
            return false;
        }
        if let Some((scale, codes)) = vector.and_then(quantize) {
            if self.bytes >= self.budget {
                self.stopped = Some(format!("memory budget of {} bytes reached", self.budget));
                return false;
            }
            let rows = self.tenants.entry(tenant).or_default();
            rows.lsns.push(lsn);
            rows.scales.push(scale);
            rows.codes.extend(codes);
            self.records += 1;
            self.bytes += self.dim + ROW_OVERHEAD;
        }
        (self.lsn, self.mark) = (lsn, Some(mark));
        self.unsaved += 1;
        true
    }

    /// Up to `k` LSNs below `below`, most similar to `query` first. Ties go newest first.
    pub(crate) fn top(&self, tenant: u32, query: &[f32], below: u64, k: usize) -> Vec<u64> {
        let Some(rows) = self.tenants.get(&tenant) else { return Vec::new() };
        let Some(query) = unit(query).filter(|query| query.len() == self.dim) else {
            return Vec::new();
        };
        let end = rows.lsns.partition_point(|&lsn| lsn < below);
        let mut best = BinaryHeap::with_capacity(k + 1);
        for (row, (&lsn, &scale)) in rows.lsns[..end].iter().zip(&rows.scales).enumerate() {
            let codes = &rows.codes[row * self.dim..(row + 1) * self.dim];
            let dot: f32 = query.iter().zip(codes).map(|(q, &code)| q * f32::from(code)).sum();
            best.push(Reverse(Candidate { score: f64::from(dot * scale), lsn }));
            if best.len() > k {
                best.pop();
            }
        }
        let mut best: Vec<Candidate> = best.into_iter().map(|Reverse(found)| found).collect();
        best.sort_unstable_by(|a, b| b.cmp(a));
        best.into_iter().map(|found| found.lsn).collect()
    }

    /// The file's bytes: header, tenants, rows, then a CRC32C of all before it.
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.bytes);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.dim as u32).to_le_bytes());
        out.extend_from_slice(&(self.model.len() as u16).to_le_bytes());
        out.extend_from_slice(self.model.as_bytes());
        out.extend_from_slice(&self.lsn.to_le_bytes());
        match self.mark {
            None => out.push(0),
            Some(mark) => {
                out.push(1);
                out.push(mark.kind);
                out.extend_from_slice(&mark.txn.to_le_bytes());
                out.extend_from_slice(&mark.commit_time_ns.to_le_bytes());
                out.extend_from_slice(&mark.tenant.to_le_bytes());
            }
        }
        let mut tenants: Vec<_> = self.tenants.iter().collect();
        tenants.sort_unstable_by_key(|(tenant, _)| **tenant);
        out.extend_from_slice(&(tenants.len() as u32).to_le_bytes());
        for (tenant, rows) in tenants {
            out.extend_from_slice(&tenant.to_le_bytes());
            out.extend_from_slice(&(rows.lsns.len() as u64).to_le_bytes());
            for (row, (lsn, scale)) in rows.lsns.iter().zip(&rows.scales).enumerate() {
                out.extend_from_slice(&lsn.to_le_bytes());
                out.extend_from_slice(&scale.to_le_bytes());
                let codes = &rows.codes[row * self.dim..(row + 1) * self.dim];
                out.extend(codes.iter().map(|&code| code as u8));
            }
        }
        out.extend_from_slice(&atticdb_tape::crc32c(&out).to_le_bytes());
        out
    }

    /// Reads a file [`Vectors::encode`] wrote for `model` and `dim`. The error says why it
    /// can't be used.
    fn decode(bytes: &[u8], model: &str, dim: usize, budget: usize) -> Result<Self, String> {
        let corrupt = || "corrupt index file".to_owned();
        let (body, crc) = bytes.split_last_chunk::<4>().ok_or_else(corrupt)?;
        if atticdb_tape::crc32c(body) != u32::from_le_bytes(*crc) {
            return Err(corrupt());
        }
        let mut read = Cursor(body);
        if read.take(8)? != MAGIC || read.u32()? != VERSION {
            return Err(corrupt());
        }
        let file_dim = read.u32()? as usize;
        let name_len = usize::from(read.u16()?);
        if file_dim != dim || read.take(name_len)? != model.as_bytes() {
            return Err("another model".into());
        }
        let mut vectors = Self::new(model, dim, budget);
        vectors.lsn = read.u64()?;
        vectors.mark = match read.u8()? {
            0 => None,
            1 => Some(Mark {
                kind: read.u8()?,
                txn: read.u64()?,
                commit_time_ns: read.u64()?,
                tenant: read.u32()?,
            }),
            _ => return Err(corrupt()),
        };
        for _ in 0..read.u32()? {
            let tenant = read.u32()?;
            let count = read.u64()?;
            let mut rows = Rows::default();
            for _ in 0..count {
                let lsn = read.u64()?;
                let scale = f32::from_le_bytes(*read.array::<4>()?);
                let codes = read.take(dim)?;
                let ascending = rows.lsns.last().is_none_or(|&last| last < lsn);
                if !ascending || lsn > vectors.lsn || !scale.is_finite() {
                    return Err(corrupt());
                }
                rows.lsns.push(lsn);
                rows.scales.push(scale);
                rows.codes.extend(codes.iter().map(|&code| code as i8));
                vectors.records += 1;
                vectors.bytes += dim + ROW_OVERHEAD;
            }
            if vectors.tenants.insert(tenant, rows).is_some() {
                return Err(corrupt());
            }
        }
        if !read.0.is_empty() {
            return Err(corrupt());
        }
        vectors.forget_floor = vectors.lsn;
        Ok(vectors)
    }
}

/// Reads a byte slice front to back. Running out is a corrupt file.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if n > self.0.len() {
            return Err("corrupt index file".into());
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<&'a [u8; N], String> {
        let bytes = self.take(N)?;
        bytes.try_into().map_err(|_| "corrupt index file".to_owned())
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_le_bytes(*self.array()?))
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(*self.array()?))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(*self.array()?))
    }
}

/// `vector` scaled to unit length, or None when it is zero or not finite.
fn unit(vector: &[f32]) -> Option<Vec<f32>> {
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    (norm > 0.0 && norm.is_finite()).then(|| vector.iter().map(|x| x / norm).collect())
}

/// A unit-length copy of `vector` as signed bytes and the scale that restores it.
fn quantize(vector: &[f32]) -> Option<(f32, Vec<i8>)> {
    let vector = unit(vector)?;
    let scale = vector.iter().fold(0f32, |max, x| max.max(x.abs())) / 127.0;
    // `as` saturates, and every value is at most 127 after scaling.
    Some((scale, vector.iter().map(|x| (x / scale).round() as i8).collect()))
}

/// The text a record is embedded from: turn content, or fact key and content.
fn text(fields: &[Vec<u8>]) -> String {
    let parts: Vec<_> = fields.iter().map(|field| String::from_utf8_lossy(field)).collect();
    parts.join("\n")
}

/// What the builder reads and where it saves.
struct Source {
    reads: DurableReads,
    state: Arc<Mutex<State>>,
    io: Arc<dyn Io>,
    dir: PathBuf,
    embedder: Arc<dyn Embedder>,
}

impl Source {
    /// Loads the saved index, or says why it must be rebuilt.
    fn load(&self, budget: usize) -> Result<Vectors, String> {
        let path = self.dir.join(FILE);
        let io = self.io.as_ref();
        let unreadable = |error: atticdb_tape::Error| format!("unreadable index file: {error}");
        if !io.exists(&path).map_err(unreadable)? {
            return Err("no index file".into());
        }
        let bytes = read_all(io, &path).map_err(unreadable)?;
        let (model, dim) = (self.embedder.id(), self.embedder.dim());
        let vectors = Vectors::decode(&bytes, model, dim, budget)?;
        let durable = self.reads.durable_lsn();
        if vectors.lsn > durable {
            return Err("index ahead of the tape".into());
        }
        if vectors.lsn > 0 {
            let frame = self.reads.reader().read(vectors.lsn).map_err(unreadable)?;
            if frame.map(|frame| Mark::of(&frame.header)) != vectors.mark {
                return Err("index from another tape".into());
            }
        }
        Ok(vectors)
    }

    /// Writes the index to [`NEXT`], syncs it and renames it over [`FILE`]. The directory
    /// isn't synced: after a crash an older file, or none, is caught up or rebuilt.
    fn save(&self, bytes: &[u8]) -> atticdb_tape::Result<()> {
        let io = self.io.as_ref();
        let next = self.dir.join(NEXT);
        if io.exists(&next)? {
            io.remove(&next)?;
        }
        let file = io.create(&next)?;
        let written = io.write_at(file, 0, bytes).and_then(|()| io.sync_data(file));
        let closed = io.close(file);
        written.and(closed)?;
        io.rename(&next, &self.dir.join(FILE))
    }

    /// Deletes the saved index, if any.
    fn remove(&self) -> atticdb_tape::Result<()> {
        let path = self.dir.join(FILE);
        if self.io.exists(&path)? {
            self.io.remove(&path)?;
        }
        Ok(())
    }
}

fn read_all(io: &dyn Io, path: &Path) -> atticdb_tape::Result<Vec<u8>> {
    let file = io.open(path)?;
    let read = (|| {
        let len = usize::try_from(io.len(file)?).unwrap_or(usize::MAX);
        let mut bytes = vec![0; len];
        let mut at = 0;
        while at < len {
            match io.read_at(file, at as u64, &mut bytes[at..])? {
                0 => break,
                n => at += n,
            }
        }
        bytes.truncate(at);
        Ok(bytes)
    })();
    let _ = io.close(file);
    read
}

/// Embeds every durable record above the index's LSN, in batches. Stops early when `stop`
/// is set, so a drop never waits for a long rebuild.
fn catch_up(source: &Source, shared: &Mutex<Vectors>, stop: &AtomicBool) -> Result<(), String> {
    let poisoned = |_| "vector index lock poisoned".to_owned();
    while !stop.load(Ordering::Acquire) {
        let (from, floor) = {
            let vectors = lock(shared).map_err(poisoned)?;
            if vectors.stopped.is_some() {
                return Ok(());
            }
            (vectors.lsn + 1, vectors.forget_floor)
        };
        let end = source.reads.durable_lsn().min(from.saturating_add(BATCH - 1));
        if from > end {
            return Ok(());
        }
        let mut reader = source.reads.reader();
        let mut batch = Vec::with_capacity(BATCH as usize);
        let mut forget = false;
        for lsn in from..=end {
            let frame = reader.read(lsn).map_err(|error| error.to_string())?;
            let frame = frame.ok_or_else(|| format!("durable LSN {lsn} is unreadable"))?;
            let header = &frame.header;
            if header.kind == Kind::Forget && lsn > floor {
                forget = true;
                break;
            }
            let (owner, fields) = fields(header.tenant_id, header.kind, &frame.payload)?;
            batch.push((header.tenant_id, lsn, Mark::of(header), owner, fields));
        }
        if forget {
            // Every durable forget is in the forget set by now, so the rebuild skips what
            // they hide. Only a forget above this floor resets again.
            lock(shared).map_err(poisoned)?.reset(source.reads.durable_lsn());
            if let Err(error) = source.remove() {
                eprintln!("atticdb: cannot delete the vector index after a forget: {error}");
            }
            continue;
        }
        {
            let state = lock(&source.state).map_err(|_| "state lock poisoned".to_owned())?;
            for (_, lsn, _, owner, fields) in &mut batch {
                if owner.hidden(&state.forgets, *lsn) {
                    fields.clear();
                }
            }
        }
        // Embedding runs with no lock held, so searches never wait for the model.
        let dim = source.embedder.dim();
        let mut rows = Vec::with_capacity(batch.len());
        for (tenant, lsn, mark, _, fields) in batch {
            let text = text(&fields);
            let vector = (!text.trim().is_empty()).then(|| source.embedder.embed(&text));
            if let Some(vector) = &vector {
                if vector.len() != dim {
                    return Err(format!("the model gave {} values, not {dim}", vector.len()));
                }
            }
            rows.push((tenant, lsn, mark, vector));
        }
        let mut vectors = lock(shared).map_err(poisoned)?;
        for (tenant, lsn, mark, vector) in rows {
            if !vectors.add(tenant, lsn, mark, vector.as_deref()) {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Owns the vector index and the thread that builds and saves it.
#[derive(Debug)]
pub(crate) struct VectorIndexer {
    vectors: Arc<Mutex<Vectors>>,
    embedder: Arc<dyn Embedder>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl VectorIndexer {
    /// Starts the thread. It loads `VECTORS` or rebuilds, then follows the tape.
    ///
    /// `state` must already hold the forget set recovered at open, so a rebuild skips every
    /// record hidden then.
    pub(crate) fn start(
        reads: DurableReads,
        state: Arc<Mutex<State>>,
        io: Arc<dyn Io>,
        dir: PathBuf,
        embedder: Arc<dyn Embedder>,
        budget: usize,
    ) -> std::io::Result<Self> {
        let vectors = Arc::new(Mutex::new(Vectors::new(embedder.id(), embedder.dim(), budget)));
        let stop = Arc::new(AtomicBool::new(false));
        let source = Source { reads, state, io, dir, embedder: embedder.clone() };
        let (shared, stopping) = (vectors.clone(), stop.clone());
        let build = move || run(&source, &shared, &stopping, budget);
        let thread = std::thread::Builder::new().name("atticdb-vectors".into()).spawn(build)?;
        Ok(Self { vectors, embedder, stop, thread: Some(thread) })
    }

    /// Runs `f` on the index as it is.
    pub(crate) fn with<T>(&self, f: impl FnOnce(&Vectors) -> T) -> Option<T> {
        self.vectors.lock().ok().map(|vectors| f(&vectors))
    }

    /// The model that embeds queries.
    pub(crate) fn embedder(&self) -> &dyn Embedder {
        self.embedder.as_ref()
    }
}

/// What the builder does with the file after a catch-up.
enum Disk {
    Keep,
    Save(Vec<u8>),
    Remove,
}

/// The builder thread: load or rebuild, follow the tape, save now and then and at the end.
/// The index lock is held only to copy state, never across file I/O or sleep.
fn run(source: &Source, shared: &Mutex<Vectors>, stop: &AtomicBool, budget: usize) {
    let floor = source.reads.durable_lsn();
    let loaded = source.load(budget);
    match (shared.lock(), loaded) {
        (Ok(mut vectors), Ok(saved)) => *vectors = saved,
        (Ok(mut vectors), Err(reason)) => {
            vectors.reset(floor);
            vectors.rebuilt = Some(reason);
        }
        (Err(_), _) => return,
    }
    let mut saved_at = Instant::now();
    loop {
        let stopping = stop.load(Ordering::Acquire);
        if let Err(error) = catch_up(source, shared, stop) {
            if let Ok(mut vectors) = shared.lock() {
                vectors.stopped = Some(error);
            }
        }
        let disk = {
            let Ok(mut vectors) = shared.lock() else { return };
            let unsaved = std::mem::take(&mut vectors.unsaved);
            if vectors.stopped.is_some() {
                // A stopped index may hold vectors a later forget hides. Keep none on disk.
                if unsaved > 0 {
                    Disk::Remove
                } else {
                    Disk::Keep
                }
            } else if unsaved >= SAVE_RECORDS
                || (unsaved > 0 && (stopping || saved_at.elapsed() >= SAVE_EVERY))
            {
                Disk::Save(vectors.encode())
            } else {
                vectors.unsaved = unsaved;
                Disk::Keep
            }
        };
        let result = match disk {
            Disk::Keep => Ok(()),
            Disk::Remove => source.remove(),
            Disk::Save(bytes) => {
                saved_at = Instant::now();
                source.save(&bytes)
            }
        };
        if let Err(error) = result {
            eprintln!("atticdb: cannot save the vector index: {error}");
            if let Ok(mut vectors) = shared.lock() {
                vectors.unsaved = vectors.unsaved.max(1);
            }
        }
        if stopping {
            return;
        }
        std::thread::park_timeout(IDLE);
    }
}

impl Drop for VectorIndexer {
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

    fn mark(lsn: u64) -> Mark {
        Mark { kind: Kind::Turn as u8, txn: lsn, commit_time_ns: lsn * 10, tenant: 1 }
    }

    #[test]
    fn files_round_trip_and_reject_damage() {
        let mut vectors = Vectors::new("m", 3, usize::MAX);
        assert!(vectors.add(1, 1, mark(1), Some(&[1.0, 0.0, 0.0])));
        assert!(vectors.add(1, 2, mark(2), None), "a record without text");
        assert!(vectors.add(2, 3, mark(3), Some(&[0.0, 3.0, 4.0])));
        assert!(vectors.add(1, 4, mark(4), Some(&[0.0, 0.0, 0.0])), "zero isn't indexed");
        assert!(vectors.add(1, 5, mark(5), Some(&[0.6, 0.8, 0.0])));
        let bytes = vectors.encode();
        let loaded = Vectors::decode(&bytes, "m", 3, usize::MAX).unwrap();
        assert_eq!((loaded.lsn, loaded.mark, loaded.records), (5, Some(mark(5)), 3));
        assert_eq!((loaded.forget_floor, loaded.bytes), (5, vectors.bytes));
        assert_eq!(loaded.top(1, &[1.0, 0.0, 0.0], u64::MAX, 5), [1, 5]);
        assert_eq!(loaded.top(1, &[0.0, 1.0, 0.0], u64::MAX, 5), [5, 1]);
        assert_eq!(loaded.top(1, &[1.0, 0.0, 0.0], 5, 5), [1], "below is exclusive");
        assert_eq!(loaded.top(1, &[1.0, 0.0, 0.0], u64::MAX, 1), [1]);
        assert_eq!(loaded.top(2, &[0.0, 0.0, 9.0], u64::MAX, 5), [3]);
        assert_eq!(loaded.top(3, &[1.0, 0.0, 0.0], u64::MAX, 5), Vec::<u64>::new());
        assert_eq!(loaded.top(1, &[0.0; 3], u64::MAX, 5), Vec::<u64>::new(), "zero query");
        assert_eq!(loaded.top(1, &[1.0; 2], u64::MAX, 5), Vec::<u64>::new(), "wrong length");

        let mut flipped = bytes.clone();
        flipped[20] ^= 1;
        let cases: [(&str, &[u8], &str, usize, &str); 5] = [
            ("flipped byte", &flipped, "m", 3, "corrupt index file"),
            ("cut short", &bytes[..bytes.len() - 1], "m", 3, "corrupt index file"),
            ("empty", &[], "m", 3, "corrupt index file"),
            ("other model", &bytes, "n", 3, "another model"),
            ("other dim", &bytes, "m", 4, "another model"),
        ];
        for (case, bytes, model, dim, want) in cases {
            let got = Vectors::decode(bytes, model, dim, usize::MAX).map(|_| ());
            assert_eq!(got, Err(want.to_owned()), "{case}");
        }
    }

    #[test]
    fn quantized_scores_stay_close_to_exact_cosine() {
        let a = [0.3f32, -0.2, 0.9, 0.1];
        let b = [0.25f32, -0.1, 0.8, -0.3];
        let exact: f32 = {
            let (a, b) = (unit(&a).unwrap(), unit(&b).unwrap());
            a.iter().zip(&b).map(|(x, y)| x * y).sum()
        };
        let (scale, codes) = quantize(&b).unwrap();
        let query = unit(&a).unwrap();
        let approx: f32 = query.iter().zip(&codes).map(|(q, &c)| q * f32::from(c)).sum::<f32>();
        assert!((approx * scale - exact).abs() < 0.01, "{} vs {exact}", approx * scale);
        assert_eq!(quantize(&[f32::NAN, 1.0]), None);
    }

    #[test]
    fn the_budget_stops_growth_and_keeps_the_lsn() {
        let mut vectors = Vectors::new("m", 2, 2 * (2 + ROW_OVERHEAD));
        assert!(vectors.add(1, 1, mark(1), Some(&[1.0, 0.0])));
        assert!(vectors.add(1, 2, mark(2), Some(&[0.0, 1.0])));
        assert!(!vectors.add(1, 3, mark(3), Some(&[1.0, 1.0])));
        assert!(vectors.stopped.as_deref().is_some_and(|why| why.contains("budget")));
        assert_eq!((vectors.lsn, vectors.records), (2, 2));
    }
}
