use super::super::{copy_stage::CopyStage, stage::destination_exists};
use super::*;

pub(super) const SMALL_FILE: u64 = 256 * 1024;
pub(super) const BATCH_SIZE: usize = 500;
pub(super) const NETWORK_WRITES: usize = 6;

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
            let current = dst.parent()?.metadata().ok()?;
            let original = self.directory.metadata().ok()?;
            if self.moving && metadata.dev() == original.dev() {
                return None;
            }
            if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
                return None;
            }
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
            let read = if self.network.smb && !self.moving {
                let mut sources = std::iter::once((src, dst))
                    .chain(following.iter().map(|(a, b)| (a.as_path(), b.as_path())))
                    .skip(self.network.jobs.len());
                while self.network.jobs.len() < NETWORK_WRITES {
                    let Some((path, target)) = sources.next() else {
                        break;
                    };
                    let pos = self.count - 1 + self.network.jobs.len();
                    if !self.network.jobs.is_empty()
                        && (pos.is_multiple_of(BATCH_SIZE)
                            || target.parent() != dst.parent()
                            || !path.symlink_metadata().is_ok_and(|m| {
                                m.is_file() && m.len() <= SMALL_FILE && m.nlink() == 1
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
                Some(Removal {
                    index,
                    src: src.to_owned(),
                    dst: dst.to_owned(),
                    source,
                    destination: EntryIdentity::of(&entry.symlink_metadata()?),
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
            } else if !item
                .dst
                .symlink_metadata()
                .is_ok_and(|metadata| EntryIdentity::of(&metadata) == item.destination)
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

    fn start() -> io::Result<Self> {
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
            jobs: Default::default(),
            idle: Vec::new(),
        }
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
            None => Writer::start()?,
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
