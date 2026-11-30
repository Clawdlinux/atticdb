use crate::support::*;
use atticdb_tape::sim::{atomic_install, make_spare, DataDir};
use atticdb_tape::{Error, HookIo, Io, SimDisk, StdIo};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[test]
fn filesystem_operations_through_trait_object() {
    let dir = TestDir::new();
    let io: Arc<dyn Io> = Arc::new(StdIo::new());
    let path = dir.0.join("data");
    assert!(!io.exists(&path).unwrap());
    let file = io.create(&path).unwrap();
    assert!(io.available_bytes(&dir.0).unwrap() <= io.total_bytes(&dir.0).unwrap());
    io.allocate(file, 32).unwrap();
    io.write_at(file, 4, b"hello").unwrap();
    io.sync_data(file).unwrap();
    io.sync_dir(&dir.0).unwrap();
    assert_eq!(io.len(file).unwrap(), 32);
    let reopened = io.open(&path).unwrap();
    let mut bytes = [0; 8];
    assert_eq!(io.read_at(reopened, 4, &mut bytes).unwrap(), 8);
    assert_eq!(&bytes, b"hello\0\0\0");
    assert_eq!(io.read_at(file, 32, &mut bytes).unwrap(), 0);
    let renamed = dir.0.join("renamed");
    io.rename(&path, &renamed).unwrap();
    assert_eq!(io.list(&dir.0).unwrap(), vec![renamed.clone()]);
    io.set_len(file, 5).unwrap();
    assert_eq!(io.len(reopened).unwrap(), 5);
    io.remove(&renamed).unwrap();
    assert!(!io.exists(&renamed).unwrap());
    assert!(matches!(io.open(&renamed), Err(Error::Io(_, _))));

    let path = dir.0.join("LOCK");
    let first = StdIo::new();
    let file = first.create(&path).unwrap();
    first.write_at(file, 0, b"PID 123 server local").unwrap();
    let guard = first.try_lock_exclusive(&path).unwrap();
    let second = StdIo::new();
    match second.try_lock_exclusive(&path) {
        Err(Error::DataDirLocked { holder }) => assert_eq!(holder, "PID 123 server local"),
        result => panic!("expected lock contention, got {result:?}"),
    }
    drop(guard);
    assert!(second.try_lock_exclusive(&path).is_ok());
}

#[cfg(target_os = "linux")]
fn preallocation_supported(dir: &Path) -> bool {
    use rustix::io::Errno;
    let path = dir.join("preallocation-probe");
    let file =
        std::fs::OpenOptions::new().create_new(true).read(true).write(true).open(&path).unwrap();
    let allocation =
        rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, 1024 * 1024);
    drop(file);
    std::fs::remove_file(path).unwrap();
    match allocation {
        Ok(()) => true,
        Err(error) if [Errno::OPNOTSUPP, Errno::NOTSUP, Errno::NOSYS].contains(&error) => {
            eprintln!("skipping allocation block check: preallocation unsupported: {error}");
            false
        }
        Err(error) => panic!("preallocation probe failed: {error}"),
    }
}

/// The real backend's guard names the locked file by the device and inode of its handle.
/// `SimDisk` has no such identity.
#[cfg(unix)]
#[test]
fn lock_guard_identity_is_the_locked_file() {
    use std::os::unix::fs::MetadataExt;
    let dir = TestDir::new();
    let path = dir.0.join("LOCK");
    let guard = StdIo::new().try_lock_exclusive(&path).unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(guard.identity(), Some((meta.dev(), meta.ino())));
    // A file put at the path later is another file.
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "").unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert_ne!(guard.identity(), Some((meta.dev(), meta.ino())));
    let sim = SimDisk::new(1);
    assert_eq!(sim.try_lock_exclusive(Path::new("LOCK")).unwrap().identity(), None);
}

