//! The `VECTORS` file's header and the checks that say it is current. Every build has them, so
//! a maintenance open with no model can keep a current file instead of deleting it (0011).

use atticdb_tape::{DurableReads, Header, Io, Kind};
use std::path::Path;

/// The saved vector index, in the store's folder.
pub(crate) const FILE: &str = "VECTORS";
/// Written first, then renamed over [`FILE`].
pub(crate) const NEXT: &str = "VECTORS.next";
pub(crate) const MAGIC: &[u8; 8] = b"ATTICVEC";
pub(crate) const VERSION: u32 = 1;

/// What identifies the record at an LSN. A tape cut and rewritten past that LSN gives it
/// another header. A husk keeps its header, so a purge changes no mark.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Mark {
    pub(crate) kind: u8,
    pub(crate) txn: u64,
    pub(crate) commit_time_ns: u64,
    pub(crate) tenant: u32,
}

impl Mark {
    pub(crate) fn of(header: &Header) -> Self {
        Self {
            kind: header.kind as u8,
            txn: header.txn,
            commit_time_ns: header.commit_time_ns,
            tenant: header.tenant_id,
        }
    }
}

/// A file's header fields, and the rows after them.
#[cfg_attr(
    not(feature = "semantic"),
    allow(dead_code, reason = "only the vector index reads the model and rows")
)]
pub(crate) struct Head<'a> {
    pub(crate) dim: usize,
    pub(crate) model: &'a [u8],
    pub(crate) lsn: u64,
    pub(crate) mark: Option<Mark>,
    pub(crate) rows: &'a [u8],
}

fn corrupt() -> String {
    "corrupt index file".to_owned()
}

/// The next `n` bytes. Running out is a corrupt file.
fn take<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
    let (head, tail) = rest.split_at_checked(n).ok_or_else(corrupt)?;
    *rest = tail;
    Ok(head)
}

/// Checks the CRC32C and reads the header. The rows stay unread.
pub(crate) fn head(bytes: &[u8]) -> Result<Head<'_>, String> {
    let (body, crc) = bytes.split_last_chunk::<4>().ok_or_else(corrupt)?;
    if atticdb_tape::crc32c(body) != u32::from_le_bytes(*crc) {
        return Err(corrupt());
    }
    let mut rest = body;
    let u64 = |bytes: &[u8]| u64::from_le_bytes(bytes.try_into().unwrap_or_default());
    let u32 = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().unwrap_or_default());
    if take(&mut rest, 8)? != MAGIC || u32(take(&mut rest, 4)?) != VERSION {
        return Err(corrupt());
    }
    let dim = u32(take(&mut rest, 4)?) as usize;
    let name_len = take(&mut rest, 2)?;
    let name_len = usize::from(u16::from_le_bytes(name_len.try_into().unwrap_or_default()));
    let model = take(&mut rest, name_len)?;
    let lsn = u64(take(&mut rest, 8)?);
    let mark = match take(&mut rest, 1)?[0] {
        0 => None,
        1 => Some(Mark {
            kind: take(&mut rest, 1)?[0],
            txn: u64(take(&mut rest, 8)?),
            commit_time_ns: u64(take(&mut rest, 8)?),
            tenant: u32(take(&mut rest, 4)?),
        }),
        _ => return Err(corrupt()),
    };
    Ok(Head { dim, model, lsn, mark, rows: rest })
}

/// Why a file covering `lsn`, with the record there marked `mark`, isn't current, if it isn't:
/// it is ahead of the tape, the record there changed, or a forget came after it.
pub(crate) fn stale(reads: &DurableReads, lsn: u64, mark: Option<Mark>) -> Option<String> {
    let durable = reads.durable_lsn();
    if lsn > durable {
        return Some("index ahead of the tape".into());
    }
    let mut reader = reads.reader();
    if lsn > 0 {
        let mut found = None;
        let read = reader.read_if(lsn, |header| {
            found = Some(Mark::of(header));
            false
        });
        if let Err(error) = read {
            return Some(format!("unreadable index file: {error}"));
        }
        if found != mark {
            return Some("index from another tape".into());
        }
    }
    // A forget the file predates may hide vectors in it. Only headers are read.
    for at in lsn + 1..=durable {
        match reader.read_if(at, |header| header.kind == Kind::Forget) {
            Ok(Some(_)) => return Some("a forget after the index".into()),
            Ok(None) => {}
            Err(error) => return Some(format!("unreadable index file: {error}")),
        }
    }
    None
}

/// Keeps `VECTORS` only when it is current by its header, with no model to check it against,
/// and deletes it otherwise. Deletes a leftover `VECTORS.next` either way. Returns why the
/// file went, if it did.
pub(crate) fn keep(
    io: &dyn Io,
    dir: &Path,
    reads: &DurableReads,
) -> atticdb_tape::Result<Option<String>> {
    let (path, next) = (dir.join(FILE), dir.join(NEXT));
    if io.exists(&next)? {
        io.remove(&next)?;
    }
    if !io.exists(&path)? {
        return Ok(None);
    }
    let bytes = read_all(io, &path)?;
    let why = match head(&bytes) {
        Ok(head) => stale(reads, head.lsn, head.mark),
        Err(why) => Some(why),
    };
    if why.is_some() {
        io.remove(&path)?;
    }
    Ok(why)
}

/// Whether the file at `dir` holds a vector of any of `lsns`, by its rows' LSNs. Needs no
/// model. A file that can't be read or parsed counts as holding one.
pub(crate) fn holds_any(
    io: &dyn Io,
    dir: &Path,
    lsns: &std::collections::BTreeSet<u64>,
) -> atticdb_tape::Result<bool> {
    let path = dir.join(FILE);
    if lsns.is_empty() || !io.exists(&path)? {
        return Ok(false);
    }
    let bytes = read_all(io, &path)?;
    let Ok(head) = head(&bytes) else { return Ok(true) };
    let mut rest = head.rows;
    let u64 = |rest: &mut &[u8]| {
        take(rest, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap_or_default()))
    };
    let Ok(tenants) = take(&mut rest, 4) else { return Ok(true) };
    for _ in 0..u32::from_le_bytes(tenants.try_into().unwrap_or_default()) {
        let rows = take(&mut rest, 4).and_then(|_| u64(&mut rest));
        let Ok(rows) = rows else { return Ok(true) };
        for _ in 0..rows {
            // Each row: its LSN, a 4-byte scale, then `dim` codes.
            let Ok(lsn) = u64(&mut rest) else { return Ok(true) };
            if lsns.contains(&lsn) || take(&mut rest, 4 + head.dim).is_err() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) fn read_all(io: &dyn Io, path: &Path) -> atticdb_tape::Result<Vec<u8>> {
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
