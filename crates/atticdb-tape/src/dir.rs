//! Locked directory metadata and atomic replacements.

use crate::crc32c::crc32c;
use crate::io::{lock, FileId, Io, LockGuard};
use crate::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) struct Handle {
    pub io: Arc<dyn Io>,
    pub id: FileId,
}

impl Handle {
    pub fn open(io: Arc<dyn Io>, path: &Path) -> Result<Self> {
        let id = io.open(path)?;
        Ok(Self { io, id })
    }

    pub fn create(io: Arc<dyn Io>, path: &Path) -> Result<Self> {
        let id = io.create(path)?;
        Ok(Self { io, id })
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.io.close(self.id);
    }
}

/// Installs bytes using write, file sync, rename, then directory sync.
pub fn atomic_install(io: Arc<dyn Io>, dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    if io.exists(&tmp)? {
        io.remove(&tmp)?;
    }
    let file = Handle::create(io.clone(), &tmp)?;
    io.write_at(file.id, 0, bytes)?;
    io.sync_data(file.id).map_err(|e| Error::SyncFailed(e.to_string()))?;
    io.rename(&tmp, &dir.join(name))?;
    io.sync_dir(dir).map_err(|e| Error::SyncFailed(e.to_string()))
}

/// Keeps one zero-filled `spare.zdb` for the next roll, built as `spare.tmp`.
///
/// Zeroed blocks make each later segment sync a data flush only. Failures retry at the next call.
#[cfg(any(test, feature = "sim"))]
pub fn make_spare(
    io: Arc<dyn Io>,
    dir: &Path,
    size: u64,
    floor: u64,
    space: &Mutex<()>,
) -> Result<()> {
    make_spare_status(io, dir, size, floor, space).map(|_| ())
}

/// Why a spare fill was skipped after allocation succeeded.
pub(crate) enum SpareStatus {
    Ready,
    SkippedFill,
}

pub(crate) fn make_spare_status(
    io: Arc<dyn Io>,
    dir: &Path,
    size: u64,
    floor: u64,
    space: &Mutex<()>,
) -> Result<SpareStatus> {
    enum Reservation {
        File(Handle),
        Skipped(Option<u64>),
    }

    let (tmp, spare) = (dir.join("spare.tmp"), dir.join("spare.zdb"));
    let reservation = {
        // The writer checks and reserves under the same lock, so both never pass on the same bytes.
        let _space = lock(space)?;
        if io.exists(&spare)? {
            return Ok(SpareStatus::Ready);
        }
        if io.exists(&tmp)? {
            io.remove(&tmp)?;
        }
        // Leave the active segment and a concurrent roll their room above the floor.
        let free = io.available_bytes(dir)?;
        if free < size.saturating_mul(2).saturating_add(floor) {
            return Ok(SpareStatus::Ready);
        }
        let file = Handle::create(io.clone(), &tmp)?;
        // Judge the reservation by this file. Other processes can change volume free space
        // while allocate runs, making a valid reservation look too small by that measure.
        match io.allocate(file.id, size).and_then(|()| io.allocated_bytes(file.id)) {
            Ok(Some(allocated)) if allocated >= size => Reservation::File(file),
            Ok(allocated) => {
                drop(file);
                io.remove(&tmp)?;
                Reservation::Skipped(allocated)
            }
            Err(error) => {
                drop(file);
                io.remove(&tmp)?;
                return Err(error);
            }
        }
    };
    let file = match reservation {
        Reservation::File(file) => file,
        Reservation::Skipped(allocated) => {
            match allocated {
                Some(bytes) => eprintln!(
                    "atticdb: spare segment fill skipped: only {bytes} of {size} bytes allocated"
                ),
                None => {
                    eprintln!("atticdb: spare segment fill skipped: allocated size unavailable")
                }
            }
            return Ok(SpareStatus::SkippedFill);
        }
    };
    let filled = fill_zeros(io.as_ref(), file.id, size);
    drop(file);
    if let Err(error) = filled.and_then(|()| io.rename(&tmp, &spare)) {
        // Free the space now, not at the next call.
        io.remove(&tmp)?;
        return Err(error);
    }
    io.sync_dir(dir).map_err(|e| Error::SyncFailed(e.to_string()))?;
    Ok(SpareStatus::Ready)
}