#[test]
fn allocation_sets_length_for_growth_repeats_and_shrink() {
    let dir = TestDir::new();
    #[cfg(target_os = "linux")]
    let preallocation_supported = preallocation_supported(&dir.0);
    let io = StdIo::new();
    let path = dir.0.join("resized");
    let file = io.create(&path).unwrap();
    let metadata_file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
    for (case, len, expect_reserved) in [
        ("empty file", 0, false),
        ("initial reservation", 1024 * 1024, true),
        ("repeated reservation", 1024 * 1024, false),
        ("shrink", 512 * 1024, false),
        ("growth", 2 * 1024 * 1024, false),
        ("repeated growth", 2 * 1024 * 1024, false),
        ("second growth", 3 * 1024 * 1024, false),
        ("truncate", 0, false),
    ] {
        #[cfg(target_os = "macos")]
        let before = {
            metadata_file.sync_all().unwrap();
            metadata_file.metadata().unwrap()
        };
        io.allocate(file, len).unwrap();
        assert_eq!(io.len(file).unwrap(), len, "{case}: length={len}");
        if expect_reserved {
            io.sync_data(file).unwrap();
        }
        metadata_file.sync_all().unwrap();
        let metadata = metadata_file.metadata().unwrap();
        assert_eq!(metadata.len(), len, "{case}: length={len}");
        // APFS reported 704 to 1696 of 2048 blocks for a 1 MiB F_PREALLOCATE when other tests
        // allocated in parallel, and all 2048 in isolation. Only Linux checks the lower bound.
        #[cfg(target_os = "linux")]
        if expect_reserved && preallocation_supported {
            use std::os::unix::fs::MetadataExt;
            assert!(metadata.blocks() * 512 >= len, "{case}: length={len}");
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt;
            let used = metadata.blocks() * 512;
            let extra = len != 0 && len <= before.len() && used >= before.len() + len / 2;
            assert!(!extra, "{case}: length={len} must not reserve a whole extra length");
            // Growth must not reserve the target length again past the physical end.
            let limit = len.max(before.blocks() * 512) + len / 8;
            assert!(used <= limit, "{case}: length={len} used={used} over-reserves");
        }
    }
    io.close(file).unwrap();
}

#[test]
fn backends_agree_on_closed_handles_listing_and_existence() {
    let dir = TestDir::new();
    let (branch, direct) = (dir.0.join("branch"), dir.0.join("direct"));
    let deeper = branch.join("deeper");
    let leaf = deeper.join("leaf");
    std::fs::create_dir_all(&deeper).unwrap();
    let backends: [(&str, Box<dyn Io>); 2] =
        [("filesystem", Box::new(StdIo::new())), ("simulated", Box::new(SimDisk::new(0)))];
    for (case, io) in backends {
        let path = dir.0.join("closed");
        let file = io.create(&path).unwrap();
        io.write_at(file, 0, b"data").unwrap();
        let other = io.open(&path).unwrap();
        assert_ne!(file, other, "{case}");
        io.close(file).unwrap();
        assert!(io.read_at(file, 0, &mut [0; 4]).is_err(), "{case}");
        assert!(io.write_at(file, 0, b"bad").is_err(), "{case}");
        assert!(io.len(file).is_err(), "{case}");
        assert!(io.set_len(file, 0).is_err(), "{case}");
        assert!(io.sync_data(file).is_err(), "{case}");
        assert!(io.close(file).is_err(), "{case}");
        assert_eq!(io.len(other).unwrap(), 4, "{case}");
        io.remove(&path).unwrap();
        assert_eq!(io.len(other).unwrap(), 4, "{case}: unlinked file stays open");
        io.close(other).unwrap();
        for path in [&direct, &leaf] {
            io.close(io.create(path).unwrap()).unwrap();
            assert!(io.create(path).is_err(), "{case}: create never replaces {path:?}");
        }
        for path in [&dir.0, &branch, &deeper, &leaf] {
            assert!(io.exists(path).unwrap(), "{case}: {path:?}");
        }
        assert!(!io.exists(&branch.join("missing")).unwrap(), "{case}");
        assert_eq!(io.list(&dir.0).unwrap(), vec![branch.clone(), direct.clone()], "{case}");
        assert_eq!(io.list(&branch).unwrap(), vec![deeper.clone()], "{case}");
        assert_eq!(io.list(&deeper).unwrap(), vec![leaf.clone()], "{case}");
        assert!(io.list(&leaf).is_err() && io.list(&branch.join("missing")).is_err(), "{case}");
        let moved = branch.join("moved");
        io.rename(&direct, &moved).unwrap();
        io.sync_dir(&branch).unwrap();
        assert_eq!(io.list(&dir.0).unwrap(), vec![branch.clone()], "{case}: renamed away");
        assert_eq!(io.list(&branch).unwrap(), vec![deeper.clone(), moved.clone()], "{case}");
        io.remove(&moved).unwrap();
        io.remove(&leaf).unwrap();
    }
}

