use super::super::{copy_stage::CopyStage, stage::destination_exists};
use super::*;

pub(super) const SMALL_FILE: u64 = 256 * 1024;
pub(super) const BATCH_SIZE: usize = 500;
// Photos and the like can overlap on a share too.
pub(super) const SHARED_FILE: u64 = 64 * 1024 * 1024;
const BYTES_AT_ONCE: u64 = 64 * 1024 * 1024;
const CANCEL_CHECK: std::time::Duration = std::time::Duration::from_millis(100);
// A small file that takes longer than this waits for its server.
const SILENCE: std::time::Duration = std::time::Duration::from_secs(3);
const NETWORK_WRITES: usize = 6;
const NETWORK_READS: usize = 6;
const LARGE_READS: usize = 4;
// A share takes a while to describe a file, so several are asked about at once.
const DESCRIBED_AHEAD: usize = 6;

pub(super) fn is_smb(fs: &rustix::fs::StatFs) -> bool {
    matches!(fs.f_type as u32, 0xff534d42 | 0xfe534d42)
}

pub(super) fn smb_share(path: &Path) -> bool {
    rustix::fs::statfs(path).is_ok_and(|fs| is_smb(&fs))
}

// Anything but an error that concerns this one file or the local drive.
fn connection_lost(error: &io::Error) -> bool {
    use io::ErrorKind::{
        AlreadyExists, InvalidData, InvalidInput, NotFound, PermissionDenied, StorageFull,
        UnexpectedEof,
    };
    !matches!(
        error.kind(),
        AlreadyExists
            | InvalidData
            | InvalidInput
            | NotFound
            | PermissionDenied
            | StorageFull
            | UnexpectedEof
    )
}

fn on_usb(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.metadata().is_ok_and(|metadata| {
        let (major, minor) = (libc::major(metadata.dev()), libc::minor(metadata.dev()));
        std::fs::canonicalize(format!("/sys/dev/block/{major}:{minor}"))
            .is_ok_and(|device| device.to_string_lossy().contains("/usb"))
    })
}

// The kernel's SMB client keeps a closed file open for a second in case it is
// used again. The rename that follows would first have to wait for that close,
// and renames run one at a time. A file that was locked is closed right away.
fn close_at_once(file: std::fs::File) {
    let _ = rustix::fs::fcntl_lock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive);
}

// Each group shares one locked recovery receipt. Publication stays in queue
// order. Only free names are eligible. Cross-drive moves retain their sources
// until a flush covers the published batch and we have rechecked both names.
pub(crate) struct SmallCopies {
    directory: std::fs::File,
    network: NetworkWrites,
    stage: Option<CopyStage>,
    count: usize,
    moving: bool,
    move_source: Option<u64>,
    // The share is full. Failing takes it longer when photos overlap.
    full: bool,
    copies: Vec<usize>,
    removals: Vec<Removal>,
    failures: Vec<(usize, String)>,
    index: usize,
}

struct Removal {
    index: usize,
    src: PathBuf,
    dst: PathBuf,
    source: CopiedSources,
    destination: EntryIdentity,
}

