//! The vector index behind hybrid search (D121).
//!
//! It is derived state, like the word index. Writes never wait for it. A thread embeds
//! durable turns and facts in LSN order, off the writer, and keeps 1 vector per record. Search
//! scans a tenant's vectors exactly (D3) and reads each candidate through the normal read
//! path, so a stale or partial index can miss hits, never show a wrong one.
//!
//! The thread saves the index to `VECTORS` once the records processed since the last save
//! reach 4,096 or a tenth of the vectors held, whichever is more, and when the engine drops.
//! So the bytes written stay within a small multiple of the index size. The file names the
//! model and the LSN it covers, with that record's header. Open loads it in the background
//! and catches up from there. A missing, corrupt or foreign file, or one from another model,
//! is rebuilt from the tape. The tape is never changed.
//!
//! No vector of forgotten text stays in memory or on disk:
//! - The builder skips a record hidden when it reads it.
//! - A forget it reads later resets the index and deletes the file. The rebuild skips the
//!   hidden records.
//! - At drop it saves only if no forget waits in the records it hasn't reached. Else it
//!   deletes the file.
//! - Once the index stops, by its budget or an error, it deletes its file and is never saved
//!   again. It still reads record headers, and a forget clears its vectors.
//! - A save is skipped, and a load refused, when a durable forget is newer than the index.
//! - With no model, the engine deletes the file at open and after each forget's ack.