#[test]
fn manifest_round_trips_and_damage_is_corruption() {
    let io = Arc::new(SimDisk::new(1));
    let mut dir = DataDir::open(io.clone(), "db", Some("localhost:77"), 1024).unwrap();
    dir.prepare_next_segment(1024).unwrap();
    dir.install_manifest(&[1, 2]).unwrap();
    dir.install_superblock(99).unwrap();
    drop(dir);
    let dir = DataDir::open(io.clone(), "db", None, 1024).unwrap();
    assert_eq!((dir.segments(), dir.superblock(), dir.segment_size()), (&[1, 2][..], 99, 1024));
    drop(dir);
    let manifest = read(&*io, "db/MANIFEST");
    assert_eq!(manifest[8..12], 2u32.to_le_bytes());
    assert_eq!(manifest[12..20], 1024u64.to_le_bytes());
    for case in ["flipped size", "missing manifest"] {
        let image = image(&io);
        if case == "missing manifest" {
            // Existing segments block a fresh manifest.
            image.remove(Path::new("db/MANIFEST")).unwrap();
        } else {
            let file = image.open(Path::new("db/MANIFEST")).unwrap();
            image.flip_bit(file, 12).unwrap();
            image.close(file).unwrap();
        }
        let reopened = DataDir::open(image, "db", None, 1024);
        assert!(matches!(reopened, Err(Error::CorruptionDetected { .. })), "{case}");
    }

    // Version 3 has version 2's layout. Raising is atomic and one-way, and keeps the segments.
    let mut dir = DataDir::open(io.clone(), "db", None, 1024).unwrap();
    assert_eq!(dir.manifest_version(), 2, "opening never raises the version");
    dir.raise_manifest_version(3).unwrap();
    dir.raise_manifest_version(2).unwrap();
    drop(dir);
    let manifest = read(&*io, "db/MANIFEST");
    assert_eq!(manifest[8..12], 3u32.to_le_bytes(), "a version 2 reader refuses this store");
    let dir = DataDir::open(io.clone(), "db", None, 1024).unwrap();
    assert_eq!((dir.manifest_version(), dir.segments()), (3, &[1, 2][..]));
    drop(dir);
    let fresh = DataDir::open_versioned(io.clone(), "new", None, 1024, 3).unwrap();
    assert_eq!(fresh.manifest_version(), 3);
    drop(fresh);
    assert_eq!(read(&*io, "new/MANIFEST")[8..12], 3u32.to_le_bytes());
    let unknown = DataDir::open_versioned(io.clone(), "other", None, 1024, 4);
    assert!(matches!(unknown, Err(Error::Configuration(_))), "a new store never starts at 4");
    // Version 4 marks a purged store (0011). Only a raise writes it, and this build reads it.
    let mut dir = DataDir::open(io.clone(), "db", None, 1024).unwrap();
    dir.raise_manifest_version(atticdb_tape::MANIFEST_PURGED).unwrap();
    drop(dir);
    let manifest = read(&*io, "db/MANIFEST");
    assert_eq!(manifest[8..12], 4u32.to_le_bytes(), "a version 3 reader refuses this store");
    let dir = DataDir::open(io.clone(), "db", None, 1024).unwrap();
    assert_eq!((dir.manifest_version(), dir.segments()), (4, &[1, 2][..]));
    drop(dir);
    // A version this build doesn't know is refused, even with a valid CRC.
    let mut future = manifest.clone();
    future[8..12].copy_from_slice(&5u32.to_le_bytes());
    let end = future.len() - 4;
    let crc = atticdb_tape::crc32c(&future[..end]).to_le_bytes();
    future[end..].copy_from_slice(&crc);
    let image = image(&io);
    let file = image.open(Path::new("db/MANIFEST")).unwrap();
    image.write_at(file, 0, &future).unwrap();
    image.close(file).unwrap();
    let reopened = DataDir::open(image, "db", None, 1024);
    let Err(Error::CorruptionDetected { reason, .. }) = reopened else { panic!("{reopened:?}") };
    assert_eq!(reason, "MANIFEST version 5 is newer than this build reads", "version 5");
}