fn move_destination(path: &Path, smb: bool) -> io::Result<EntryIdentity> {
    use rustix::fs::{AtFlags, CWD, StatxFlags, makedev, statx};

    if !smb {
        return Ok(EntryIdentity::of(&path.symlink_metadata()?));
    }
    // CIFS can cache the last write time after we restore the source date.
    // Ask the server for the identity both before publication and after the flush.
    let fields = StatxFlags::TYPE | StatxFlags::INO | StatxFlags::SIZE | StatxFlags::MTIME;
    let stat = statx(
        CWD,
        path,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::STATX_FORCE_SYNC,
        fields,
    )?;
    let kind = u32::from(stat.stx_mode) & libc::S_IFMT;
    if !StatxFlags::from_bits_retain(stat.stx_mask).contains(fields) || kind != libc::S_IFREG {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(EntryIdentity {
        dev: makedev(stat.stx_dev_major, stat.stx_dev_minor),
        ino: stat.stx_ino,
        kind,
        size: stat.stx_size,
        modified: (stat.stx_mtime.tv_sec, i64::from(stat.stx_mtime.tv_nsec)),
    })
}

impl SmallCopies {
    pub(crate) fn new(dst: &Path, mode: crate::conflict::ClipMode) -> io::Result<Self> {
        Ok(Self {
            directory: std::fs::File::open(dst)?,
            stage: None,
            count: 0,
            moving: mode == crate::conflict::ClipMode::Cut,
            move_source: None,
            network: NetworkWrites::new(dst),
            full: false,
            copies: Vec::new(),
            removals: Vec::new(),
            failures: Vec::new(),
            index: 0,
        })
    }

    pub(crate) fn set_share(&mut self, share: std::sync::Arc<crate::activity::ShareWait>) {
        self.network.share = share;
    }

    pub(crate) fn place(
        &mut self,
        src: &Path,
        dst: &Path,
        following: &[(PathBuf, PathBuf)],
        progress: &CopyProgress<'_>,
    ) -> Option<crate::conflict::ItemOutcome> {
        use crate::conflict::ItemOutcome;
        use std::os::unix::fs::MetadataExt;
        let index = self.index;
        self.index += 1;
        let uploading = self.network.smb && !self.moving;
        if self.network.jobs.is_empty() {
            let metadata = src.symlink_metadata().ok()?;
            if !metadata.is_file() || (self.network.smb && metadata.nlink() != 1) {
                return None;
            }
            let parent = dst.parent()?;
            let current = parent.metadata().ok()?;
            let original = self.directory.metadata().ok()?;
            if self.moving && metadata.dev() == original.dev() {
                return None;
            }
            if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
                return None;
            }
            // A move within one device belongs to rename. Only stage ahead
            // while every source stays on the same other share.
            self.move_source = (self.moving
                && self.network.smb
                && !self.full
                && !following.is_empty()
                && smb_share(src))
            .then_some(metadata.dev());
            self.network.download = (metadata.nlink() == 1
                && metadata.dev() != original.dev()
                && !following.is_empty()
                && !self.network.smb
                && !enzui_core::background_io::is_network_filesystem(parent)
                && smb_share(src))
            .then_some(metadata.dev());
            if metadata.len() > self.largest() {
                return None;
            }
        }
        let largest = self.largest();
        let downloading = self.network.download.is_some() && !self.moving;
        if self.stage.is_none() {
            let path = marker_sibling(dst, "files-app-stage").ok()?;
            self.stage = Some(CopyStage::create(path).ok()?);
        }
        let stage = self.stage.as_ref()?;
        let entry = stage.with_file_name(self.count.to_string());
        self.count += 1;
        // This file's data is already saved.
        let mut confirmed = false;
        let mut received = false;
        let result = (|| {
            progress.check()?;
            let read = if self.network.download.is_some() || uploading || self.move_source.is_some()
            {
                let mut sources = std::iter::once((src, dst))
                    .chain(following.iter().map(|(a, b)| (a.as_path(), b.as_path())))
                    .skip(self.network.jobs.len());
                while self.network.jobs.len() < self.network.limit(0) {
                    let Some((path, target)) = sources.next() else {
                        break;
                    };
                    let pos = self.count - 1 + self.network.jobs.len();
                    let found = if self.network.smb {
                        path.symlink_metadata().ok()
                    } else {
                        let next = sources.clone().map(|(path, _)| path);
                        self.network.describe(path, next, progress)
                    };
                    let size = found.as_ref().map_or(0, std::fs::Metadata::len);
                    if !self.network.jobs.is_empty()
                        && (!uploading && pos.is_multiple_of(BATCH_SIZE)
                            || target.parent() != dst.parent()
                            || self.network.jobs.len() >= self.network.limit(size)
                            || !self.network.has_room(size)
                            || !found.is_some_and(|m| {
                                m.is_file()
                                    && m.len() <= largest
                                    && m.nlink() == 1
                                    && self.network.accepts(&m)
                                    && self.move_source.is_none_or(|dev| dev == m.dev())
                            }))
                    {
                        break;
                    }
                    let name = stage.with_file_name(pos.to_string());
                    // A share confirms every file, and a drive every photo,
                    // before it gets its name.
                    let batch = size <= SMALL_FILE && !self.network.smb;
                    if let Err(error) = self.network.start(path, &name, batch, None, size) {
                        if self.network.jobs.is_empty() {
                            return Err(error);
                        }
                        break;
                    }
                    self.network.described.pop_front();
                }
                confirmed = self
                    .network
                    .jobs
                    .front()
                    .is_some_and(|job| job.size > SMALL_FILE);
                let (path, metadata) = self.network.next(progress)?;
                if path != src
                    || self.move_source.is_some_and(|dev| {
                        metadata.dev() != dev
                            || metadata.nlink() != 1
                            || metadata.len() > SMALL_FILE
                    })
                {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                metadata
            } else {
                copy_file_with_links(
                    src,
                    &entry,
                    progress,
                    None,
                    !(self.moving && self.network.smb),
                    None,
                )?
            };
            let removal = if self.moving {
                let mut source = CopiedSources::default();
                source.record(src, &read);
                let destination = move_destination(&entry, self.network.smb)?;
                if destination.size != read.len() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                Some(Removal {
                    index,
                    src: src.to_owned(),
                    dst: dst.to_owned(),
                    source,
                    destination,
                })
            } else {
                None
            };
            received = true;
            progress.check()?;
            stage.verify_destination_parent(dst)?;
            rename_paths_no_replace(&entry, dst)?;
            if let Some(removal) = removal {
                self.removals.push(removal);
            } else if !uploading {
                self.copies.push(index);
            }
            Ok::<_, io::Error>(())
        })();
        // A server saves more slowly after a folder was deleted, so an upload
        // keeps its one stage, which each finished file leaves.
        if !uploading && self.count.is_multiple_of(BATCH_SIZE) {
            self.network.stop();
            self.stage = None;
            self.finish_moves();
        }
        let full = result
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::StorageFull);
        self.network.lost |= self.network.download.is_some()
            && !received
            && !progress.interrupted.get()
            && result.as_ref().is_err_and(connection_lost);
        if downloading
            && result.is_err()
            && !received
            && !progress.interrupted.get()
            && (confirmed || full && !self.full)
        {
            // The files behind it may have taken the space it needs, so give
            // that back and copy it on its own.
            self.full |= full;
            self.network.stop();
            self.stage = None;
            return None;
        }
        self.full |= full;
        if confirmed && !received && !progress.interrupted.get() && !self.full {
            // The connection may be back by now, so copy it on its own.
            return None;
        }
        Some(match result {
            Ok(()) if self.moving => ItemOutcome::Moved,
            Ok(()) => ItemOutcome::Copied,
            Err(_) if progress.interrupted.get() => ItemOutcome::Cancelled {
                published_children: false,
            },
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                ItemOutcome::Failed(destination_exists(dst))
            }
            Err(e) => ItemOutcome::Failed(transfer_error(e)),
        })
    }

    // The largest file that may be copied beside others.
    fn largest(&self) -> u64 {
        let overlap = self.network.smb || self.network.large_downloads();
        if overlap && !self.moving && !self.full {
            SHARED_FILE
        } else {
            SMALL_FILE
        }
    }

    fn finish_moves(&mut self) {
        if self.removals.is_empty() {
            return;
        }
        let flushed = rustix::fs::syncfs(&self.directory);
        for item in self.removals.drain(..) {
            if let Err(error) = flushed {
                self.failures
                    .push((item.index, transfer_error(error.into())));
            } else if !move_destination(&item.dst, self.network.smb)
                .is_ok_and(|identity| identity == item.destination)
                || item.source.remove_from(&item.src).is_err()
            {
                self.failures
                    .push((item.index, source_kept(&item.dst, &item.src)));
            }
        }
    }

    pub(crate) fn finish(self, queue: &mut crate::conflict::ConflictQueue) {
        self.finish_with(queue, |dir| rustix::fs::syncfs(dir).map_err(Into::into));
    }

    pub(super) fn finish_with(
        mut self,
        queue: &mut crate::conflict::ConflictQueue,
        flush: impl FnOnce(&std::fs::File) -> io::Result<()>,
    ) {
        self.network.stop();
        self.stage = None;
        self.finish_moves();
        // Clear items form the prefix of the queue, also after cancellation.
        if !self.copies.is_empty()
            && let Err(error) = flush(&self.directory)
        {
            let message = crate::i18n::format(
                "files-copy-not-confirmed",
                &[("error", transfer_error(error))],
            );
            self.failures.extend(
                self.copies
                    .into_iter()
                    .map(|index| (index, message.clone())),
            );
        }
        for (index, error) in self.failures {
            queue.published_failure.get_or_insert_with(|| error.clone());
            queue.resolved[index].outcome = crate::conflict::ItemOutcome::Failed(error);
            queue.resolved[index].moved_identity = None;
        }
    }
}

