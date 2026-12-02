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
use atticdb_tape::{Io, Reader};
use std::path::Path;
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
/// can't pass for the purged one.
pub(crate) fn check_watermark(
    io: Arc<dyn Io>,
    dir: &Path,
    marker: Marker,
    durable: u64,
    reader: &mut Reader<'_>,
) -> Result<()> {
    let Some(mark) = marker.mark else { return Ok(()) };
    // A filter that keeps nothing reads only the header.
    let mut found = None;
    if marker.done_through <= durable {
        reader.read_if(marker.done_through, |header| {
            found = Some(Mark::of(header));
            false
        })?;
    }
    if found == Some(mark) {
        return Ok(());
    }
    eprintln!(
        "atticdb: a cut dropped LSN {}, where the last purge finished. Its forgets wait again.",
        marker.done_through
    );
    install(io, dir, &Marker { done_through: 0, mark: None, ..marker })
}