/// Small synced chunks keep ext4 tape syncs from queuing behind the fill.
fn fill_zeros(io: &dyn Io, file: FileId, size: u64) -> Result<()> {
    let zeros = vec![0; 256 << 10];
    let mut offset = 0;
    while offset < size {
        let count = (size - offset).min(zeros.len() as u64) as usize;
        io.write_at(file, offset, &zeros[..count])?;
        offset += count as u64;
        // A macOS sync is a full device flush, and copy-on-write APFS converts no extents.
        if cfg!(target_os = "linux") || offset == size {
            io.sync_data(file).map_err(|e| Error::SyncFailed(e.to_string()))?;
        }
    }
    Ok(())
}

pub(crate) fn zero_tail(io: &dyn Io, file: FileId, from: u64, size: u64) -> Result<()> {
    io.set_len(file, size)?;
    let zeros = vec![0; 1 << 20];
    let mut offset = from;
    while offset < size {
        let count = (size - offset).min(zeros.len() as u64) as usize;
        io.write_at(file, offset, &zeros[..count])?;
        offset += count as u64;
    }
    Ok(())
}

pub(crate) fn corruption(lsn: u64, segment: u64, offset: u64, reason: impl ToString) -> Error {
    Error::CorruptionDetected { lsn, segment, offset, reason: reason.to_string() }
}

// The `ZDB*` magics and the `.zdb` extension: on-disk format names from before the rename.
// Frozen.
pub(crate) fn encode(magic: &[u8; 8], version: u32, values: &[u64]) -> Vec<u8> {
    let mut bytes = magic.to_vec();
    bytes.extend_from_slice(&version.to_le_bytes());
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&crc32c(&bytes).to_le_bytes());
    bytes
}

pub(crate) fn write_superblock(io: Arc<dyn Io>, path: &Path, durable_lsn: u64) -> Result<()> {
    atomic_install(io, path, "SUPERBLOCK", &encode(b"ZDBSUPER", 1, &[durable_lsn]))
}

pub(crate) fn read(
    io: Arc<dyn Io>,
    path: &Path,
    magic: &[u8; 8],
    version: u32,
) -> Result<Vec<u64>> {
    read_any(io, path, magic, version..=version).map(|(_, values)| values)
}

/// Reads a metadata file whose version is in `versions`. Returns the version and the values.
pub(crate) fn read_any(
    io: Arc<dyn Io>,
    path: &Path,
    magic: &[u8; 8],
    versions: std::ops::RangeInclusive<u32>,
) -> Result<(u32, Vec<u64>)> {
    let file = Handle::open(io.clone(), path)?;
    let len = io.len(file.id)?;
    if !(16..=16 * 1024 * 1024).contains(&len) || (len - 16) % 8 != 0 {
        return Err(corruption(0, 0, 0, "invalid metadata length"));
    }
    let mut bytes = vec![0; len as usize];
    read_exact(io.as_ref(), file.id, 0, &mut bytes)?;
    let end = bytes.len() - 4;
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if &bytes[..8] != magic
        || !versions.contains(&version)
        || bytes[end..] != crc32c(&bytes[..end]).to_le_bytes()
    {
        return Err(corruption(0, 0, 0, "invalid metadata magic, version, or CRC"));
    }
    let values = bytes[12..end].as_chunks::<8>().0.iter().map(|value| u64::from_le_bytes(*value));
    Ok((version, values.collect()))
}

