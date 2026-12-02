//! Same-layout segment rewrites for `atticdb purge` (design 0011).
//!
//! A rewrite copies a segment to `purge.tmp`, replacing planned payloads with same-length
//! ones. Every frame keeps its segment, offset, length, LSN, txn and commit time. Only the
//! changed frames get a new CRC, and their footers a new `records_crc`. Each segment holds
//! whole transactions, so any mix of old and new segments is a valid tape.

use crate::crc32c::Crc32c;
use crate::dir::{corruption, read_exact, DataDir, Handle, HeldLock, PURGE_TMP};
use crate::frame::{self, Footer, Frame, Header, Kind, HEADER_LEN, MAX_FRAME_SIZE};
use crate::io::{FileId, Io};
use crate::recovery::{verify, Recovered, RecoveryReport};
use crate::{Error, Result};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Rewrites segments of a data directory on a held lock. No tape may be open on it.
pub struct Rewriter {
    dir: DataDir,
}

impl std::fmt::Debug for Rewriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rewriter").field("dir", &self.dir).finish()
    }
}

impl Rewriter {
    /// Opens the existing data directory of `lock`. Like any open, it removes spares and a
    /// leftover `purge.tmp`. It runs no recovery: open a tape on the lock first.
    pub fn open(io: Arc<dyn Io>, lock: &HeldLock) -> Result<Self> {
        let path = lock.path.clone();
        Ok(Self { dir: DataDir::open_held(io, &path, None, 2, lock)? })
    }

    /// The stored segment size.
    pub fn segment_size(&self) -> u64 {
        self.dir.segment_size()
    }

    /// The segment ids, in tape order.
    pub fn segments(&self) -> &[u64] {
        self.dir.segments()
    }

    /// Raises the MANIFEST version to at least `version`, never lowering it. A purge raises
    /// the store to [`crate::MANIFEST_PURGED`] before its first rename.
    pub fn raise_manifest_version(&mut self, version: u32) -> Result<()> {
        self.dir.raise_manifest_version(version)
    }

    /// Rewrites `segment` with a new payload for each record in `planned`, keyed by byte
    /// offset with the header the plan saw. `payload` builds each new payload from the old
    /// one, at the same length.
    ///
    /// It copies the segment to `purge.tmp`, 1 transaction at a time, and checks the copy as
    /// recovery would. Then it syncs the copy, renames it over the segment and syncs the
    /// directory. The rename is the commit point. Before it, an error removes `purge.tmp` and
    /// leaves the segment as it was. A header that differs from the plan, a planned offset
    /// with no record, or a payload of another length is [`Error::InvalidFrame`].
    pub fn rewrite_segment(
        &self,
        segment: u64,
        planned: &BTreeMap<u64, Header>,
        mut payload: impl FnMut(&Header, &[u8]) -> Result<Vec<u8>>,
    ) -> Result<()> {
        if !self.dir.segments().contains(&segment) {
            return Err(Error::Configuration(format!("segment {segment} is not in the MANIFEST")));
        }
        let io = self.dir.io.clone();
        let (size, path) = (self.dir.segment_size(), self.dir.segment_path(segment));
        let tmp = self.dir.path.join(PURGE_TMP);
        if io.exists(&tmp)? {
            io.remove(&tmp)?;
        }
        let copied = (|| {
            let source = Handle::open(io.clone(), &path)?;
            if io.len(source.id)? != size {
                return Err(corruption(0, segment, 0, "invalid segment length"));
            }
            let copy = Handle::create(io.clone(), &tmp)?;
            io.allocate(copy.id, size)?;
            let mut from = Window::new(io.as_ref(), source.id, segment, size);
            copy_segment(&mut from, io.as_ref(), copy.id, planned, &mut payload)?;
            let mut to = Window::new(io.as_ref(), copy.id, segment, size);
            check_copy(&mut from, &mut to, planned)?;
            io.sync_data(copy.id).map_err(|e| Error::SyncFailed(e.to_string()))
            // Both handles close here, before the rename. Windows can't rename an open file.
        })();
        let renamed = copied.and_then(|()| io.rename(&tmp, &path));
        if let Err(error) = renamed {
            // Best effort: the next open removes it too.
            if io.exists(&tmp).unwrap_or(false) {
                let _ = io.remove(&tmp);
            }
            return Err(error);
        }
        io.sync_dir(&self.dir.path).map_err(|e| Error::SyncFailed(e.to_string()))
    }
}

