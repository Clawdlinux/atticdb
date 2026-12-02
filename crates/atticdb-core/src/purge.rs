//! The `PURGE` file: where `atticdb purge` stands (design 0011).
//!
//! It holds the state, the current run's target, and the last finished boundary
//! `done_through` with the header of the record there. Every engine open reads it before it
//! loads a checkpoint. While it says running, or can't be read, open replays the full tape:
//! a swapped segment may have made an old checkpoint's retry digests and fact bits stale.
//!
//! Layout, little-endian: magic `ATTICPRG`, u32 version 1, then 7 u64 values: state (0 done,
//! 1 running), target, `done_through`, and the record's kind, txn, commit time and tenant.
//! The mark is 0 when `done_through` is. A CRC32C of all before it ends the file.

use crate::error::Result;
use crate::vector_file::Mark;
use crate::{Engine, EngineError, EngineOptions};
use atticdb_tape::{
    default_free_space_floor, Clock, Header, HeldLock, Io, Kind, Reader, Rewriter, MANIFEST_PURGED,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The file's name in the store's folder.
pub(crate) const FILE: &str = "PURGE";
const MAGIC: &[u8; 8] = b"ATTICPRG";
const VERSION: u32 = 1;
const LEN: usize = 8 + 4 + 7 * 8 + 4;

/// What `PURGE` says about the store's purges.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PurgeStatus {
    /// No purge ran on this store.
    Never,
    /// The last purge finished. Every forget at or below `done_through` is purged. A cut that
    /// dropped that record voids it to 0.
    Done {
        /// The durable LSN the last finished purge covered.
        done_through: u64,
    },
    /// A purge to `target` stopped before it finished. Each open replays the full tape until
    /// `atticdb purge` finishes it.
    Running {
        /// The durable LSN the interrupted run planned to cover.
        target: u64,
        /// What the last finished purge covered.
        done_through: u64,
    },
    /// The file can't be read. Open treats it as running.
    Unreadable(String),
}

/// The parsed file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Marker {
    pub(crate) running: bool,
    pub(crate) target: u64,
    pub(crate) done_through: u64,
    pub(crate) mark: Option<Mark>,
}