pub(crate) fn read_exact(
    io: &dyn Io,
    file: FileId,
    mut off: u64,
    mut bytes: &mut [u8],
) -> Result<()> {
    while !bytes.is_empty() {
        let count = io.read_at(file, off, bytes)?;
        if count == 0 {
            return Err(Error::Io(std::io::ErrorKind::UnexpectedEof, "short read".into()));
        }
        off += count as u64;
        bytes = &mut bytes[count..];
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) enum SegmentPrepareError {
    NoSpace(Error),
    Storage(Error),
}

impl SegmentPrepareError {
    fn before_manifest(error: Error) -> Self {
        if matches!(error, Error::Io(std::io::ErrorKind::StorageFull, _)) {
            Self::NoSpace(error)
        } else {
            Self::Storage(error)
        }
    }

    fn into_error(self) -> Error {
        match self {
            Self::NoSpace(error) | Self::Storage(error) => error,
        }
    }
}

impl From<Error> for SegmentPrepareError {
    fn from(error: Error) -> Self {
        Self::Storage(error)
    }
}

/// Metadata protected by the directory's exclusive lock.
pub struct DataDir {
    pub(crate) io: Arc<dyn Io>,
    pub(crate) path: PathBuf,
    segments: Vec<u64>,
    segment_size: u64,
    superblock: u64,
    manifest_version: u32,
    /// Shared with a [`HeldLock`] when the caller holds `LOCK` across opens.
    lock: Arc<LockGuard>,
    /// This directory's turn on a [`HeldLock`], given back on drop.
    _claim: Option<Claim>,
    first_spare_fill_skipped: bool,
}

/// The name a purge copies a segment to before it renames the copy over it (design 0011).
pub(crate) const PURGE_TMP: &str = "purge.tmp";

/// A data directory's `LOCK`, held by this process across tape opens.
///
/// `atticdb purge` plans on 1 open, rewrites with none and rebuilds on another. A gap between
/// them would let another process change the tape under its plan (design 0011). So it takes
/// the lock once, passes it in [`crate::TapeOptions::held_lock`], and drops it when done.
/// The lock is released when the last clone and every tape opened on it are dropped.
///
/// 1 tape or [`crate::Rewriter`] uses it at a time. Another open on it while one is open is
/// [`Error::Configuration`].
#[derive(Clone)]
pub struct HeldLock {
    pub(crate) path: PathBuf,
    guard: Arc<LockGuard>,
    busy: Arc<std::sync::atomic::AtomicBool>,
}

/// A directory's turn on a [`HeldLock`]. Dropping it frees the lock for the next open.
struct Claim(Arc<std::sync::atomic::AtomicBool>);

impl Drop for Claim {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

impl std::fmt::Debug for HeldLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldLock").field("path", &self.path).finish_non_exhaustive()
    }
}

impl HeldLock {
    /// Takes `LOCK` in the data directory `path`, which must exist, and writes `pid=<pid>
    /// <holder>` in it, as a tape open writes its address. A held lock is
    /// [`Error::DataDirLocked`].
    pub fn acquire(io: &dyn Io, path: &Path, holder: &str) -> Result<Self> {
        let guard = io.try_lock_exclusive(&path.join("LOCK"))?;
        if let Some(file) = guard.file() {
            io.set_len(file, 0)?;
            io.write_at(file, 0, format!("pid={} {holder}\n", std::process::id()).as_bytes())?;
        }
        let busy = Arc::default();
        Ok(Self { path: path.to_owned(), guard: Arc::new(guard), busy })
    }

    /// Takes the lock's turn, or fails while another directory has it.
    fn claim(&self) -> Result<Claim> {
        use std::sync::atomic::Ordering::{Acquire, Relaxed};
        match self.busy.compare_exchange(false, true, Acquire, Relaxed) {
            Ok(_) => Ok(Claim(self.busy.clone())),
            Err(_) => Err(Error::Configuration("the held lock is in use by another open".into())),
        }
    }
}

/// MANIFEST versions this build reads. Versions 3 and 4 have version 2's layout. Each marks a
/// store whose application payloads may use formats older builds can't read, so those builds
/// refuse it at open, before they read any frame. Version 3: v0.2.0 and earlier. Version 4:
/// v0.4.x and earlier.
pub const MANIFEST_VERSIONS: std::ops::RangeInclusive<u32> = 2..=MANIFEST_PURGED;

/// The MANIFEST version of a store that may hold husks, payloads `atticdb purge` erased
/// (design 0011). Only [`DataDir::raise_manifest_version`] writes it. No new store starts at it.
pub const MANIFEST_PURGED: u32 = 4;

/// MANIFEST versions a new directory may start at.
const MANIFEST_NEW: std::ops::RangeInclusive<u32> = 2..=3;

/// A parsed MANIFEST.
struct Manifest {
    version: u32,
    segment_size: u64,
    segments: Vec<u64>,
}