#[test]
fn atomic_install_is_old_or_new_at_every_crash_point() {
    for seed in 0..100 {
        let io = Arc::new(HookIo::sim(seed));
        let dir = DataDir::open(io.clone(), "db", None, 1024).unwrap();
        atomic_install(io.clone(), Path::new("db"), "TEST", b"old").unwrap();
        let images = io.capture();
        atomic_install(io.clone(), Path::new("db"), "TEST", b"new-content").unwrap();
        assert_eq!(io.open_files(), 1, "seed={seed}: only the LOCK handle remains");
        for (event, crash) in images.lock().unwrap().iter() {
            let bytes = read(crash, "db/TEST");
            assert!(bytes == b"old" || bytes == b"new-content", "seed={seed}, crash after {event}");
        }
        drop(dir);
        assert_eq!(io.open_files(), 0, "seed={seed}: dropping the guard closes LOCK");
    }
}

#[test]
fn lock_is_first_and_reports_the_holder() {
    let dir = TestDir::new();
    let io = Arc::new(StdIo::new());
    let held = DataDir::open(io.clone(), &dir.0, Some("localhost:77"), 1024).unwrap();
    std::fs::write(dir.0.join("MANIFEST"), b"invalid").unwrap();
    match DataDir::open(io, &dir.0, None, 1024) {
        Err(Error::DataDirLocked { holder }) => {
            assert!(holder.contains(&std::process::id().to_string()), "{holder}");
            assert!(holder.contains("localhost:77"), "{holder}");
        }
        other => panic!("{other:?}"),
    }
    drop(held);
}

#[test]
fn lock_holder_written_to_held_handle_when_lock_file_swapped() {
    use atticdb_tape::Op;
    use std::sync::atomic::{AtomicBool, Ordering};

    let io = Arc::new(HookIo::sim(1));
    let db = Path::new("db");
    let swapped_io = io.clone();
    let swapped = Arc::new(AtomicBool::new(false));
    let swapped_flag = swapped.clone();
    let original = Arc::new(Mutex::new(None));
    let original_handle = original.clone();
    let holder_write_seen = Arc::new(AtomicBool::new(false));
    let holder_write_flag = holder_write_seen.clone();
    io.add(move |op, next| {
        let result = next();
        if matches!(op, Op::Lock(p) if p == db.join("LOCK")) && result.is_ok() {
            *original_handle.lock().unwrap() = Some(swapped_io.open(&db.join("LOCK")).unwrap());
            swapped_io.remove(&db.join("LOCK")).unwrap();
            let new_file = swapped_io.create(&db.join("LOCK")).unwrap();
            swapped_io.write_at(new_file, 0, b"swapped holder\n").unwrap();
            swapped_io.close(new_file).unwrap();
            swapped_flag.store(true, Ordering::SeqCst);
        }
        if matches!(op, Op::Write(p, _, 0, bytes) if p == db.join("LOCK") && bytes.starts_with(b"pid="))
            && result.is_ok()
        {
            holder_write_flag.store(true, Ordering::SeqCst);
        }
        result
    });

    let dir = DataDir::open(io.clone(), db, Some("my-address"), 1024).unwrap();
    assert!(swapped.load(Ordering::SeqCst));
    assert!(holder_write_seen.load(Ordering::SeqCst), "HookIo sees the holder write on LOCK");

    let held_file = original.lock().unwrap().take().unwrap();
    let mut held_buf = vec![0u8; 64];
    let held_n = io.read_at(held_file, 0, &mut held_buf).unwrap();
    assert_eq!(&held_buf[..held_n], format!("pid={} my-address\n", std::process::id()).as_bytes());
    io.close(held_file).unwrap();

    let path_file = io.open(&db.join("LOCK")).unwrap();
    let mut buf = vec![0u8; 64];
    let n = io.read_at(path_file, 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"swapped holder\n");
    io.close(path_file).unwrap();

    drop(dir);
}