impl Marker {
    fn encode(&self) -> Vec<u8> {
        let mark = self.mark.map_or([0; 4], |mark| {
            [u64::from(mark.kind), mark.txn, mark.commit_time_ns, u64::from(mark.tenant)]
        });
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&VERSION.to_le_bytes());
        for value in
            [u64::from(self.running), self.target, self.done_through].into_iter().chain(mark)
        {
            out.extend_from_slice(&value.to_le_bytes());
        }
        let crc = atticdb_tape::crc32c(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> std::result::Result<Self, String> {
        let bad = |why: &str| format!("{FILE}: {why}");
        if bytes.len() != LEN {
            return Err(bad("wrong length"));
        }
        let (body, crc) = bytes.split_at(LEN - 4);
        if atticdb_tape::crc32c(body).to_le_bytes() != crc {
            return Err(bad("bad checksum"));
        }
        if &body[..8] != MAGIC || body[8..12] != VERSION.to_le_bytes() {
            return Err(bad("unknown format"));
        }
        let values: Vec<u64> =
            body[12..].as_chunks::<8>().0.iter().map(|value| u64::from_le_bytes(*value)).collect();
        let [state, target, done_through, kind, txn, commit_time_ns, tenant] = values[..] else {
            return Err(bad("wrong length"));
        };
        let running = match state {
            0 => false,
            1 => true,
            _ => return Err(bad("unknown state")),
        };
        let mark = match done_through {
            0 => None,
            _ => Some(Mark {
                kind: u8::try_from(kind).map_err(|_| bad("bad mark"))?,
                txn,
                commit_time_ns,
                tenant: u32::try_from(tenant).map_err(|_| bad("bad mark"))?,
            }),
        };
        Ok(Self { running, target, done_through, mark })
    }
}

/// Reads `PURGE` without the lock. None when there is none. A read error is unreadable too.
pub(crate) fn read(io: &dyn Io, dir: &Path) -> std::result::Result<Option<Marker>, String> {
    let path = dir.join(FILE);
    let unreadable = |error: atticdb_tape::Error| format!("{FILE}: {error}");
    if !io.exists(&path).map_err(unreadable)? {
        return Ok(None);
    }
    let file = io.open(&path).map_err(unreadable)?;
    let read = (|| {
        let len = io.len(file)?;
        let mut bytes = vec![0; len.min(LEN as u64 + 1) as usize];
        let mut at = 0;
        while at < bytes.len() {
            match io.read_at(file, at as u64, &mut bytes[at..])? {
                0 => break,
                n => at += n,
            }
        }
        bytes.truncate(at);
        Ok(bytes)
    })();
    let _ = io.close(file);
    Marker::decode(&read.map_err(unreadable)?).map(Some)
}

/// Installs `marker` with a file sync, a rename and a directory sync.
pub(crate) fn install(io: Arc<dyn Io>, dir: &Path, marker: &Marker) -> Result<()> {
    Ok(atticdb_tape::atomic_install(io, dir, FILE, &marker.encode())?)
}

/// What `PURGE` in `dir` says. It takes no lock and writes nothing, so it works while a
/// server holds the store.
pub fn purge_status(io: &dyn Io, dir: &Path) -> PurgeStatus {
    match read(io, dir) {
        Ok(None) => PurgeStatus::Never,
        Ok(Some(Marker { running: false, done_through, .. })) => PurgeStatus::Done { done_through },
        Ok(Some(Marker { running: true, target, done_through, .. })) => {
            PurgeStatus::Running { target, done_through }
        }
        Err(error) => PurgeStatus::Unreadable(error),
    }
}

/// Voids `done_through` when an operator cut dropped its record: it is above the durable LSN,
/// or the record there has another header. Open runs this before any write, so a reused LSN
/// can't pass for the purged one. Returns the `done_through` it leaves.
pub(crate) fn check_watermark(
    io: Arc<dyn Io>,
    dir: &Path,
    marker: Marker,
    durable: u64,
    reader: &mut Reader<'_>,
) -> Result<u64> {
    let Some(mark) = marker.mark else { return Ok(marker.done_through) };
    // A filter that keeps nothing reads only the header.
    let mut found = None;
    if marker.done_through <= durable {
        reader.read_if(marker.done_through, |header| {
            found = Some(Mark::of(header));
            false
        })?;
    }
    if found == Some(mark) {
        return Ok(marker.done_through);
    }
    eprintln!(
        "atticdb: a cut dropped LSN {}, where the last purge finished. Its forgets wait again.",
        marker.done_through
    );
    install(io, dir, &Marker { done_through: 0, mark: None, ..marker })?;
    Ok(0)
}

/// Planned rewrites, by segment, then by byte offset with the header the plan saw.
pub(crate) type Plan = BTreeMap<u64, BTreeMap<u64, Header>>;

/// What a purge erases, as planned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PurgePlan {
    /// Forgotten turns and fact revisions that are not husks yet.
    pub records: u64,
    /// Segments that hold them. Each is rewritten once.
    pub segments: usize,
    /// Segments in the store.
    pub total_segments: usize,
    /// Free space each rewrite needs above the free-space floor: 1 segment.
    pub segment_bytes: u64,
    /// The durable LSN the purge covers. Every forget at or below it is purged.
    pub target: u64,
    /// `PURGE` says an earlier run stopped before it finished, or can't be read.
    pub interrupted: bool,
}

/// A planned `atticdb purge` (design 0011). It holds `LOCK` from [`Purge::plan`] until
/// [`Purge::run`] returns or it is dropped, with no gap. Dropping it unrun writes nothing.
pub struct Purge {
    io: Arc<dyn Io>,
    clock: Arc<dyn Clock>,
    dir: PathBuf,
    opts: EngineOptions,
    /// Taken by [`Purge::run`], which drops it before the rebuild opens on the same lock.
    rewriter: Option<Rewriter>,
    plan: Plan,
    summary: PurgePlan,
    /// `PURGE` as it was found, `None` when it can't be read.
    marker: Option<Option<Marker>>,
    /// The header of the record at the target.
    mark: Option<Mark>,
    floor: u64,
    /// Declared last, so the lock outlives every handle above.
    _lock: HeldLock,
}

impl std::fmt::Debug for Purge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Purge").field("dir", &self.dir).field("plan", &self.summary).finish()
    }
}

impl Purge {
    /// Takes `LOCK`, naming `purge` in it, and opens the store for maintenance. Recovery runs
    /// as at any open. Then it plans: every durable turn and fact revision a forget hides,
    /// that is not a husk yet. It writes nothing to the tape. A held lock is
    /// `Storage(DataDirLocked)`.
    pub fn plan(
        io: Arc<dyn Io>,
        clock: Arc<dyn Clock>,
        dir: impl AsRef<Path>,
        mut opts: EngineOptions,
    ) -> Result<Self> {
        let dir = dir.as_ref().to_owned();
        // Never make a store: that is what open does in an empty folder.
        if !io.exists(&dir.join("MANIFEST"))? {
            let missing = format!("{} holds no store", dir.display());
            return Err(atticdb_tape::Error::Io(std::io::ErrorKind::NotFound, missing).into());
        }
        let lock = HeldLock::acquire(io.as_ref(), &dir, "purge")?;
        opts.tape.held_lock = Some(lock.clone());
        let engine = Engine::open_maintenance_with(io.clone(), clock.clone(), &dir, opts.clone())?;
        let (plan, records, target, mark) = engine.purge_plan()?;
        drop(engine);
        let marker = read(io.as_ref(), &dir).ok();
        let rewriter = Rewriter::open(io.clone(), &lock)?;
        let floor = match opts.tape.free_space_floor {
            Some(floor) => floor,
            None => default_free_space_floor(io.total_bytes(&dir)?),
        };
        let summary = PurgePlan {
            records,
            segments: plan.len(),
            total_segments: rewriter.segments().len(),
            segment_bytes: rewriter.segment_size(),
            target,
            interrupted: marker.is_none_or(|marker| marker.is_some_and(|m| m.running)),
        };
        let rewriter = Some(rewriter);
        Ok(Self { io, clock, dir, opts, rewriter, plan, summary, marker, mark, floor, _lock: lock })
    }