/// A read buffer over 1 segment file. A frame is at most [`MAX_FRAME_SIZE`], so 2 of them fit.
struct Window<'a> {
    io: &'a dyn Io,
    file: FileId,
    segment: u64,
    size: u64,
    base: u64,
    bytes: Vec<u8>,
}

impl<'a> Window<'a> {
    fn new(io: &'a dyn Io, file: FileId, segment: u64, size: u64) -> Self {
        Self { io, file, segment, size, base: 0, bytes: Vec::new() }
    }

    /// The `len` bytes at `at`. Past the segment's end is corruption.
    fn get(&mut self, at: u64, len: usize) -> Result<&[u8]> {
        let end = at.checked_add(len as u64).filter(|&end| end <= self.size);
        let end = end.ok_or_else(|| corruption(0, self.segment, at, "frame past segment end"))?;
        if at < self.base || end > self.base + self.bytes.len() as u64 {
            let want = (self.size - at).min((2 * MAX_FRAME_SIZE).max(len) as u64) as usize;
            self.bytes.resize(want, 0);
            read_exact(self.io, self.file, at, &mut self.bytes)?;
            self.base = at;
        }
        let start = (at - self.base) as usize;
        Ok(&self.bytes[start..start + len])
    }
}

/// A record or footer: its frame, offset and stored bytes.
type Stored = (Frame, u64, Vec<u8>);

/// Walks a segment's frames from offset 0, calling `transaction` with each whole
/// transaction's records and its footer. Returns the offset where the zero tail starts.
fn walk(
    window: &mut Window<'_>,
    mut transaction: impl FnMut(&[Stored], Stored) -> Result<()>,
) -> Result<u64> {
    let (segment, size) = (window.segment, window.size);
    let (mut offset, mut records) = (0u64, Vec::new());
    while offset + HEADER_LEN as u64 <= size {
        let head = window.get(offset, HEADER_LEN)?;
        if head[..8].iter().all(|&byte| byte == 0) {
            break;
        }
        let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if !(HEADER_LEN..=MAX_FRAME_SIZE).contains(&len) {
            return Err(corruption(0, segment, offset, "invalid frame length"));
        }
        let bytes = window.get(offset, len)?.to_vec();
        let (found, _) = frame::decode(&bytes, segment, offset)
            .map_err(|error| corruption(0, segment, offset, error))?;
        let at = offset;
        offset += len as u64;
        if found.header.kind == Kind::Footer {
            transaction(&records, (found, at, bytes))?;
            records.clear();
        } else {
            records.push((found, at, bytes));
        }
    }
    if let Some((record, at, _)) = records.first() {
        return Err(corruption(record.header.lsn, segment, *at, "transaction without a footer"));
    }
    Ok(offset)
}