/// Reads and checks the MANIFEST in the data directory `path`. Takes no lock.
fn read_manifest(io: Arc<dyn Io>, path: &Path) -> Result<Manifest> {
    let path = path.join("MANIFEST");
    let (version, values) = read_any(io.clone(), &path, b"ZDBMANIF", MANIFEST_VERSIONS).map_err(
        |error| match read_any(io, &path, b"ZDBMANIF", 0..=u32::MAX) {
            Ok((version, _)) if version > *MANIFEST_VERSIONS.end() => corruption(
                0,
                0,
                0,
                format!("MANIFEST version {version} is newer than this build reads"),
            ),
            _ => error,
        },
    )?;
    let (stored, segments) =
        values.split_first().ok_or_else(|| corruption(0, 0, 0, "missing segment size"))?;
    if *stored == 0 || usize::try_from(*stored).is_err() {
        return Err(corruption(0, 0, 0, "invalid stored segment size"));
    }
    Ok(Manifest { version, segment_size: *stored, segments: segments.to_vec() })
}

/// Returns the segment size stored in the MANIFEST of the data directory `path`. It neither
/// takes the lock nor writes, so it works while a server holds the directory. A missing
/// MANIFEST is an [`Error::Io`] of kind `NotFound`. A bad one is
/// [`Error::CorruptionDetected`].
pub fn stored_segment_size(io: Arc<dyn Io>, path: &Path) -> Result<u64> {
    read_manifest(io, path).map(|manifest| manifest.segment_size)
}

/// The smallest segment a new directory accepts. It holds 1 transaction of 1 empty record.
const MIN_SEGMENT_SIZE: u64 = (crate::frame::HEADER_LEN * 2 + 32) as u64;

impl std::fmt::Debug for DataDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataDir")
            .field("path", &self.path)
            .field("segments", &self.segments)
            .field("manifest_version", &self.manifest_version)
            .finish()
    }
}

impl DataDir {
    /// Takes the lock before reading or initializing metadata. Real directories must already exist.
    /// `segment_size` sizes a new directory. An existing one keeps its stored size.
    /// Only the sims and tests open a directory this way. The writer uses `open_versioned`.
    #[cfg(any(test, feature = "sim"))]
    pub fn open(
        io: Arc<dyn Io>,
        path: impl AsRef<Path>,
        address: Option<&str>,
        segment_size: u64,
    ) -> Result<Self> {
        Self::open_inner(io, path.as_ref(), address, Some(segment_size), 2, None)
    }

    /// Like [`DataDir::open`]. A new directory gets MANIFEST version `manifest_new`.
    pub fn open_versioned(
        io: Arc<dyn Io>,
        path: impl AsRef<Path>,
        address: Option<&str>,
        segment_size: u64,
        manifest_new: u32,
    ) -> Result<Self> {
        if !MANIFEST_NEW.contains(&manifest_new) {
            return Err(Error::Configuration(format!("unknown manifest version {manifest_new}")));
        }
        Self::open_inner(io, path.as_ref(), address, Some(segment_size), manifest_new, None)
    }

    /// Like [`DataDir::open_versioned`], on `held`. It takes no lock and leaves `LOCK` as it is.
    pub(crate) fn open_held(
        io: Arc<dyn Io>,
        path: &Path,
        segment_size: Option<u64>,
        manifest_new: u32,
        held: &HeldLock,
    ) -> Result<Self> {
        if !MANIFEST_NEW.contains(&manifest_new) {
            return Err(Error::Configuration(format!("unknown manifest version {manifest_new}")));
        }
        if held.path != path {
            return Err(Error::Configuration(format!(
                "the held lock is for {}, not {}",
                held.path.display(),
                path.display()
            )));
        }
        Self::open_inner(io, path, None, segment_size, manifest_new, Some(held))
    }

    pub(crate) fn open_existing(io: Arc<dyn Io>, path: &Path) -> Result<Self> {
        Self::open_inner(io, path, None, None, 2, None)
    }