    /// What [`Purge::run`] will erase.
    pub fn summary(&self) -> &PurgePlan {
        &self.summary
    }

    /// Erases the plan from disk, then releases `LOCK`.
    ///
    /// Each step is durable before the next. `PURGE` says running, and every checkpoint is
    /// removed. The MANIFEST goes to version 4. Each planned segment is copied with husks for
    /// its forgotten payloads, synced and renamed over the old file. Then the store reopens
    /// with a full replay and saves a full checkpoint, and `PURGE` says done. A crash at any
    /// step leaves each segment old or new. `atticdb purge` again finishes it.
    ///
    /// Before each segment it needs the free-space floor plus 1 segment free, else it stops
    /// with `Storage(DiskFull)`. Nothing is lost then.
    pub fn run(mut self) -> Result<PurgePlan> {
        let (io, dir) = (self.io.clone(), self.dir.clone());
        let old = self.marker.flatten();
        let (done_through, mark) = old.map_or((0, None), |old| (old.done_through, old.mark));
        let target = self.summary.target;
        let mut rewriter = self.rewriter.take().ok_or(atticdb_tape::Error::Poisoned)?;
        if !self.plan.is_empty() || self.summary.interrupted {
            if !self.plan.is_empty() {
                self.room()?;
            }
            // From here, every open loads no checkpoint until `PURGE` says done (0011).
            let running = Marker { running: true, target, done_through, mark };
            install(io.clone(), &dir, &running)?;
            crate::checkpoint::sweep(io.as_ref(), &dir, &[])?;
            if !self.plan.is_empty() {
                // Older builds then refuse the store before they read a husk.
                rewriter.raise_manifest_version(MANIFEST_PURGED)?;
            }
            // A current `VECTORS` holds no vector a forget hides, so it is kept. One with a
            // vector of a record about to be husked goes, whatever its header says. It goes
            // before the first swap, as a rerun plans no husk again. So a rerun can't tell
            // what an interrupted run husked, and drops the file.
            let husked = self.plan.values().flat_map(|planned| planned.values().map(|h| h.lsn));
            let path = dir.join(crate::vector_file::FILE);
            let stale = self.summary.interrupted && io.exists(&path)?;
            if stale || crate::vector_file::holds_any(io.as_ref(), &dir, &husked.collect())? {
                eprintln!(
                    "atticdb: deleted {}: it holds vectors of purged records",
                    path.display()
                );
                io.remove(&path)?;
                io.sync_dir(&dir)?;
            }
            for (&segment, planned) in &self.plan {
                self.room()?;
                rewriter.rewrite_segment(segment, planned, husk)?;
            }
            // The held lock takes 1 open at a time.
            drop(rewriter);
            // Running, so this open replays the whole tape. It also keeps `VECTORS` only
            // when current, and starts with an empty hot cache.
            let engine = Engine::open_maintenance_with(
                io.clone(),
                self.clock.clone(),
                &dir,
                self.opts.clone(),
            )?;
            engine.checkpoint()?;
            drop(engine);
        }
        let done = Marker { running: false, target, done_through: target, mark: self.mark };
        install(io, &dir, &done)?;
        Ok(self.summary)
    }

    /// Fails with `DiskFull` unless the floor plus 1 segment is free.
    fn room(&self) -> Result<()> {
        let needed = self.floor.saturating_add(self.summary.segment_bytes);
        match self.io.available_bytes(&self.dir)? >= needed {
            true => Ok(()),
            false => Err(EngineError::from(atticdb_tape::Error::DiskFull)),
        }
    }
}

/// The husk of a planned turn or fact payload.
fn husk(header: &Header, payload: &[u8]) -> atticdb_tape::Result<Vec<u8>> {
    let husk = match header.kind {
        Kind::Turn => crate::turn::husk(payload),
        Kind::Fact => crate::fact::husk(payload),
        _ => Err(crate::turn::CodecError),
    };
    husk.map_err(|_| atticdb_tape::Error::InvalidFrame(format!("no husk for LSN {}", header.lsn)))
}
