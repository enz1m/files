use super::super::{copy_stage::CopyStage, stage::destination_exists};
use super::*;

pub(super) const SMALL_FILE: u64 = 256 * 1024;
pub(super) const BATCH_SIZE: usize = 500;
const NETWORK_WRITES: usize = 6;
const NETWORK_READS: usize = 4;

pub(super) fn smb_share(path: &Path) -> bool {
    rustix::fs::statfs(path).is_ok_and(|fs| matches!(fs.f_type as u32, 0xff534d42 | 0xfe534d42))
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
            network: NetworkWrites::new(dst),
            copies: Vec::new(),
            removals: Vec::new(),
            failures: Vec::new(),
            index: 0,
        })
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
        if self.network.jobs.is_empty() {
            let metadata = src.symlink_metadata().ok()?;
            if !metadata.is_file()
                || metadata.len() > SMALL_FILE
                || (self.network.smb && metadata.nlink() != 1)
            {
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
            self.network.download = (metadata.nlink() == 1
                && metadata.dev() != original.dev()
                && !following.is_empty()
                && !self.network.smb
                && !enzui_core::background_io::is_network_filesystem(parent)
                && smb_share(src))
            .then_some(metadata.dev());
        }
        if self.stage.is_none() {
            let path = marker_sibling(dst, "files-app-stage").ok()?;
            self.stage = Some(CopyStage::create(path).ok()?);
        }
        let stage = self.stage.as_ref()?;
        let entry = stage.with_file_name(self.count.to_string());
        self.count += 1;
        let result = (|| {
            progress.check()?;
            let read = if self.network.download.is_some() || self.network.smb && !self.moving {
                let mut sources = std::iter::once((src, dst))
                    .chain(following.iter().map(|(a, b)| (a.as_path(), b.as_path())))
                    .skip(self.network.jobs.len());
                while self.network.jobs.len() < self.network.limit() {
                    let Some((path, target)) = sources.next() else {
                        break;
                    };
                    let pos = self.count - 1 + self.network.jobs.len();
                    if !self.network.jobs.is_empty()
                        && (pos.is_multiple_of(BATCH_SIZE)
                            || target.parent() != dst.parent()
                            || !path.symlink_metadata().is_ok_and(|m| {
                                m.is_file()
                                    && m.len() <= SMALL_FILE
                                    && m.nlink() == 1
                                    && self.network.accepts(&m)
                            }))
                    {
                        break;
                    }
                    let name = stage.with_file_name(pos.to_string());
                    if let Err(error) = self.network.start(path, &name, true, None) {
                        if self.network.jobs.is_empty() {
                            return Err(error);
                        }
                        break;
                    }
                }
                let (path, metadata) = self.network.next().map_err(io::Error::other)?;
                if path != src {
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
            progress.check()?;
            stage.verify_destination_parent(dst)?;
            rename_paths_no_replace(&entry, dst)?;
            if let Some(removal) = removal {
                self.removals.push(removal);
            } else {
                self.copies.push(index);
            }
            Ok::<_, io::Error>(())
        })();
        if self.count.is_multiple_of(BATCH_SIZE) {
            self.network.jobs.drain(..).for_each(Writer::stop);
            self.stage = None;
            self.finish_moves();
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
        self.network.jobs.drain(..).for_each(Writer::stop);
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
    jobs: std::collections::VecDeque<Writer>,
    idle: Vec<Writer>,
}

type Work = (PathBuf, PathBuf, Option<std::fs::File>, bool);

struct Writer {
    send: std::sync::mpsc::Sender<Work>,
    result: std::sync::mpsc::Receiver<Result<(PathBuf, std::fs::Metadata), String>>,
    thread: std::thread::JoinHandle<()>,
}

impl Writer {
    fn stop(self) {
        drop(self.send);
        let _ = self.thread.join();
    }

    fn start(download: bool) -> io::Result<Self> {
        let (send, work) = std::sync::mpsc::channel::<Work>();
        let (done, result) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new().spawn(move || {
            while let Ok((src, dst, output, batch)) = work.recv() {
                let read = output
                    .map_or_else(|| new_copy_file(&dst), Ok)
                    .and_then(|output| {
                        copy_file_with_links(
                            &src,
                            &dst,
                            &CopyProgress::new(None, &mut || {}),
                            None,
                            batch,
                            Some(output),
                        )
                    })
                    .and_then(|metadata| {
                        if download && dst.symlink_metadata()?.len() != metadata.len() {
                            return Err(io::ErrorKind::UnexpectedEof.into());
                        }
                        Ok(metadata)
                    })
                    .map_err(|error| nested_transfer_error(&src, error));
                if done.send(read.map(|metadata| (src, metadata))).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            send,
            result,
            thread,
        })
    }
}

impl Drop for NetworkWrites {
    fn drop(&mut self) {
        for worker in self.jobs.drain(..).chain(self.idle.drain(..)) {
            worker.stop();
        }
    }
}

impl NetworkWrites {
    pub(super) fn new(dst: &Path) -> Self {
        Self {
            smb: smb_share(dst),
            download: None,
            jobs: Default::default(),
            idle: Vec::new(),
        }
    }

    pub(super) fn limit(&self) -> usize {
        if self.smb {
            NETWORK_WRITES
        } else {
            NETWORK_READS
        }
    }

    pub(super) fn accepts(&self, metadata: &std::fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        self.smb || self.download == Some(metadata.dev())
    }

    fn next(&mut self) -> Result<(PathBuf, std::fs::Metadata), String> {
        let worker = self.jobs.pop_front().expect("pending write");
        let result = worker.result.recv();
        self.idle.push(worker);
        result.map_err(|error| transfer_error(io::Error::other(error)))?
    }

    pub(super) fn start(
        &mut self,
        src: &Path,
        dst: &Path,
        batch: bool,
        output: Option<std::fs::File>,
    ) -> io::Result<()> {
        let worker = match self.idle.pop() {
            Some(worker) => worker,
            None => Writer::start(self.download.is_some())?,
        };
        worker
            .send
            .send((src.to_owned(), dst.to_owned(), output, batch))
            .map_err(io::Error::other)?;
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
            let (src, metadata) = self.next()?;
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
            .start(path, &stage.with_file_name(slot.to_string()), true, None)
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