// Reserve tree names in source order even on case-insensitive shares.
// Numbered slots for separate selections can be created by workers. Only
// writes inside the private stage can overlap. Join before removing it.
pub(super) struct NetworkWrites {
    pub(super) smb: bool,
    // Only overlap downloads from the SMB device where this batch began.
    pub(super) download: Option<u64>,
    usb: bool,
    // The connection broke, so the rest is downloaded one by one.
    lost: bool,
    pub(super) share: std::sync::Arc<crate::activity::ShareWait>,
    jobs: std::collections::VecDeque<Writer>,
    idle: Vec<Writer>,
    described: std::collections::VecDeque<Description>,
}

struct Description {
    path: PathBuf,
    answer: std::sync::mpsc::Receiver<std::fs::Metadata>,
    found: Option<std::fs::Metadata>,
}

type Work = (PathBuf, PathBuf, Option<std::fs::File>, bool);

struct Writer {
    send: std::sync::mpsc::Sender<Work>,
    // Of the file being copied.
    size: u64,
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    waiting: std::sync::Arc<std::sync::atomic::AtomicBool>,
    result: std::sync::mpsc::Receiver<io::Result<(PathBuf, std::fs::Metadata)>>,
    thread: std::thread::JoinHandle<()>,
}

impl Writer {
    fn join(self) {
        drop(self.send);
        let _ = self.thread.join();
    }