/// Writes the segment in `from` to `copy`, 1 transaction at a time, with planned payloads
/// replaced. The zero tail is left to the allocation, apart from any nonzero bytes in it.
fn copy_segment(
    from: &mut Window<'_>,
    io: &dyn Io,
    copy: FileId,
    planned: &BTreeMap<u64, Header>,
    payload: &mut impl FnMut(&Header, &[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    let segment = from.segment;
    let mut used = 0;
    let end = walk(from, |records, footer| {
        let start = records.first().map_or(footer.1, |(_, at, _)| *at);
        let (mut out, mut crcs, mut changed) = (Vec::new(), Crc32c::new(), false);
        for (record, at, bytes) in records {
            let rewritten;
            let bytes = match planned.get(at) {
                None => bytes,
                Some(header) if *header != record.header => {
                    return Err(Error::InvalidFrame(format!(
                        "the record at segment {segment}, offset {at} differs from the plan"
                    )));
                }
                Some(header) => {
                    let new = payload(header, &record.payload)?;
                    if new.len() != record.payload.len() {
                        return Err(Error::InvalidFrame(format!(
                            "a new payload must keep its length, {} bytes",
                            record.payload.len()
                        )));
                    }
                    let frame = Frame { header: header.clone(), payload: new };
                    rewritten = frame::encode(&frame, segment, *at)?;
                    (used, changed) = (used + 1, true);
                    &rewritten
                }
            };
            crcs.update(&bytes[..4]);
            out.extend_from_slice(bytes);
        }
        let (footer, at, bytes) = footer;
        if changed {
            let mut end = Footer::decode(&footer.payload)
                .map_err(|error| corruption(footer.header.lsn, segment, at, error))?;
            end.records_crc = crcs.finish();
            let frame = Frame { header: footer.header, payload: end.encode().to_vec() };
            out.extend_from_slice(&frame::encode(&frame, segment, at)?);
        } else {
            out.extend_from_slice(&bytes);
        }
        io.write_at(copy, start, &out)
    })?;
    if used != planned.len() {
        return Err(Error::InvalidFrame(format!(
            "{} planned records are not in segment {segment}",
            planned.len() - used
        )));
    }
    let mut offset = end;
    while offset < from.size {
        let len = (from.size - offset).min(1 << 20) as usize;
        let chunk = from.get(offset, len)?;
        if chunk.iter().any(|&byte| byte != 0) {
            io.write_at(copy, offset, chunk)?;
        }
        offset += len as u64;
    }
    Ok(())
}

/// Checks the copy in `to` against the segment in `from`, as recovery would read it. Every
/// frame decodes at its offset with the same header and length. Footers keep their fields but
/// `records_crc`, and each transaction passes recovery's footer check. Frames outside the plan
/// and the tail are byte-identical.
fn check_copy(
    from: &mut Window<'_>,
    to: &mut Window<'_>,
    planned: &BTreeMap<u64, Header>,
) -> Result<()> {
    let segment = from.segment;
    let differs = |at: u64, why: &str| {
        Error::InvalidFrame(format!("the copy of segment {segment} differs at offset {at}: {why}"))
    };
    let mut chain: Option<Recovered> = None;
    let end = walk(to, |records, footer| {
        for (record, at, bytes) in records.iter().chain(std::iter::once(&footer)) {
            let old = from.get(*at, bytes.len())?;
            let (old, _) = frame::decode(old, segment, *at).map_err(|_| differs(*at, "length"))?;
            if old.header != record.header || old.payload.len() != record.payload.len() {
                return Err(differs(*at, "header"));
            }
            let kept = record.header.kind != Kind::Footer && !planned.contains_key(at);
            if kept && old.payload != record.payload {
                return Err(differs(*at, "an unplanned record changed"));
            }
            if record.header.kind == Kind::Footer {
                let old = Footer::decode(&old.payload).map_err(|_| differs(*at, "footer"))?;
                let new = Footer::decode(&record.payload).map_err(|_| differs(*at, "footer"))?;
                if (Footer { records_crc: old.records_crc, ..new }) != old {
                    return Err(differs(*at, "footer"));
                }
            }
        }
        let (footer, at, _) = &footer;
        let first = records.first().map_or(&footer.header, |(record, _, _)| &record.header);
        let state = chain.take().unwrap_or_else(|| Recovered {
            txn: first.txn.saturating_sub(1),
            report: RecoveryReport {
                durable_lsn: first.lsn.saturating_sub(1),
                ..RecoveryReport::default()
            },
            ..Recovered::default()
        });
        let start = records.first().map_or(*at, |(_, at, _)| *at);
        let mut bytes = Vec::new();
        let mut placed = Vec::new();
        for (record, at, stored) in records {
            placed.push((record.clone(), at - start));
            bytes.extend_from_slice(stored);
        }
        verify(&placed, footer, &state, &bytes).map_err(|_| differs(*at, "transaction"))?;
        let end = Footer::decode(&footer.payload).map_err(|_| differs(*at, "footer"))?;
        chain = Some(Recovered {
            txn: footer.header.txn,
            commit_time_ns: footer.header.commit_time_ns,
            synced_lsn: end.synced_lsn,
            report: RecoveryReport { durable_lsn: footer.header.lsn, ..RecoveryReport::default() },
            ..Recovered::default()
        });
        Ok(())
    })?;
    let mut offset = end;
    while offset < from.size {
        let len = (from.size - offset).min(1 << 20) as usize;
        if from.get(offset, len)? != to.get(offset, len)? {
            return Err(differs(offset, "tail"));
        }
        offset += len as u64;
    }
    Ok(())
}