    fn open_inner(
        io: Arc<dyn Io>,
        path: &Path,
        address: Option<&str>,
        configured: Option<u64>,
        manifest_new: u32,
        held: Option<&HeldLock>,
    ) -> Result<Self> {
        let path = path.to_owned();
        let claim = held.map(HeldLock::claim).transpose()?;
        let guard = match held {
            Some(held) => held.guard.clone(),
            None => Arc::new(io.try_lock_exclusive(&path.join("LOCK"))?),
        };
        // A placeholder until the MANIFEST is read or the configured size is checked below.
        let segment_size = configured.unwrap_or(1);
        let mut dir = Self {
            io,
            path,
            segments: Vec::new(),
            segment_size,
            superblock: 0,
            manifest_version: manifest_new,
            lock: guard,
            _claim: claim,
            first_spare_fill_skipped: false,
        };
        if dir.io.exists(&dir.path.join("MANIFEST"))? {
            let manifest = read_manifest(dir.io.clone(), &dir.path)?;
            dir.manifest_version = manifest.version;
            // The stored size wins over a configured one, which only sizes a new directory.
            dir.segment_size = manifest.segment_size;
            dir.segments = manifest.segments;
            if dir.segments.windows(2).any(|ids| ids[0] >= ids[1]) {
                return Err(corruption(0, 0, 0, "unordered manifest"));
            }
            let last = dir.segments.last().copied().unwrap_or(0);
            for path in dir.io.list(&dir.path)? {
                let name = path.file_name().and_then(|name| name.to_str());
                let id = name
                    .and_then(|name| name.strip_prefix("seg-"))
                    .and_then(|name| name.strip_suffix(".zdb"))
                    .and_then(|id| id.parse::<u64>().ok());
                // Never trust a spare from before a crash. A purge's copy is never a segment
                // until its rename, so a leftover one is dropped too.
                if id.is_some_and(|id| id > last)
                    || matches!(name, Some("spare.tmp" | "spare.zdb" | PURGE_TMP))
                {
                    dir.io.remove(&path)?;
                }
            }
            // A previous open may have unlinked files but failed its directory sync.
            dir.io.sync_dir(&dir.path).map_err(|e| Error::SyncFailed(e.to_string()))?;
            if !dir.io.exists(&dir.path.join("SUPERBLOCK"))? {
                return Err(corruption(0, 0, 0, "missing superblock"));
            }
            let values = read(dir.io.clone(), &dir.path.join("SUPERBLOCK"), b"ZDBSUPER", 1)?;
            if values.len() != 1 {
                return Err(corruption(0, 0, 0, "invalid superblock length"));
            }
            dir.superblock = values[0];
        } else {
            let Some(configured) = configured else {
                return Err(corruption(0, 0, 0, "missing manifest"));
            };
            // Only a new directory takes the configured size, so only it is checked.
            if configured < MIN_SEGMENT_SIZE || usize::try_from(configured).is_err() {
                return Err(Error::Configuration("segment cannot hold a transaction".into()));
            }
            if dir.io.list(&dir.path)?.iter().any(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("seg-"))
            }) {
                return Err(corruption(0, 0, 0, "missing manifest for existing segments"));
            }
            if dir.io.exists(&dir.path.join("SUPERBLOCK"))? {
                let values = read(dir.io.clone(), &dir.path.join("SUPERBLOCK"), b"ZDBSUPER", 1)?;
                if values != [0] {
                    return Err(corruption(0, 0, 0, "missing manifest"));
                }
            }
            dir.install_superblock(0)?;
            dir.install_manifest(&[])?;
        }
        if let Some(file) = dir.lock.file().filter(|_| held.is_none()) {
            let holder = format!("pid={} {}\n", std::process::id(), address.unwrap_or(""));
            dir.io.set_len(file, 0)?;
            dir.io.write_at(file, 0, holder.as_bytes())?;
        }
        Ok(dir)
    }

    /// Returns the segment size stored in the manifest.
    pub fn segment_size(&self) -> u64 {
        self.segment_size
    }

    /// Returns the MANIFEST version on disk.
    pub fn manifest_version(&self) -> u32 {
        self.manifest_version
    }

    /// The device and inode of the held `LOCK`, from its handle. `None` when the I/O backend
    /// has none, as on Windows and on `SimDisk`.
    pub fn lock_identity(&self) -> Option<(u64, u64)> {
        self.lock.identity()
    }

    pub(crate) fn first_spare_fill_skipped(&self) -> bool {
        self.first_spare_fill_skipped
    }

    /// Raises the MANIFEST version to at least `version`, through an atomic install. Never
    /// lowers it: a version 3 store may already hold payloads older builds can't read.
    pub fn raise_manifest_version(&mut self, version: u32) -> Result<()> {
        if !MANIFEST_VERSIONS.contains(&version) {
            return Err(Error::Configuration(format!("unknown manifest version {version}")));
        }
        if version <= self.manifest_version {
            return Ok(());
        }
        let (old, segments) = (self.manifest_version, self.segments.clone());
        self.manifest_version = version;
        self.install_manifest(&segments).inspect_err(|_| self.manifest_version = old)
    }

    /// Asserts that a size passed to recovery or the segment writer is the stored one. Callers
    /// pass [`DataDir::segment_size`], so a mismatch is a bug, never a user setting.
    pub(crate) fn check_segment_size(&self, configured: u64) -> Result<()> {
        if configured != self.segment_size {
            return Err(Error::Configuration(format!(
                "segment size {configured} differs from stored {}",
                self.segment_size
            )));
        }
        Ok(())
    }

    /// Lists prepared segments in scan order.
    pub fn segments(&self) -> &[u64] {
        &self.segments
    }

    /// Returns the last installed durable boundary.
    pub fn superblock(&self) -> u64 {
        self.superblock
    }

    /// Replaces the segment list after its files and names are durable.
    pub fn install_manifest(&mut self, segments: &[u64]) -> Result<()> {
        if segments.windows(2).any(|ids| ids[0] >= ids[1]) {
            return Err(Error::InvalidFrame("unordered manifest".into()));
        }
        let mut values = vec![self.segment_size];
        values.extend_from_slice(segments);
        let manifest = encode(b"ZDBMANIF", self.manifest_version, &values);
        atomic_install(self.io.clone(), &self.path, "MANIFEST", &manifest)?;
        self.segments = segments.to_vec();
        Ok(())
    }

    /// Records a previously synced LSN using atomic replacement.
    pub fn install_superblock(&mut self, durable_lsn: u64) -> Result<()> {
        write_superblock(self.io.clone(), &self.path, durable_lsn)?;
        self.superblock = durable_lsn;
        Ok(())
    }

    /// Returns a numbered segment path.
    pub fn segment_path(&self, id: u64) -> PathBuf {
        self.path.join(format!("seg-{id:016}.zdb"))
    }

    /// Takes the spare or preallocates a segment, then persists its name before installing the manifest.
    pub fn prepare_next_segment(&mut self, size: u64) -> Result<u64> {
        self.prepare_segment(size).map_err(SegmentPrepareError::into_error)
    }

    pub(crate) fn prepare_segment(
        &mut self,
        size: u64,
    ) -> std::result::Result<u64, SegmentPrepareError> {
        self.check_segment_size(size)?;
        let mut id = self.segments.last().copied().unwrap_or(0);
        loop {
            id = id.checked_add(1).ok_or_else(|| Error::InvalidFrame("segment overflow".into()))?;
            if !self.io.exists(&self.segment_path(id))? {
                break;
            }
        }
        let path = self.segment_path(id);
        let spare = self.path.join("spare.zdb");
        if self.segments.is_empty() {
            // The first segment is made at open, off the write path, so zero-fill it too.
            // A failed or skipped fill falls back to preallocation below.
            if let Ok(SpareStatus::SkippedFill) =
                make_spare_status(self.io.clone(), &self.path, size, 0, &Mutex::new(()))
            {
                self.first_spare_fill_skipped = true;
            }
        }
        if self.io.exists(&spare)? {
            self.io.rename(&spare, &path).map_err(SegmentPrepareError::before_manifest)?;
        } else {
            let file = Handle::create(self.io.clone(), &path)
                .map_err(SegmentPrepareError::before_manifest)?;
            if let Err(error) = self.io.allocate(file.id, size) {
                drop(file);
                self.io.remove(&path)?;
                return Err(SegmentPrepareError::before_manifest(error));
            }
            self.io.sync_data(file.id).map_err(|e| Error::SyncFailed(e.to_string()))?;
        }
        self.io.sync_dir(&self.path).map_err(|e| Error::SyncFailed(e.to_string()))?;
        let mut segments = self.segments.clone();
        segments.push(id);
        self.install_manifest(&segments)?;
        Ok(id)
    }
}