    fn start(
        download: bool,
        smb: bool,
        share: std::sync::Arc<crate::activity::ShareWait>,
    ) -> io::Result<Self> {
        let (send, work) = std::sync::mpsc::channel::<Work>();
        let (done, result) = std::sync::mpsc::channel();
        let stopped = std::sync::Arc::<std::sync::atomic::AtomicBool>::default();
        let ended = std::sync::Arc::clone(&stopped);
        let waiting = std::sync::Arc::<std::sync::atomic::AtomicBool>::default();
        let waits = std::sync::Arc::clone(&waiting);
        let thread = std::thread::Builder::new().spawn(move || {
            let ended = || ended.load(std::sync::atomic::Ordering::Relaxed);
            let waits = |now| waits.store(now, std::sync::atomic::Ordering::Relaxed);
            while let Ok((src, dst, output, batch)) = work.recv() {
                let mut tick = || {};
                let mut progress = CopyProgress::new(Some(&ended), &mut tick);
                progress.from_share = download;
                progress.waiting = Some(&waits);
                progress.share = std::sync::Arc::clone(&share);
                let renamed_next = smb && output.is_none();
                let read = output
                    .map_or_else(|| share_wait::create(&dst, &progress), Ok)
                    .and_then(|output| {
                        let staged = renamed_next.then(|| output.try_clone()).transpose()?;
                        let read =
                            copy_file_with_links(&src, &dst, &progress, None, batch, Some(output))?;
                        if let Some(staged) = staged {
                            close_at_once(staged);
                        }
                        Ok(read)
                    })
                    .map_err(|error| {
                        io::Error::new(error.kind(), nested_transfer_error(&src, error))
                    });
                if done.send(read.map(|metadata| (src, metadata))).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            send,
            size: 0,
            stopped,
            waiting,
            result,
            thread,
        })
    }
}

impl Drop for NetworkWrites {
    fn drop(&mut self) {
        self.stop();
        self.idle.drain(..).for_each(Writer::join);
    }
}

impl NetworkWrites {
    pub(super) fn new(dst: &Path) -> Self {
        Self {
            smb: smb_share(dst),
            download: None,
            usb: on_usb(dst),
            lost: false,
            share: Default::default(),
            jobs: Default::default(),
            idle: Vec::new(),
            described: Default::default(),
        }
    }