#[test]
fn closing_lock_handle_does_not_release_guard_lock() {
    let dir = TestDir::new();
    let path = dir.0.join("LOCK");
    let io = StdIo::new();
    let guard = io.try_lock_exclusive(&path).unwrap();
    io.close(guard.file().unwrap()).unwrap();

    let other = StdIo::new();
    assert!(matches!(other.try_lock_exclusive(&path), Err(Error::DataDirLocked { .. })));
    drop(guard);
    assert!(other.try_lock_exclusive(&path).is_ok());
}

#[test]
fn retry_persists_orphan_removal_after_directory_sync_failure() {
    let db = Path::new("db");
    for (case, renamed_spare) in [("allocated orphan", false), ("renamed spare orphan", true)] {
        for seed in 0..32 {
            let io = Arc::new(SimDisk::new(seed));
            let spare = || make_spare(io.clone(), db, 1024, 0, &Mutex::new(())).unwrap();
            let mut dir = DataDir::open(io.clone(), db, None, 1024).unwrap();
            dir.prepare_next_segment(1024).unwrap();
            if renamed_spare {
                spare();
            }
            let id = dir.prepare_next_segment(1024).unwrap();
            assert!(!io.exists(&db.join("spare.zdb")).unwrap(), "{case}: roll took the spare");
            dir.install_manifest(&[1]).unwrap();
            // A crash can also leave a ready spare and a partial fill.
            spare();
            io.close(io.create(&db.join("spare.tmp")).unwrap()).unwrap();
            let leftovers = [dir.segment_path(id), db.join("spare.zdb"), db.join("spare.tmp")];
            drop(dir);
            io.fail_next_sync().unwrap();
            let failed = DataDir::open(io.clone(), db, None, 1024);
            assert!(matches!(failed, Err(Error::SyncFailed(_))), "{case}");
            assert!(leftovers.iter().all(|path| !io.exists(path).unwrap()), "{case}");
            let _retry = DataDir::open(io.clone(), db, None, 1024).unwrap();
            let crash = io.crash().unwrap();
            let gone = leftovers.iter().all(|path| !crash.exists(path).unwrap());
            assert!(gone, "{case}, seed={seed}");
        }
    }
}

/// A lock over the whole file, as `File::try_lock` takes, also blocks reading the holder.
/// The directory still counts as locked, with an empty holder.
#[cfg(windows)]
#[test]
fn a_whole_file_lock_reports_locked_with_no_holder() {
    let dir = TestDir::new();
    let path = dir.0.join("LOCK");
    std::fs::write(&path, "pid=1 x\n").unwrap();
    let whole = std::fs::File::open(&path).unwrap();
    whole.try_lock().unwrap();
    match StdIo::new().try_lock_exclusive(&path) {
        Err(Error::DataDirLocked { holder }) => assert_eq!(holder, ""),
        other => panic!("expected DataDirLocked, got {:?}", other.map(drop)),
    }
    whole.unlock().unwrap();
    assert!(StdIo::new().try_lock_exclusive(&path).is_ok());
}