use crate::embed::Embedder;
use crate::error::lock;
use crate::rank::Candidate;
use crate::search_index::fields;
use crate::state::State;
use crate::vector_file::{head, read_all, stale, Mark, FILE, MAGIC, NEXT, VERSION};
use atticdb_tape::{DurableReads, Io, Kind};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Records read and embedded per batch.
const BATCH: u64 = 256;
/// How long the builder sleeps when it has caught up.
const IDLE: Duration = Duration::from_millis(20);
/// Save once at least this many records were processed since the last save...
const SAVE_RECORDS: u64 = 4096;
/// ...and at least the vectors held divided by this.
const SAVE_SHARE: u64 = 10;
/// How long the builder waits to save again after a save failed.
const RETRY: Duration = Duration::from_secs(60);
/// Bytes encoded before each write while saving.
const SAVE_CHUNK: usize = 1 << 20;
/// Heap cost charged per vector beyond its codes: LSN, scale and growth slack.
const ROW_OVERHEAD: usize = 16;
/// Rows whose integer dots a search takes per call into the kernel.
const SCAN_BLOCK: usize = 256;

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
    /// A stopped index has read every record header up to here for forgets.
    scanned: u64,
    /// Searches that scanned rows, since this index was built, loaded or reset.
    pub(crate) searches: AtomicU64,
    /// Rows those searches scored exactly in their second pass.
    pub(crate) rescored: AtomicU64,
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
            scanned: 0,
            searches: AtomicU64::new(0),
            rescored: AtomicU64::new(0),
        }
    }

    /// Drops every vector. The next catch-up starts from LSN 1.
    fn reset(&mut self, forget_floor: u64) {
        let (model, dim, budget, rebuilt) =
            (std::mem::take(&mut self.model), self.dim, self.budget, self.rebuilt.take());
        *self = Self { rebuilt, forget_floor, unsaved: 1, ..Self::new(&model, dim, budget) };
    }

    /// Drops every vector of a stopped index, which stays stopped.
    fn clear(&mut self, forget_floor: u64) {
        (self.lsn, self.mark, self.records, self.bytes) = (0, None, 0, 0);
        self.tenants.clear();
        self.forget_floor = forget_floor;
    }

    /// Whether enough records were processed since the last save to write the index again.
    fn due(&self) -> bool {
        self.unsaved >= SAVE_RECORDS.max(self.records as u64 / SAVE_SHARE)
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
            debug_assert!(
                quantized(scale, &codes.iter().map(|&code| code as u8).collect::<Vec<_>>()),
                "error() needs every row to pass the load check"
            );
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

    /// Up to `k` LSNs below `below` that `keep` keeps, most similar to `query` first. Ties go
    /// newest first.
    ///
    /// A row's score is the unit query in f32 times its codes times its scale. The scan
    /// finds the top in 2 passes (D132):
    /// - It quantizes the query too and takes integer dot products. They are fast, and off
    ///   by at most [`error`]. A row more than twice that below the running `k`th best can't
    ///   make the top, so it is dropped. The rest are candidates.
    /// - It scores the candidates exactly, as 1 f32 pass did before.
    ///
    /// So the result is the exact scan's, ties included. `keep` runs only for candidates. It
    /// must not depend on how often it is called.
    pub(crate) fn top(
        &self,
        tenant: u32,
        query: &[f32],
        below: u64,
        k: usize,
        keep: impl Fn(u64) -> bool,
    ) -> Vec<u64> {
        let Some(rows) = self.tenants.get(&tenant) else { return Vec::new() };
        let Some(exact) = unit(query).filter(|query| query.len() == self.dim) else {
            return Vec::new();
        };
        // `quantize` takes the same unit vector as `exact`.
        let Some((query_scale, coarse)) = quantize(query) else { return Vec::new() };
        if k == 0 {
            return Vec::new();
        }
        let query_scale = f64::from(query_scale);
        let slack = 2.0 * error(&exact, &coarse, query_scale);
        // The lowest coarse score a candidate may have: the `k`th best's minus the slack.
        let floor = |best: &BinaryHeap<Reverse<Candidate>>| match best.peek() {
            Some(Reverse(least)) if best.len() == k => least.score - slack,
            _ => f64::NEG_INFINITY,
        };
        let end = rows.lsns.partition_point(|&lsn| lsn < below);
        let mut best = BinaryHeap::with_capacity(k + 1);
        let mut near: Vec<(f64, usize)> = Vec::new();
        let mut prune_at = (4 * k).max(1024);
        // The integer dots come a block of rows at a time, so the CPU check runs per block.
        let mut dots = [0i32; SCAN_BLOCK];
        for start in (0..end).step_by(SCAN_BLOCK) {
            let stop = (start + SCAN_BLOCK).min(end);
            let dots = &mut dots[..stop - start];
            let codes = &rows.codes[start * self.dim..stop * self.dim];
            atticdb_sys::dot_i8_rows(&coarse, codes, dots);
            for (row, &dot) in (start..stop).zip(dots.iter()) {
                let (lsn, scale) = (rows.lsns[row], rows.scales[row]);
                let score = f64::from(dot) * f64::from(scale) * query_scale;
                if score < floor(&best) || !keep(lsn) {
                    continue;
                }
                near.push((score, row));
                best.push(Reverse(Candidate { score, lsn }));
                if best.len() > k {
                    best.pop();
                }
                if near.len() >= prune_at {
                    let floor = floor(&best);
                    near.retain(|&(score, _)| score >= floor);
                    prune_at = (2 * near.len()).max(prune_at);
                }
            }
        }
        let floor = floor(&best);
        near.retain(|&(score, _)| score >= floor);
        self.searches.fetch_add(1, Ordering::Relaxed);
        self.rescored.fetch_add(near.len() as u64, Ordering::Relaxed);
        let mut best = BinaryHeap::with_capacity(k + 1);
        for (_, row) in near {
            let codes = &rows.codes[row * self.dim..(row + 1) * self.dim];
            let dot: f32 = exact.iter().zip(codes).map(|(q, &code)| q * f32::from(code)).sum();
            let lsn = rows.lsns[row];
            best.push(Reverse(Candidate { score: f64::from(dot * rows.scales[row]), lsn }));
            if best.len() > k {
                best.pop();
            }
        }
        let mut best: Vec<Candidate> = best.into_iter().map(|Reverse(found)| found).collect();
        best.sort_unstable_by(|a, b| b.cmp(a));
        best.into_iter().map(|found| found.lsn).collect()
    }

    /// Gives `sink` the file's bytes in order, in pieces of about [`SAVE_CHUNK`]: header,
    /// tenants, rows, then a CRC32C of all before it.
    fn encode<E>(&self, mut sink: impl FnMut(&[u8]) -> Result<(), E>) -> Result<(), E> {
        let mut out = Vec::with_capacity(SAVE_CHUNK + 64 + self.dim);
        let mut crc = atticdb_tape::Crc32c::new();
        let mut flush = |out: &mut Vec<u8>, at_least: usize| {
            if out.len() < at_least {
                return Ok(());
            }
            crc.update(out);
            let sent = sink(out);
            out.clear();
            sent
        };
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
                flush(&mut out, SAVE_CHUNK)?;
            }
        }
        flush(&mut out, 0)?;
        drop(flush);
        sink(&crc.finish().to_le_bytes())
    }

    /// Reads a file [`Vectors::encode`] wrote for `model` and `dim`. The error says why it
    /// can't be used.
    fn decode(bytes: &[u8], model: &str, dim: usize, budget: usize) -> Result<Self, String> {
        let corrupt = || "corrupt index file".to_owned();
        let head = head(bytes)?;
        if head.dim != dim || head.model != model.as_bytes() {
            return Err("another model".into());
        }
        let mut vectors = Self::new(model, dim, budget);
        (vectors.lsn, vectors.mark) = (head.lsn, head.mark);
        let mut read = Cursor(head.rows);
        for _ in 0..read.u32()? {
            let tenant = read.u32()?;
            let count = read.u64()?;
            let mut rows = Rows::default();
            for _ in 0..count {
                let lsn = read.u64()?;
                let scale = f32::from_le_bytes(*read.array::<4>()?);
                let codes = read.take(dim)?;
                let ascending = rows.lsns.last().is_none_or(|&last| last < lsn);
                if !ascending || lsn > vectors.lsn || !quantized(scale, codes) {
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

/// The most a stored row's norm can be: a unit vector with each value moved at most
/// `scale / 2`, where `scale` is at most 1/127.
fn row_norm(dim: usize) -> f64 {
    1.0 + (dim as f64).sqrt() / 254.0
}

/// Whether a loaded row could come from [`quantize`]. [`error`] relies on it. The scale is
/// in (0, 1/127], with float slack. No code is -128. The norm is within [`row_norm`].
fn quantized(scale: f32, codes: &[u8]) -> bool {
    let scale_ok = scale > 0.0 && f64::from(scale) <= (1.0 + 1e-5) / 127.0;
    let codes_ok = codes.iter().all(|&code| code != 0x80);
    let norm = || {
        let sum: f64 = codes.iter().map(|&code| f64::from(code as i8).powi(2)).sum();
        sum.sqrt() * f64::from(scale)
    };
    scale_ok && codes_ok && norm() <= row_norm(codes.len()) * 1.001
}

/// The most a row's coarse score can differ from its exact score, for this query.
///
/// Call `coarse * query_scale - exact` the residual. The coarse score is the exact one plus
/// the residual times the row. By Cauchy-Schwarz that gap is at most the residual's norm
/// times [`row_norm`]. The exact score's f32 sum also rounds. Each of its terms, times the
/// scale, is at most `|q_i|`. So their sum is at most `sqrt(dim)`, and the rounding stays
/// under `(dim + 2) * f32::EPSILON * sqrt(dim)`. That is about 5e-4 at 256 dims. The total
/// is padded by 1%.
fn error(exact: &[f32], coarse: &[i8], query_scale: f64) -> f64 {
    let dim = exact.len() as f64;
    let residual = exact
        .iter()
        .zip(coarse)
        .map(|(&q, &code)| (f64::from(code) * query_scale - f64::from(q)).powi(2))
        .sum::<f64>()
        .sqrt();
    let rounding = (dim + 2.0) * f64::from(f32::EPSILON) * dim.sqrt();
    (residual * row_norm(exact.len()) + rounding) * 1.01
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
        // A forget the file predates may hide vectors in it, as when no model was there to
        // delete it.
        match stale(&self.reads, vectors.lsn, vectors.mark) {
            Some(why) => Err(why),
            None => Ok(vectors),
        }
    }

    /// Writes the index to [`NEXT`], syncs it and renames it over [`FILE`]. The directory
    /// isn't synced: after a crash an older file, or none, is caught up or rebuilt.
    ///
    /// It encodes under the read lock, so searches and stats go on. Only this thread writes
    /// the index, so nothing waits for the lock meanwhile.
    ///
    /// Right before the rename it looks for a forget in the records the index hasn't read. A
    /// forget acked while the save ran may hide vectors in it. Then it deletes both files and
    /// returns false. The next catch-up resets the index.
    fn save(&self, shared: &RwLock<Vectors>) -> atticdb_tape::Result<bool> {
        let io = self.io.as_ref();
        let next = self.dir.join(NEXT);
        if io.exists(&next)? {
            io.remove(&next)?;
        }
        let failed = |error: String| atticdb_tape::Error::Io(std::io::ErrorKind::Other, error);
        let file = io.create(&next)?;
        let written = (|| {
            let vectors = shared.read().map_err(|_| failed("index lock poisoned".into()))?;
            let mut at = 0u64;
            vectors.encode(|bytes| {
                io.write_at(file, at, bytes)?;
                at += bytes.len() as u64;
                Ok::<(), atticdb_tape::Error>(())
            })?;
            let covered = (vectors.lsn + 1, vectors.forget_floor);
            drop(vectors);
            io.sync_data(file).map(|()| covered)
        })();
        let closed = io.close(file);
        let (from, floor) = written.and_then(|covered| closed.map(|()| covered))?;
        if self.forget_above(from, floor).map_err(failed)?.0 {
            io.remove(&next)?;
            self.remove()?;
            return Ok(false);
        }
        io.rename(&next, &self.dir.join(FILE))?;
        Ok(true)
    }

    /// Whether a forget above `floor` is among the durable records from `from` on, and the
    /// last LSN looked at. Only headers are read, except a forget's.
    fn forget_above(&self, from: u64, floor: u64) -> Result<(bool, u64), String> {
        let end = self.reads.durable_lsn();
        let mut reader = self.reads.reader();
        for lsn in from.max(floor + 1)..=end {
            let forget = reader.read_if(lsn, |header| header.kind == Kind::Forget);
            if forget.map_err(|error| error.to_string())?.is_some() {
                return Ok((true, lsn));
            }
        }
        Ok((false, end))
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

/// Embeds every durable record above the index's LSN, in batches. Stops early when `stop`
/// is set, so a drop never waits for a long rebuild. A stopped index only reads headers, and
/// clears its vectors on a forget.
fn catch_up(source: &Source, shared: &RwLock<Vectors>, stop: &AtomicBool) -> Result<(), String> {
    fn poisoned<T>(_: T) -> String {
        "vector index lock poisoned".to_owned()
    }
    while !stop.load(Ordering::Acquire) {
        let (from, floor, stopped) = {
            let vectors = shared.read().map_err(poisoned)?;
            let from = vectors.lsn.max(vectors.scanned) + 1;
            (from, vectors.forget_floor, vectors.stopped.is_some())
        };
        if stopped {
            let (forget, scanned) = source.forget_above(from, floor)?;
            let mut vectors = shared.write().map_err(poisoned)?;
            if forget {
                vectors.clear(source.reads.durable_lsn());
            }
            vectors.scanned = scanned;
            return Ok(());
        }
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
            shared.write().map_err(poisoned)?.reset(source.reads.durable_lsn());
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
        let mut vectors = shared.write().map_err(poisoned)?;
        for (tenant, lsn, mark, vector) in rows {
            if !vectors.add(tenant, lsn, mark, vector.as_deref()) {
                vectors.scanned = vectors.lsn;
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Owns the vector index and the thread that builds and saves it.
#[derive(Debug)]
pub(crate) struct VectorIndexer {
    vectors: Arc<RwLock<Vectors>>,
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
        let vectors = Arc::new(RwLock::new(Vectors::new(embedder.id(), embedder.dim(), budget)));
        let stop = Arc::new(AtomicBool::new(false));
        let source = Source { reads, state, io, dir, embedder: embedder.clone() };
        let (shared, stopping) = (vectors.clone(), stop.clone());
        let build = move || run(&source, &shared, &stopping, budget);
        let thread = std::thread::Builder::new().name("atticdb-vectors".into()).spawn(build)?;
        Ok(Self { vectors, embedder, stop, thread: Some(thread) })
    }

    /// Runs `f` on the index as it is.
    pub(crate) fn with<T>(&self, f: impl FnOnce(&Vectors) -> T) -> Option<T> {
        self.vectors.read().ok().map(|vectors| f(&vectors))
    }

    /// The model that embeds queries.
    pub(crate) fn embedder(&self) -> &dyn Embedder {
        self.embedder.as_ref()
    }
}

/// What the builder does with the file after a catch-up.
enum Disk {
    Keep,
    Save,
    Remove,
}

/// The builder thread: load or rebuild, follow the tape, save when due and at the end. The
/// write lock is held only to change the index, never across file I/O or sleep.
fn run(source: &Source, shared: &RwLock<Vectors>, stop: &AtomicBool, budget: usize) {
    let floor = source.reads.durable_lsn();
    let loaded = source.load(budget);
    let rejected = match (shared.write(), loaded) {
        (Ok(mut vectors), Ok(saved)) => {
            *vectors = saved;
            false
        }
        (Ok(mut vectors), Err(reason)) => {
            vectors.reset(floor);
            vectors.rebuilt = Some(reason);
            true
        }
        (Err(_), _) => return,
    };
    // A file the load refused is no use, and may hold vectors a forget hides.
    if rejected {
        if let Err(error) = source.remove() {
            eprintln!("atticdb: cannot delete the refused vector index: {error}");
        }
    }
    // A stopped index deletes its file once. It is never saved again.
    let mut removed = false;
    let mut retry_at = Instant::now();
    loop {
        let stopping = stop.load(Ordering::Acquire);
        if let Err(error) = catch_up(source, shared, stop) {
            if let Ok(mut vectors) = shared.write() {
                vectors.stopped = Some(error);
            }
        }
        let Ok(vectors) = shared.read() else { return };
        let (stopped, due, unsaved) = (vectors.stopped.is_some(), vectors.due(), vectors.unsaved);
        let (from, floor) = (vectors.lsn + 1, vectors.forget_floor);
        drop(vectors);
        let disk = if stopped {
            if removed {
                Disk::Keep
            } else {
                Disk::Remove
            }
        } else if stopping {
            // The catch-up was cut short. A forget it didn't reach may hide saved vectors.
            match source.forget_above(from, floor) {
                Ok((false, _)) if unsaved > 0 => Disk::Save,
                Ok((false, _)) => Disk::Keep,
                Ok((true, _)) | Err(_) => Disk::Remove,
            }
        } else if due && Instant::now() >= retry_at {
            // A forget the catch-up didn't reach may hide vectors held. The next one resets.
            match source.forget_above(from, floor) {
                Ok((false, _)) => Disk::Save,
                Ok((true, _)) | Err(_) => Disk::Keep,
            }
        } else {
            Disk::Keep
        };
        let result = match disk {
            Disk::Keep => Ok(false),
            Disk::Remove => source.remove().map(|()| false),
            Disk::Save => source.save(shared),
        };
        match (result, disk) {
            (Ok(_), Disk::Remove) => removed = stopped,
            (Ok(true), Disk::Save) => {
                if let Ok(mut vectors) = shared.write() {
                    vectors.unsaved = vectors.unsaved.saturating_sub(unsaved);
                }
            }
            (Ok(_), _) => {}
            (Err(error), _) => {
                eprintln!("atticdb: cannot save or delete the vector index: {error}");
                retry_at = Instant::now() + RETRY;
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

    fn encoded(vectors: &Vectors) -> Vec<u8> {
        let mut bytes = Vec::new();
        vectors
            .encode(|piece| {
                bytes.extend_from_slice(piece);
                Ok::<_, ()>(())
            })
            .unwrap();
        bytes
    }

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
        let bytes = encoded(&vectors);
        let loaded = Vectors::decode(&bytes, "m", 3, usize::MAX).unwrap();
        assert_eq!((loaded.lsn, loaded.mark, loaded.records), (5, Some(mark(5)), 3));
        assert_eq!((loaded.forget_floor, loaded.bytes), (5, vectors.bytes));
        assert_eq!(loaded.top(1, &[1.0, 0.0, 0.0], u64::MAX, 5, |_| true), [1, 5]);
        assert_eq!(loaded.top(1, &[0.0, 1.0, 0.0], u64::MAX, 5, |_| true), [5, 1]);
        assert_eq!(loaded.top(1, &[1.0, 0.0, 0.0], 5, 5, |_| true), [1], "below is exclusive");
        assert_eq!(loaded.top(1, &[1.0, 0.0, 0.0], u64::MAX, 1, |_| true), [1]);
        assert_eq!(loaded.top(1, &[1.0, 0.0, 0.0], u64::MAX, 5, |lsn| lsn != 1), [5], "kept only");
        assert_eq!(loaded.top(2, &[0.0, 0.0, 9.0], u64::MAX, 5, |_| true), [3]);
        assert_eq!(loaded.top(3, &[1.0, 0.0, 0.0], u64::MAX, 5, |_| true), Vec::<u64>::new());
        assert_eq!(
            loaded.top(1, &[0.0; 3], u64::MAX, 5, |_| true),
            Vec::<u64>::new(),
            "zero query"
        );
        assert_eq!(
            loaded.top(1, &[1.0; 2], u64::MAX, 5, |_| true),
            Vec::<u64>::new(),
            "wrong length"
        );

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
    fn saves_scale_with_the_index_and_stream_in_chunks() {
        let mut vectors = Vectors::new("m", 4, usize::MAX);
        let rows = 3 * SAVE_RECORDS * SAVE_SHARE;
        for lsn in 1..=rows {
            let x = lsn as f32;
            assert!(vectors.add((lsn % 3) as u32, lsn, mark(lsn), Some(&[x, 1.0, -x, 0.5])));
        }
        // 122,880 vectors: a save waits for a tenth of them, not 4,096.
        vectors.unsaved = SAVE_RECORDS;
        assert!(!vectors.due());
        vectors.unsaved = rows / SAVE_SHARE;
        assert!(vectors.due());
        let mut pieces = 0;
        let mut bytes = Vec::new();
        vectors
            .encode(|piece| {
                pieces += 1;
                bytes.extend_from_slice(piece);
                Ok::<_, ()>(())
            })
            .unwrap();
        assert!(pieces > 2, "about 2.4 MiB comes in 1 MiB pieces, then the CRC");
        let loaded = Vectors::decode(&bytes, "m", 4, usize::MAX).unwrap();
        assert_eq!((loaded.lsn, loaded.records), (rows, rows as usize));
        let query = [1.0, 0.0, -1.0, 0.0];
        for tenant in 0..3 {
            let want = vectors.top(tenant, &query, u64::MAX, 5, |_| true);
            assert_eq!(loaded.top(tenant, &query, u64::MAX, 5, |_| true), want, "tenant {tenant}");
        }
    }

    /// A seeded splitmix64 stream of floats in [-1, 1).
    fn floats(seed: u64) -> impl FnMut() -> f32 {
        let mut state = seed;
        move || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            (z >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        }
    }

    /// `rows` random vectors of `dim` for tenant 1, at LSNs 1 to `rows`.
    fn random_index(dim: usize, rows: u64, seed: u64) -> Vectors {
        let mut next = floats(seed);
        let mut vectors = Vectors::new("m", dim, usize::MAX);
        for lsn in 1..=rows {
            let vector: Vec<f32> = (0..dim).map(|_| next()).collect();
            assert!(vectors.add(1, lsn, mark(lsn), Some(&vector)));
        }
        vectors
    }

    /// The row's score as the float scan computes it: f32 query times i8 codes times scale.
    fn score_reference(vectors: &Vectors, query: &[f32], lsn: u64) -> f32 {
        let rows = &vectors.tenants[&1];
        let row = rows.lsns.binary_search(&lsn).unwrap();
        let query = unit(query).unwrap();
        let codes = &rows.codes[row * vectors.dim..(row + 1) * vectors.dim];
        let dot: f32 = query.iter().zip(codes).map(|(q, &code)| q * f32::from(code)).sum();
        dot * rows.scales[row]
    }

    /// The float scan `top` used before the integer scan, kept as the reference.
    fn top_reference(
        vectors: &Vectors,
        tenant: u32,
        query: &[f32],
        below: u64,
        k: usize,
        keep: impl Fn(u64) -> bool,
    ) -> Vec<u64> {
        let Some(rows) = vectors.tenants.get(&tenant) else { return Vec::new() };
        let Some(query) = unit(query).filter(|query| query.len() == vectors.dim) else {
            return Vec::new();
        };
        let dim = vectors.dim;
        let end = rows.lsns.partition_point(|&lsn| lsn < below);
        let mut best = BinaryHeap::with_capacity(k + 1);
        for (row, (&lsn, &scale)) in rows.lsns[..end].iter().zip(&rows.scales).enumerate() {
            if !keep(lsn) {
                continue;
            }
            let codes = &rows.codes[row * dim..(row + 1) * dim];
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

    #[test]
    fn integer_scan_matches_the_float_scan() {
        let dim = 256;
        let vectors = random_index(dim, 2000, 7);
        let mut next = floats(11);
        for case in 0..50u64 {
            // Half the queries sit near a stored row, so their top has a clear leader.
            let mut query: Vec<f32> = (0..dim).map(|_| next()).collect();
            if case % 2 == 0 {
                let rows = &vectors.tenants[&1];
                let row = (case as usize * 37) % 2000;
                let codes = &rows.codes[row * dim..(row + 1) * dim];
                for (q, &code) in query.iter_mut().zip(codes) {
                    *q = f32::from(code) / 127.0 + 0.3 * *q;
                }
            }
            // Every third query also drops LSNs divisible by 3.
            let keep = |lsn: u64| !case.is_multiple_of(3) || !lsn.is_multiple_of(3);
            let below = if case % 5 == 0 { 1500 } else { u64::MAX };
            let want = top_reference(&vectors, 1, &query, below, 10, keep);
            let got = vectors.top(1, &query, below, 10, keep);
            assert_eq!(want.len(), 10, "query {case}");
            assert_eq!(got, want, "query {case}");
            assert!(got.iter().all(|&lsn| lsn < below && keep(lsn)), "query {case}: {got:?}");
            // Hybrid search asks for 100.
            let want = top_reference(&vectors, 1, &query, below, 100, keep);
            assert_eq!(vectors.top(1, &query, below, 100, keep), want, "query {case} at 100");
        }
    }

    #[test]
    fn near_ties_keep_the_float_order() {
        // 40 copies of 50 base rows, each nudged by under 1 code step. Scores then differ by
        // less than the integer scan's error, so only the exact pass can order them.
        let dim = 64;
        let mut next = floats(13);
        let bases: Vec<Vec<f32>> = (0..50).map(|_| (0..dim).map(|_| next()).collect()).collect();
        let mut vectors = Vectors::new("m", dim, usize::MAX);
        for lsn in 1..=2000u64 {
            let base = &bases[(lsn % 50) as usize];
            let vector: Vec<f32> = base.iter().map(|x| x + 0.002 * next()).collect();
            assert!(vectors.add(1, lsn, mark(lsn), Some(&vector)));
        }
        for (case, base) in bases.iter().enumerate().take(20) {
            let query: Vec<f32> = base.iter().map(|x| x + 0.05 * next()).collect();
            for k in [1, 10, 100] {
                let want = top_reference(&vectors, 1, &query, u64::MAX, k, |_| true);
                let got = vectors.top(1, &query, u64::MAX, k, |_| true);
                assert_eq!(got, want, "query {case}, k {k}");
            }
        }
    }

    #[test]
    fn coarse_scores_stay_within_the_error_bound() {
        for (dim, seed) in [(4, 1), (64, 2), (256, 3), (768, 4)] {
            let vectors = random_index(dim, 300, seed);
            let rows = &vectors.tenants[&1];
            let mut next = floats(seed + 100);
            for _ in 0..20 {
                let query: Vec<f32> = (0..dim).map(|_| next()).collect();
                let exact = unit(&query).unwrap();
                let (query_scale, coarse) = quantize(&query).unwrap();
                let bound = error(&exact, &coarse, f64::from(query_scale));
                for (row, codes) in rows.codes.chunks_exact(dim).enumerate() {
                    let approx = f64::from(atticdb_sys::dot_i8(&coarse, codes))
                        * f64::from(rows.scales[row])
                        * f64::from(query_scale);
                    let exact = f64::from(score_reference(&vectors, &query, rows.lsns[row]));
                    assert!((approx - exact).abs() <= bound, "dim {dim}: {approx} vs {exact}");
                }
            }
        }
    }

    #[test]
    fn top_on_an_empty_tenant_or_wrong_dimension_is_empty() {
        let none = Vec::<u64>::new();
        let empty = Vectors::new("m", 4, usize::MAX);
        assert_eq!(empty.top(1, &[1.0, 0.0, 0.0, 0.0], u64::MAX, 10, |_| true), none);
        let vectors = random_index(4, 20, 3);
        let query = [1.0, 0.5, 0.0, -0.5];
        assert_eq!(vectors.top(1, &query, u64::MAX, 3, |_| true).len(), 3);
        assert_eq!(vectors.top(2, &query, u64::MAX, 3, |_| true), none, "other tenant");
        assert_eq!(vectors.top(1, &query[..3], u64::MAX, 3, |_| true), none, "short query");
        assert_eq!(vectors.top(1, &[1.0; 5], u64::MAX, 3, |_| true), none, "long query");
        assert_eq!(vectors.top(1, &[], u64::MAX, 3, |_| true), none, "empty query");
        assert_eq!(vectors.top(1, &[0.0; 4], u64::MAX, 3, |_| true), none, "zero query");
        let nan = [f32::NAN, 1.0, 0.0, 0.0];
        assert_eq!(vectors.top(1, &nan, u64::MAX, 3, |_| true), none, "NaN query");
        assert_eq!(vectors.top(1, &query, u64::MAX, 0, |_| true), none, "k 0");
        assert_eq!(vectors.top(1, &query, 1, 3, |_| true), none, "nothing below LSN 1");
        assert_eq!(vectors.top(1, &query, u64::MAX, 3, |_| false), none, "nothing kept");
        assert_eq!(vectors.top(1, &query, u64::MAX, 50, |_| true).len(), 20, "k over rows");
    }

    #[test]
    fn keep_is_not_called_for_rows_that_cannot_make_the_top() {
        let vectors = random_index(32, 10_000, 5);
        let query: Vec<f32> = {
            let mut next = floats(9);
            (0..32).map(|_| next()).collect()
        };
        let calls = std::cell::Cell::new(0usize);
        let counted = |lsn: u64| {
            calls.set(calls.get() + 1);
            lsn.is_multiple_of(2)
        };
        let got = vectors.top(1, &query, u64::MAX, 10, counted);
        // Random rows in random order enter a top 10 about 10 * ln(1,000) = 69 times.
        assert!(calls.get() < 1_000, "keep was called {} times", calls.get());
        let want = top_reference(&vectors, 1, &query, u64::MAX, 10, |lsn| lsn.is_multiple_of(2));
        assert_eq!(got, want);
        assert_eq!(got.len(), 10);
    }

    #[test]
    fn many_survivors_take_the_prune_path_and_keep_the_float_order() {
        // 3,000 rows a hair apart, so all of them sit within the slack of the 100th best.
        let dim = 64;
        let mut next = floats(17);
        let base: Vec<f32> = (0..dim).map(|_| next()).collect();
        let mut vectors = Vectors::new("m", dim, usize::MAX);
        for lsn in 1..=3000u64 {
            let vector: Vec<f32> = base.iter().map(|x| x + 0.001 * next()).collect();
            assert!(vectors.add(1, lsn, mark(lsn), Some(&vector)));
        }
        let query: Vec<f32> = base.iter().map(|x| x + 0.2 * next()).collect();
        for k in [1, 100] {
            let (searches, rescored) = (&vectors.searches, &vectors.rescored);
            let before = (searches.load(Ordering::Relaxed), rescored.load(Ordering::Relaxed));
            let got = vectors.top(1, &query, u64::MAX, k, |_| true);
            assert_eq!(got, top_reference(&vectors, 1, &query, u64::MAX, k, |_| true), "k {k}");
            let rescored = rescored.load(Ordering::Relaxed) - before.1;
            assert_eq!(searches.load(Ordering::Relaxed), before.0 + 1);
            // Over 1,024 survivors means the scan pruned its candidates at least once.
            assert!(rescored > 1024, "k {k}: {rescored} rescored");
        }
        let kept = |lsn: u64| lsn % 7 != 3;
        let got = vectors.top(1, &query, 2500, 100, kept);
        assert_eq!(got, top_reference(&vectors, 1, &query, 2500, 100, kept));
    }

    #[test]
    fn decode_refuses_rows_quantize_cannot_make() {
        let mut vectors = Vectors::new("m", 4, usize::MAX);
        assert!(vectors.add(1, 1, mark(1), Some(&[0.5, -0.5, 0.5, -0.5])));
        assert!(vectors.add(1, 2, mark(2), Some(&[1.0, 0.0, 0.0, 0.0])));
        assert!(Vectors::decode(&encoded(&vectors), "m", 4, usize::MAX).is_ok());
        let max = 1.0 / 127.0;
        let cases: [(&str, f32, [i8; 4]); 7] = [
            ("zero scale", 0.0, [127, 0, 0, 0]),
            ("negative scale", -max, [127, 0, 0, 0]),
            ("NaN scale", f32::NAN, [127, 0, 0, 0]),
            ("infinite scale", f32::INFINITY, [127, 0, 0, 0]),
            ("scale over 1/127", 1.0 / 100.0, [100, 0, 0, 0]),
            ("code -128", max, [-128, 0, 0, 0]),
            ("norm over a unit vector's", max, [127, 127, 127, 127]),
        ];
        for (case, scale, codes) in cases {
            let mut damaged = Vectors::new("m", 4, usize::MAX);
            assert!(damaged.add(1, 1, mark(1), Some(&[0.5, -0.5, 0.5, -0.5])));
            assert!(damaged.add(1, 2, mark(2), Some(&[1.0, 0.0, 0.0, 0.0])));
            let rows = damaged.tenants.get_mut(&1).unwrap();
            rows.scales[1] = scale;
            rows.codes[4..].copy_from_slice(&codes);
            let got = Vectors::decode(&encoded(&damaged), "m", 4, usize::MAX).map(|_| ());
            assert_eq!(got, Err("corrupt index file".to_owned()), "{case}");
        }
    }

    #[test]
    fn equal_scores_go_newest_first() {
        let mut vectors = Vectors::new("m", 2, usize::MAX);
        for lsn in 1..=6 {
            let vector = if lsn % 2 == 0 { [1.0, 0.0] } else { [0.0, 1.0] };
            assert!(vectors.add(1, lsn, mark(lsn), Some(&vector)));
        }
        assert_eq!(vectors.top(1, &[1.0, 0.0], u64::MAX, 2, |_| true), [6, 4]);
        assert_eq!(vectors.top(1, &[1.0, 0.0], u64::MAX, 4, |_| true), [6, 4, 2, 5]);
        assert_eq!(vectors.top(1, &[1.0, 0.0], u64::MAX, 4, |lsn| lsn != 4), [6, 2, 5, 3]);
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