    // Only for choosing what to copy beside others. The copy looks again.
    fn describe<'a>(
        &mut self,
        path: &'a Path,
        next: impl Iterator<Item = &'a Path>,
        progress: &CopyProgress<'_>,
    ) -> Option<std::fs::Metadata> {
        use std::sync::mpsc::RecvTimeoutError;
        while self.described.front().is_some_and(|d| d.path != path) {
            self.described.pop_front();
        }
        for path in std::iter::once(path)
            .chain(next)
            .take(DESCRIBED_AHEAD)
            .skip(self.described.len())
        {
            let (done, answer) = std::sync::mpsc::channel();
            let asked = path.to_owned();
            let ask = move || {
                if let Ok(found) = asked.symlink_metadata() {
                    let _ = done.send(found);
                }
            };
            std::thread::Builder::new().spawn(ask).ok()?;
            self.described.push_back(Description {
                path: path.to_owned(),
                answer,
                found: None,
            });
        }
        let asked = std::time::Instant::now();
        let first = self.described.front_mut()?;
        while first.found.is_none() {
            match first.answer.recv_timeout(CANCEL_CHECK) {
                Ok(found) => first.found = Some(found),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    progress.check().ok()?;
                    if asked.elapsed() > SILENCE {
                        progress.wait(true);
                    }
                }
            }
        }
        first.found.clone()
    }

    // How many files are copied at once if the next one has this size.
    pub(super) fn limit(&self, size: u64) -> usize {
        if self.smb {
            NETWORK_WRITES
        } else if self.lost {
            1
        } else if size > SMALL_FILE || self.jobs.iter().any(|job| job.size > SMALL_FILE) {
            LARGE_READS
        } else {
            NETWORK_READS
        }
    }

    pub(super) fn accepts(&self, metadata: &std::fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        self.smb || self.download == Some(metadata.dev())
    }

    // USB drives get one photo at a time.
    pub(super) fn large_downloads(&self) -> bool {
        self.download.is_some() && !self.usb && !self.lost
    }

    pub(super) fn has_room(&self, size: u64) -> bool {
        self.jobs.is_empty() || self.bytes() + size <= BYTES_AT_ONCE
    }

    pub(super) fn len(&self) -> usize {
        self.jobs.len()
    }

    // The files still being copied are no longer wanted. All of them hear it
    // before the first one is waited for.
    fn stop(&mut self) {
        for job in &self.jobs {
            job.stopped
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.jobs.drain(..).for_each(Writer::join);
    }

    fn bytes(&self) -> u64 {
        self.jobs.iter().map(|job| job.size).sum()
    }

    fn next(&mut self, progress: &CopyProgress<'_>) -> io::Result<(PathBuf, std::fs::Metadata)> {
        use std::sync::mpsc::RecvTimeoutError;
        let asked = std::time::Instant::now();
        let result = loop {
            let worker = self.jobs.front().expect("pending write");
            match worker.result.recv_timeout(CANCEL_CHECK) {
                Err(RecvTimeoutError::Timeout) => {
                    progress.check()?;
                    let silent = worker.size <= SMALL_FILE && asked.elapsed() > SILENCE;
                    if silent || worker.waiting.load(std::sync::atomic::Ordering::Relaxed) {
                        progress.wait(true);
                    }
                }
                result => break result,
            }
        };
        self.idle.extend(self.jobs.pop_front());
        result.map_err(io::Error::other)?
    }

    pub(super) fn start(
        &mut self,
        src: &Path,
        dst: &Path,
        batch: bool,
        output: Option<std::fs::File>,
        size: u64,
    ) -> io::Result<()> {
        let mut worker = match self.idle.pop() {
            Some(worker) => worker,
            None => Writer::start(
                self.download.is_some(),
                self.smb,
                std::sync::Arc::clone(&self.share),
            )?,
        };
        worker
            .send
            .send((src.to_owned(), dst.to_owned(), output, batch))
            .map_err(io::Error::other)?;
        worker.size = size;
        self.jobs.push_back(worker);
        Ok(())
    }

    pub(super) fn finish(
        &mut self,
        keep: usize,
        progress: &mut CopyProgress<'_>,
        copied: &mut CopiedSources,
    ) -> Result<(), String> {
        while self.jobs.len() > keep {
            let (src, metadata) = self.next(progress).map_err(|error| error.to_string())?;
            copied.record(&src, &metadata);
            (progress.entry_copied)();
            progress.check().map_err(transfer_error)?;
        }
        Ok(())
    }
}

#[test]
fn failed_download_keeps_the_next_file_in_its_own_slot() {
    use crate::conflict::{ClipMode, ItemOutcome};
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir().unwrap();
    let dst = root.path().join("target");
    std::fs::create_dir(&dst).unwrap();
    let missing = root.path().join("vanished");
    let good = root.path().join("kept");
    std::fs::write(&good, b"complete").unwrap();
    let mut batch = SmallCopies::new(&dst, ClipMode::Copy).unwrap();
    batch.network.download = Some(good.metadata().unwrap().dev());
    let stage = CopyStage::create(dst.join(".stage")).unwrap();
    for (slot, path) in [&missing, &good].into_iter().enumerate() {
        batch
            .network
            .start(path, &stage.with_file_name(slot.to_string()), true, None, 0)
            .unwrap();
    }
    batch.stage = Some(stage);
    let mut tick = || {};
    let progress = CopyProgress::new(None, &mut tick);
    let failed = batch.place(&missing, &dst.join("a"), &[], &progress);
    assert!(matches!(failed, Some(ItemOutcome::Failed(s)) if s.contains("vanished")));
    assert!(!dst.join("a").exists());
    assert!(matches!(
        batch.place(&good, &dst.join("b"), &[], &progress),
        Some(ItemOutcome::Copied)
    ));
    assert_eq!(std::fs::read(dst.join("b")).unwrap(), b"complete");
}

#[test]
fn a_photo_that_fails_beside_others_is_left_for_a_copy_on_its_own() {
    use crate::conflict::{ClipMode, ItemOutcome};
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir().unwrap();
    let dst = root.path().join("target");
    std::fs::create_dir(&dst).unwrap();
    let photos = ["good", "vanished", "next"].map(|name| root.path().join(name));
    std::fs::write(&photos[0], vec![7; 1024 * 1024]).unwrap();
    std::fs::write(&photos[2], vec![7; 1024 * 1024]).unwrap();
    let mut batch = SmallCopies::new(&dst, ClipMode::Copy).unwrap();
    batch.network.download = Some(dst.metadata().unwrap().dev());
    let stage = CopyStage::create(dst.join(".stage")).unwrap();
    for (slot, path) in photos.iter().enumerate() {
        let name = stage.with_file_name(slot.to_string());
        let size = 1024 * 1024;
        batch.network.start(path, &name, false, None, size).unwrap();
    }
    batch.stage = Some(stage);
    let mut tick = || {};
    let progress = CopyProgress::new(None, &mut tick);
    let mut place = |index: usize| {
        let name = dst.join(photos[index].file_name().unwrap());
        batch.place(&photos[index], &name, &[], &progress)
    };
    assert!(matches!(place(0), Some(ItemOutcome::Copied)));
    assert!(place(1).is_none());
    let left = std::fs::read_dir(&dst).unwrap().map(|e| e.unwrap());
    assert_eq!(left.map(|e| e.file_name()).collect::<Vec<_>>(), ["good"]);
    assert_eq!(batch.copies, [0]);
}

#[test]
fn move_rechecks_both_names_after_publication() {
    use std::fs::{File, write};
    use std::time::{Duration, UNIX_EPOCH};

    let dir = tempfile::tempdir().unwrap();
    let mut batch = SmallCopies::new(dir.path(), crate::conflict::ClipMode::Cut).unwrap();
    batch.network.smb = true;
    for index in 0..3 {
        let src = dir.path().join(format!("src{index}"));
        let dst = dir.path().join(format!("dst{index}"));
        let stage = dir.path().join("stage");
        write(&src, b"copy").unwrap();
        write(&stage, b"copy").unwrap();
        let mut source = CopiedSources::default();
        source.record(&src, &src.symlink_metadata().unwrap());
        let destination = move_destination(&stage, true).unwrap();
        assert_eq!(
            destination,
            EntryIdentity::of(&stage.symlink_metadata().unwrap())
        );
        std::fs::rename(stage, &dst).unwrap();
        if index != 0 {
            let changed = if index == 1 { &src } else { &dst };
            write(changed, b"edit").unwrap();
            File::open(changed)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(60))
                .unwrap();
        }
        batch.removals.push(Removal {
            index,
            src,
            dst,
            source,
            destination,
        });
    }
    batch.finish_moves();
    assert!(!dir.path().join("src0").exists());
    assert_eq!(std::fs::read(dir.path().join("src1")).unwrap(), b"edit");
    assert_eq!(std::fs::read(dir.path().join("src2")).unwrap(), b"copy");
    assert_eq!(
        batch.failures.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1, 2]
    );
}

#[test]
fn only_copies_to_a_share_overlap_photos() {
    use crate::conflict::{ClipMode, ItemOutcome};
    let root = tempfile::tempdir().unwrap();
    let dst = root.path().join("target");
    std::fs::create_dir(&dst).unwrap();
    let photos = ["a", "b"].map(|name| (root.path().join(name), dst.join(name)));
    for (photo, _) in &photos {
        std::fs::write(photo, vec![7; 1024 * 1024]).unwrap();
    }
    let mut tick = || {};
    let progress = CopyProgress::new(None, &mut tick);
    for (mode, smb) in [
        (ClipMode::Copy, false),
        (ClipMode::Cut, true),
        (ClipMode::Copy, true),
    ] {
        let mut batch = SmallCopies::new(&dst, mode).unwrap();
        batch.network.smb = smb;
        for (index, (photo, name)) in photos.iter().enumerate() {
            let placed = batch.place(photo, name, &photos[index + 1..], &progress);
            let grouped = smb && mode == ClipMode::Copy;
            assert_eq!(
                matches!(placed, Some(ItemOutcome::Copied)),
                grouped,
                "{placed:?}"
            );
            assert_eq!(placed.is_some(), grouped);
            assert_eq!(
                name.metadata().map_or(0, |m| m.len()) == 1024 * 1024,
                grouped
            );
        }
    }
}

#[test]
fn staged_moves_stop_at_the_confirmation_boundary() {
    use crate::conflict::{ClipMode, ItemOutcome};
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir().unwrap();
    let dst = root.path().join("share");
    std::fs::create_dir(&dst).unwrap();
    let pairs = ["a", "b", "c"].map(|n| (root.path().join(n), dst.join(n)));
    for (src, _) in &pairs {
        std::fs::write(src, b"old").unwrap();
    }
    // Seed a worker as if the first source had passed the cross-share check.
    let mut batch = SmallCopies::new(&dst, ClipMode::Cut).unwrap();
    batch.count = BATCH_SIZE - 2;
    batch.move_source = Some(root.path().metadata().unwrap().dev());
    batch.network.smb = true;
    let stage = CopyStage::create(dst.join(".stage")).unwrap();
    batch
        .network
        .start(
            &pairs[0].0,
            &stage.with_file_name(batch.count.to_string()),
            false,
            None,
            3,
        )
        .unwrap();
    batch.stage = Some(stage);
    let mut tick = || {};
    let progress = CopyProgress::new(None, &mut tick);
    for (i, (src, name)) in pairs.iter().take(2).enumerate() {
        assert!(matches!(
            batch.place(src, name, &pairs[i + 1..], &progress),
            Some(ItemOutcome::Moved)
        ));
        if i == 0 {
            assert_eq!(batch.network.jobs.len(), 1);
            assert!(src.exists());
            std::fs::write(src, b"changed").unwrap();
        }
    }
    assert_eq!(std::fs::read(&pairs[0].0).unwrap(), b"changed");
    assert_eq!(std::fs::read(&pairs[0].1).unwrap(), b"old");
    assert!(!pairs[1].0.exists());
    assert_eq!(std::fs::read(&pairs[1].1).unwrap(), b"old");
    assert!(pairs[2].0.exists() && !pairs[2].1.exists());
}
