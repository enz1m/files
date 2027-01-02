// Publish with backup, copy, paste plans, and conflict choices.

use std::collections::HashMap;

use super::stage::{
    MoveSeams, PublishOutcome, STAGE_RESERVE_RETRIES, describe_special_type,
    move_replacing_with_progress, stage_source_and_flush_with_progress,
};
use super::*;

pub(super) fn transfer_error(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::FileTooLarge {
        crate::i18n::tr(
            "The file is too large for this destination. FAT32 requires files smaller than 4 GiB.",
        )
        .into()
    } else if error.kind() == io::ErrorKind::ReadOnlyFilesystem {
        crate::i18n::tr("The drive is read-only. Choose another destination.").into()
    } else if matches!(
        error.raw_os_error(),
        Some(libc::ENODEV | libc::ENXIO | libc::EIO)
    ) {
        crate::i18n::tr("The transfer stopped. Check that the drive is connected and working.")
            .into()
    } else if error.kind() == io::ErrorKind::StorageFull {
        crate::i18n::format("files-not-enough-space", &[])
    } else if error.raw_os_error().is_some() {
        first_line(&error)
    } else {
        error.to_string()
    }
}

// Publication never overwrites racing siblings; uncertain durability preserves source and recovery custody.
pub(crate) fn publish_with_backup(staged: &Path, dst: &Path, seams: &MoveSeams) -> PublishOutcome {
    let dst_present = dst.symlink_metadata().is_ok();
    let dst_parent = dst.parent();
    if dst_present && !seams.replace {
        return PublishOutcome::NotPublished {
            publish_error: super::stage::destination_exists(dst),
        };
    }

    if !dst_present {
        if let Err(e) = (seams.publish_rename)(staged, dst) {
            return PublishOutcome::NotPublished {
                publish_error: transfer_error(e),
            };
        }
        if let Some(parent) = dst_parent
            && let Err(e) = (seams.post_publish_fsync)(parent)
        {
            return PublishOutcome::PublishedUncertain {
                backup: None,
                fsync_error: transfer_error(e),
            };
        }
        return PublishOutcome::Published { displaced: None };
    }

    let backup = match swap_dst_to_backup(dst, seams) {
        Ok(b) => b,
        Err(e) => return PublishOutcome::NotPublished { publish_error: e },
    };
    // No-replace: dst is now missing.
    if let Err(publish_err) = (seams.publish_rename)(staged, dst) {
        return match (seams.publish_rename)(&backup, dst) {
            Ok(()) => PublishOutcome::NotPublished {
                publish_error: crate::i18n::format(
                    "files-publish-of-failed-rolled-the-old-3c400133",
                    &[
                        ("arg0", (dst.display()).to_string()),
                        ("arg1", (publish_err).to_string()),
                        ("arg2", (backup.display()).to_string()),
                    ],
                ),
            },
            Err(rollback_err) => PublishOutcome::Catastrophic {
                publish_error: transfer_error(publish_err),
                rollback_error: transfer_error(rollback_err),
                backup,
            },
        };
    }
    // Fsync the parent before displacing the backup so a fsync failure keeps
    // rollback authority.
    if let Some(parent) = dst_parent
        && let Err(e) = (seams.post_publish_fsync)(parent)
    {
        return PublishOutcome::PublishedUncertain {
            backup: Some(backup),
            fsync_error: transfer_error(e),
        };
    }
    // dst holds the new bytes and the backup holds the old, which stay
    // recoverable: in the Trash, or kept where they are.
    match (seams.displace)(&backup, dst) {
        Ok(displaced) => PublishOutcome::Published { displaced },
        Err(cleanup_error) => PublishOutcome::PublishedBackupRetained {
            backup,
            cleanup_error,
        },
    }
}

// Moves a replaced entry, already renamed aside to `backup`, to the Trash
// under its original name `dst`. Where that filesystem offers no Trash, the
// entry stays at `backup`. A Trash move that may have left bytes on both
// sides is an error: neither location can be recorded.
pub(crate) fn displace_replaced(
    backup: &Path,
    dst: &Path,
) -> Result<Option<crate::journal::Displaced>, String> {
    use crate::journal::{Displaced, InodeIdent};
    use crate::trash::{PublishCustody, TrashError};
    let kept = |backup: &Path| {
        InodeIdent::of(backup)
            .map(|inode| {
                Some(Displaced::Kept {
                    at: backup.to_path_buf(),
                    inode,
                })
            })
            .map_err(transfer_error)
    };
    let Some(home) = crate::trash::replacement_home() else {
        return kept(backup);
    };
    match crate::trash::move_to_trash_as(backup, dst, &home) {
        Ok(trashed_path) => {
            let info_path = crate::trashinfo_path_of(&trashed_path);
            let captured = InodeIdent::of(&trashed_path).and_then(|trashed_inode| {
                crate::trash::capture_admitted_metadata_twin(&info_path)
                    .map(|(_, info_bytes)| (trashed_inode, info_bytes))
            });
            // The entry is in the Trash either way; without its identity it
            // cannot be restored by Undo.
            Ok(captured
                .ok()
                .map(|(trashed_inode, info_bytes)| Displaced::Trashed {
                    trashed_path,
                    info_path,
                    trashed_inode,
                    info_bytes,
                }))
        }
        Err(
            err @ TrashError::Pending {
                custody:
                    PublishCustody::Destination | PublishCustody::Both | PublishCustody::Uncertain,
                ..
            },
        ) => Err(err.status_line(dst)),
        Err(_) if backup.symlink_metadata().is_ok() => kept(backup),
        Err(err) => Err(err.status_line(dst)),
    }
}

// Renames `dst` to a fresh backup sibling without replacing, reserving and
// renaming in one loop so a sibling that appears in between triggers a retry.
fn swap_dst_to_backup(dst: &Path, seams: &MoveSeams) -> Result<PathBuf, String> {
    for _ in 0..STAGE_RESERVE_RETRIES {
        let candidate = marker_sibling(dst, "files-app-backup").map_err(transfer_error)?;
        match (seams.publish_rename)(dst, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => continue,
            Err(e) => return Err(transfer_error(e)),
        }
    }
    Err(crate::i18n::format(
        "files-could-not-swap-to-a-fresh-21a0bba3",
        &[
            ("arg0", (dst.display()).to_string()),
            ("arg1", (STAGE_RESERVE_RETRIES).to_string()),
        ],
    ))
}

// The copy itself flushes the file or tree. A link only needs its parent.
pub(crate) fn fsync_staged(staged: &Path, progress: &CopyProgress<'_>) -> Result<(), String> {
    progress.check().map_err(transfer_error)?;
    if let Some(parent) = staged.parent() {
        fsync_dir(parent).map_err(transfer_error)?;
    }
    Ok(())
}

// Fsyncs a directory, persisting its dirent list so a renamed name survives power
// loss.
pub(crate) fn fsync_dir(path: &Path) -> io::Result<()> {
    std::fs::File::open(path)?.sync_all()
}

// Source entries a copy read, each with the identity it had when read, in
// removal order (a folder after its children).
#[derive(Debug, Default)]
pub(crate) struct CopiedSources(Vec<(PathBuf, EntryIdentity)>);

#[derive(Debug, Eq, Hash, PartialEq)]
struct EntryIdentity {
    dev: u64,
    ino: u64,
    kind: u32,
    size: u64,
    modified: (i64, i64),
}

impl EntryIdentity {
    fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        // A folder's size and times change as its own children are removed.
        let content = !metadata.is_dir();
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            kind: metadata.mode() & libc::S_IFMT,
            size: if content { metadata.size() } else { 0 },
            modified: if content {
                (metadata.mtime(), metadata.mtime_nsec())
            } else {
                (0, 0)
            },
        }
    }
}

impl CopiedSources {
    // A rename during a burst of deferred SMB closes can block until the
    // server times out. Give the client a chance to release its handles
    // once per large tree, while cancellation can still discard the stage.
    pub(super) fn settle_share(&self, path: &Path, progress: &CopyProgress<'_>) -> io::Result<()> {
        if self.0.len() >= BATCH_SIZE && smb_share(path) {
            for _ in 0..40 {
                progress.check()?;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        progress.check()
    }

    pub(crate) fn record(&mut self, path: &Path, metadata: &std::fs::Metadata) {
        self.0
            .push((path.to_path_buf(), EntryIdentity::of(metadata)));
    }

    // Removes each recorded entry that still has its recorded identity, one at a
    // time and without following links, so anything created or changed during
    // the copy stays.
    //
    // Returns the first entry kept, or `root` when it still exists unrecorded.
    pub(crate) fn remove_from(&self, root: &Path) -> Result<(), PathBuf> {
        let mut kept = None;
        for (path, identity) in &self.0 {
            let removed = match path.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Ok(md) if EntryIdentity::of(&md) == *identity => {
                    if md.is_dir() {
                        std::fs::remove_dir(path)
                    } else {
                        std::fs::remove_file(path)
                    }
                }
                Ok(_) => Err(io::Error::from(io::ErrorKind::Other)),
                Err(e) => Err(e),
            };
            if removed.is_err() && kept.is_none() {
                kept = Some(path.clone());
            }
        }
        match kept {
            Some(path) => Err(path),
            None if root.symlink_metadata().is_ok() => Err(root.to_path_buf()),
            None => Ok(()),
        }
    }
}

// The error for a move whose destination is complete but whose source kept
// `kept`.
pub(crate) fn source_kept(dst: &Path, kept: &Path) -> String {
    crate::i18n::format(
        "files-copied-to-but-kept-in-the-source-3d1f6a20",
        &[
            ("arg0", dst.display().to_string()),
            ("arg1", kept.display().to_string()),
        ],
    )
}

// Removes a staging or backup residue and reports what remains.
//
// Returns an empty string when nothing is left for the person to remove, otherwise
// a sentence naming the surviving path for the caller's error message.
pub(crate) fn remove_stage_residue_report(path: &Path) -> String {
    residue_cleanup_report(path, remove_stage_residue_fallible(path))
}

fn residue_cleanup_report(path: &Path, result: io::Result<()>) -> String {
    match result {
        Ok(()) => String::new(),
        // The next start removes an unfinished copy from its own hidden folder.
        Err(_) if super::copy_stage::is_stage_path(path) => String::new(),
        Err(_) => crate::i18n::format(
            "files-cleanup-incomplete-residue-at-could-not-abac9d1d",
            &[("arg0", (path.display()).to_string())],
        ),
    }
}

// Removes `path` without following symlinks; a missing path is `Ok`.
pub(crate) fn remove_stage_residue_fallible(path: &Path) -> io::Result<()> {
    let md = match path.symlink_metadata() {
        Ok(md) => md,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let ft = md.file_type();
    if ft.is_symlink() || !ft.is_dir() {
        std::fs::remove_file(path)
    } else {
        std::fs::remove_dir_all(path)
    }
}

// A copied tree can contain directories whose final mode forbids unlinking children.
pub(crate) fn remove_copied_stage(path: &Path) -> io::Result<()> {
    match remove_stage_residue_fallible(path) {
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            make_dirs_writable(path)?;
            remove_stage_residue_fallible(path)
        }
        result => result,
    }
}

pub(crate) fn make_dirs_writable(path: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    if !path.symlink_metadata()?.is_dir() {
        return Ok(());
    }
    let dir = std::fs::File::from(openat(
        CWD,
        path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let retained = format!("/proc/self/fd/{}", dir.as_raw_fd());
    let writable = dir.metadata()?.permissions().mode() | 0o700;
    std::fs::set_permissions(&retained, std::fs::Permissions::from_mode(writable))?;
    for child in std::fs::read_dir(retained)? {
        make_dirs_writable(&child?.path())?;
    }
    Ok(())
}

pub(crate) fn remove_copied_stage_report(path: &Path) -> String {
    residue_cleanup_report(path, remove_copied_stage(path))
}

#[path = "replacements.rs"]
pub(super) mod replacements;
#[path = "small_files.rs"]
mod small_files;
pub(crate) use small_files::SmallCopies;
use small_files::{BATCH_SIZE, NetworkWrites, SHARED_FILE, SMALL_FILE, is_smb, smb_share};

pub(crate) struct CopyProgress<'a> {
    cancelled: Option<&'a dyn Fn() -> bool>,
    entry_copied: &'a mut dyn FnMut(),
    interrupted: std::cell::Cell<bool>,
    // Hears when the copy starts or stops waiting for a server.
    pub(crate) waiting: Option<&'a dyn Fn(bool)>,
    // All workers on this paste wait for the same share.
    pub(crate) share: std::sync::Arc<crate::activity::ShareWait>,
    ordinary_copy: bool,
    // The source is known to be on a share, which is slow to ask.
    from_share: bool,
    // When set, nested FIFOs and sockets are recreated and device nodes are
    // left out and listed here instead of failing the copy.
    skipped_devices: Option<Vec<PathBuf>>,
}

impl<'a> CopyProgress<'a> {
    pub(crate) fn new(
        cancelled: Option<&'a dyn Fn() -> bool>,
        entry_copied: &'a mut dyn FnMut(),
    ) -> Self {
        Self {
            cancelled,
            entry_copied,
            interrupted: std::cell::Cell::new(false),
            waiting: None,
            share: Default::default(),
            ordinary_copy: false,
            from_share: false,
            skipped_devices: None,
        }
    }

    // Recreates nested FIFOs and sockets, which hold no bytes, and leaves out
    // device nodes, which an unprivileged copy cannot create.
    pub(crate) fn keeping_special_files(mut self) -> Self {
        self.skipped_devices = Some(Vec::new());
        self
    }

    pub(crate) fn take_skipped_devices(&mut self) -> Vec<PathBuf> {
        self.skipped_devices.take().unwrap_or_default()
    }

    fn wait(&self, waiting: bool) {
        if let Some(report) = self.waiting {
            report(waiting);
        }
    }

    pub(crate) fn check(&self) -> io::Result<()> {
        if self.cancelled.is_some_and(|cancelled| cancelled()) {
            self.interrupted.set(true);
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                crate::i18n::tr("Paste cancelled"),
            ));
        }
        Ok(())
    }
}

// Unsupported entries abort the private tree before it can be published.
pub(crate) fn copy_tree_into(
    src: &Path,
    dst: &Path,
    progress: &mut CopyProgress<'_>,
    copied: &mut CopiedSources,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let mut pending = NetworkWrites::new(dst);
    pending.share = std::sync::Arc::clone(&progress.share);
    if !pending.smb && !enzui_core::background_io::is_network_filesystem(dst) && smb_share(src) {
        pending.download = src.metadata().ok().map(|m| m.dev());
    }
    copy_tree_entries(
        src,
        dst,
        progress,
        copied,
        &mut HashMap::new(),
        &mut pending,
    )
}

fn copy_tree_entries(
    src: &Path,
    dst: &Path,
    progress: &mut CopyProgress<'_>,
    copied: &mut CopiedSources,
    links: &mut HashMap<EntryIdentity, PathBuf>,
    pending: &mut NetworkWrites,
) -> Result<(), String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let largest = if pending.large_downloads() && progress.ordinary_copy {
        SHARED_FILE
    } else {
        SMALL_FILE
    };
    let rd = std::fs::read_dir(src).map_err(|error| nested_transfer_error(src, error))?;
    for dent in rd {
        progress.check().map_err(transfer_error)?;
        let entry: Result<_, String> = (|| {
            let dent = dent.map_err(|e| {
                crate::i18n::format(
                    "files-aborting-staging-of-could-not-read-fdc1d8c4",
                    &[
                        ("arg0", (src.display()).to_string()),
                        ("e", (e).to_string()),
                    ],
                )
            })?;
            let child_src = dent.path();
            let child_dst = dst.join(dent.file_name());
            let failed = |error| nested_transfer_error(&child_src, error);
            let md = child_src.symlink_metadata().map_err(failed)?;
            Ok((child_src, child_dst, md))
        })();
        if let Ok((path, target, md)) = &entry
            && pending.accepts(md)
            && md.is_file()
            && md.nlink() == 1
            && md.len() <= largest
        {
            pending.finish(pending.limit(md.len()) - 1, progress, copied)?;
            while !pending.has_room(md.len()) {
                pending.finish(pending.len() - 1, progress, copied)?;
            }
            if let Err(error) = share_wait::create(target, progress).and_then(|output| {
                pending.start(
                    path,
                    target,
                    !pending.smb || progress.ordinary_copy,
                    Some(output),
                    md.len(),
                )
            }) {
                pending.finish(0, progress, copied)?;
                return Err(nested_transfer_error(path, error));
            }
            continue;
        }
        pending.finish(0, progress, copied)?;
        let (child_src, child_dst, md) = entry?;
        let failed = |error| nested_transfer_error(&child_src, error);
        let ft = md.file_type();
        if ft.is_symlink() {
            let target = std::fs::read_link(&child_src).map_err(failed)?;
            std::os::unix::fs::symlink(&target, &child_dst).map_err(failed)?;
            copied.record(&child_src, &md);
        } else if ft.is_dir() {
            create_private_dir(&child_dst).map_err(failed)?;
            copy_tree_entries(&child_src, &child_dst, progress, copied, links, pending)?;
            finish_copied_dir(&child_src, &md, &child_dst).map_err(failed)?;
            copied.record(&child_src, &md);
        } else if ft.is_file() {
            let read = copy_file_with_links(
                &child_src,
                &child_dst,
                progress,
                Some(links),
                !pending.smb || progress.ordinary_copy,
                None,
            )
            .map_err(failed)?;
            copied.record(&child_src, &read);
        } else if let Some(skipped) = progress.skipped_devices.as_mut() {
            if ft.is_block_device() || ft.is_char_device() {
                skipped.push(child_src);
                continue;
            }
            recreate_special_file(&md, &child_dst).map_err(failed)?;
            copied.record(&child_src, &md);
        } else {
            return Err(crate::i18n::format(
                "files-cannot-stage-unsupported-nested-file-type-0219b50d",
                &[
                    ("arg0", (child_src.display()).to_string()),
                    ("arg1", (describe_special_type(ft)).to_owned()),
                ],
            ));
        }
        (progress.entry_copied)();
    }
    pending.finish(0, progress, copied)
}

// Names the entry of a copied folder that stopped the copy, unless the whole
// destination did or the person cancelled.
fn nested_transfer_error(path: &Path, error: io::Error) -> String {
    let unrelated = matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::StorageFull | io::ErrorKind::ReadOnlyFilesystem
    );
    let message = transfer_error(error);
    match path.file_name() {
        Some(name) if !unrelated => format!("{}: {message}", name.to_string_lossy()),
        _ => message,
    }
}

// Creates a FIFO or socket node like `source` at the new path `dst`, with its
// permission bits and times. Nothing opens either node.
pub(crate) fn recreate_special_file(source: &std::fs::Metadata, dst: &Path) -> io::Result<()> {
    use rustix::fs::{AtFlags, CWD, FileType, Mode, Timespec, Timestamps};
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    let ft = source.file_type();
    let kind = if ft.is_fifo() {
        FileType::Fifo
    } else if ft.is_socket() {
        FileType::Socket
    } else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    rustix::fs::mknodat(CWD, dst, kind, Mode::from_raw_mode(0o600), 0)?;
    let times = Timestamps {
        last_access: Timespec {
            tv_sec: source.atime(),
            tv_nsec: source.atime_nsec() as _,
        },
        last_modification: Timespec {
            tv_sec: source.mtime(),
            tv_nsec: source.mtime_nsec() as _,
        },
    };
    rustix::fs::utimensat(CWD, dst, &times, AtFlags::SYMLINK_NOFOLLOW)?;
    std::fs::set_permissions(dst, std::fs::Permissions::from_mode(copied_mode(source)))
}

// The permission bits a copy keeps: everything but setuid and setgid, which a
// copy must not hand to whoever runs it next.
fn copied_mode(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o1777
}

fn copied_times(metadata: &std::fs::Metadata) -> std::fs::FileTimes {
    let mut times = std::fs::FileTimes::new();
    if let Ok(accessed) = metadata.accessed() {
        times = times.set_accessed(accessed);
    }
    if let Ok(modified) = metadata.modified() {
        times = times.set_modified(modified);
    }
    times
}

// Copies a regular file to a new `dst`, keeping its permission bits and
// access/modification times. The file is created with a private mode, so
// a private file is never readable by others mid-copy, and the data is
// synced before returning. Returns the source metadata read before the copy.
pub(crate) fn copy_file_preserving(
    src: &Path,
    dst: &Path,
    progress: &CopyProgress<'_>,
) -> io::Result<std::fs::Metadata> {
    copy_file_with_links(src, dst, progress, None, false, None)
}

#[path = "share_wait.rs"]
mod share_wait;

fn new_copy_file(dst: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)
}

// A share answers "try again" for a while after its server restarted. A small
// file is then read from its start again.
fn copy_file_with_links(
    src: &Path,
    dst: &Path,
    progress: &CopyProgress<'_>,
    mut links: Option<&mut HashMap<EntryIdentity, PathBuf>>,
    batch: bool,
    mut output: Option<std::fs::File>,
) -> io::Result<std::fs::Metadata> {
    use std::sync::atomic::Ordering::Relaxed;
    const RETRIES: usize = 15;
    let local = || rustix::fs::statfs(src).is_ok_and(|fs| !is_smb(&fs));
    let mut tried = 0;
    loop {
        let mut read_much = false;
        let copied = match copy_file_once(
            src,
            dst,
            progress,
            links.as_deref_mut(),
            batch,
            &mut output,
            &mut read_much,
        ) {
            Ok(Some(metadata)) => Ok(metadata),
            Ok(None) => {
                progress.check()?;
                continue;
            }
            Err(error) => Err(error),
        };
        let again = copied
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock);
        let retries = if progress.share.read_timeout.load(Relaxed) {
            1
        } else {
            RETRIES
        };
        if !again || read_much || tried >= retries || local() {
            if copied.is_ok() {
                progress.share.read_timeout.store(false, Relaxed);
            } else if again && tried >= retries {
                progress.share.read_timeout.store(true, Relaxed);
            }
            progress.wait(false);
            return copied;
        }
        tried += 1;
        progress.wait(true);
        for _ in 0..10 {
            progress.check()?;
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

fn close_output(file: std::fs::File) -> io::Result<()> {
    use std::os::fd::IntoRawFd;
    // CIFS reports delayed write errors on close even without an SMB FLUSH.
    #[allow(unsafe_code, reason = "File drops close errors")]
    // SAFETY: into_raw_fd transfers the sole responsibility to close this fd.
    if unsafe { libc::close(file.into_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// None means access returned and the partial copy was cleared.
fn copy_file_once(
    src: &Path,
    dst: &Path,
    progress: &CopyProgress<'_>,
    links: Option<&mut HashMap<EntryIdentity, PathBuf>>,
    batch: bool,
    output: &mut Option<std::fs::File>,
    read_much: &mut bool,
) -> io::Result<Option<std::fs::Metadata>> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let mut src_file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(src)?;
    // The kernel's SMB client fills what a file gained since its folder was
    // listed with zeros, unless its name is looked up after opening it.
    let looked_up = std::fs::symlink_metadata(src);
    let from_share =
        progress.from_share || rustix::fs::fstatfs(&src_file).is_ok_and(|fs| is_smb(&fs));
    if from_share {
        looked_up?;
    }
    let metadata = src_file.metadata()?;
    if !metadata.is_file()
        || output.is_some() && (metadata.len() > SHARED_FILE || metadata.nlink() != 1)
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let links = links.filter(|_| metadata.nlink() > 1);
    let identity = links.as_ref().map(|_| EntryIdentity::of(&metadata));
    if let Some(previous) = links
        .as_ref()
        .zip(identity.as_ref())
        .and_then(|(links, identity)| links.get(identity))
    {
        // Only a staged destination may supply the inode of a copied link.
        match std::fs::hard_link(previous, dst) {
            Ok(()) => return Ok(Some(metadata)),
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::EOPNOTSUPP | libc::EPERM | libc::EMLINK)
                ) => {}
            Err(error) => return Err(error),
        }
    }
    let tracked = batch && output.is_some();
    let mut dst_file = match output.take() {
        Some(file) => file,
        None => share_wait::create(dst, progress)?,
    };
    let result = (|| {
        if metadata.len() > u64::from(u32::MAX)
            && rustix::fs::fstatfs(&dst_file)
                .is_ok_and(|s| s.f_type == libc::MSDOS_SUPER_MAGIC as rustix::fs::FsWord)
        {
            return Err(io::Error::from_raw_os_error(libc::EFBIG));
        }
        copy_file_data(
            &mut src_file,
            &mut dst_file,
            metadata.len(),
            from_share,
            progress,
        )?;
        copy_access(&src_file, &dst_file, &metadata)?;
        dst_file.set_times(copied_times(&metadata))?;
        if !batch {
            dst_file.sync_all()?;
        }
        Ok::<(), io::Error>(())
    })();
    if let Err(err) = result {
        *read_much = dst_file
            .metadata()
            .map_or(true, |copy| copy.len() > SMALL_FILE);
        if share_wait::interrupted_write(progress, &err)
            && share_wait::wait_for_access(progress, dst)?
        {
            if tracked {
                // A replacement plan already names this inode. Start over
                // through the owned handle without changing that identity.
                dst_file.set_len(0)?;
                rustix::fs::seek(&dst_file, rustix::fs::SeekFrom::Start(0))?;
                *output = Some(dst_file);
            } else {
                enzui_security::tempstage::remove_if_path_names_file(dst, &dst_file)?;
            }
            return Ok(None);
        }
        let removed = enzui_security::tempstage::remove_if_path_names_file(dst, &dst_file);
        if let Err(cleanup) = removed {
            return Err(io::Error::other(format!(
                "{}{}",
                transfer_error(err),
                residue_cleanup_report(dst, Err(cleanup)),
            )));
        }
        return Err(err);
    }
    if batch {
        close_output(dst_file)?;
    }
    if let Some((links, identity)) = links.zip(identity) {
        links.insert(identity, dst.to_path_buf());
    }
    Ok(Some(metadata))
}

// The kernel's SMB client reads zeros where a file ended early on the server,
// so only the server can tell. It is asked whenever someone seeks to the end.
fn shrank(file: &std::fs::File, len: u64) -> io::Result<bool> {
    Ok(rustix::fs::seek(file, rustix::fs::SeekFrom::End(0))? < len)
}

fn copy_file_data(
    src: &mut std::fs::File,
    dst: &mut std::fs::File,
    len: u64,
    from_share: bool,
    progress: &CopyProgress<'_>,
) -> io::Result<()> {
    use rustix::fs::{SeekFrom, seek};
    use rustix::io::Errno;

    progress.check()?;
    // Asking a share for the holes in a small file takes longer than reading them.
    if len != 0 && !(from_share && len <= SMALL_FILE) {
        match data_extent(src, 0, len) {
            Ok(Some((0, end))) if end == len => {
                seek(&*src, SeekFrom::Start(0))?;
            }
            Err(Errno::INVAL | Errno::OPNOTSUPP | Errno::NOSYS) => {
                seek(&*src, SeekFrom::Start(0))?;
            }
            Err(Errno::SPIPE) => {}
            first => {
                let mut extent = first?;
                while let Some((start, end)) = extent {
                    seek(&*src, SeekFrom::Start(start))?;
                    seek(&*dst, SeekFrom::Start(start))?;
                    if copy_bytes(src, dst, end - start, progress)? != end - start {
                        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                    }
                    progress.check()?;
                    extent = data_extent(src, end, len)?;
                }
                if from_share && shrank(src, len)? {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                dst.set_len(len)?;
                return progress.check();
            }
        }
    }
    let copied = if from_share {
        // What is added meanwhile, as to a log or a recording, stays out.
        copy_bytes(src, dst, len, progress)?
    } else if progress.cancelled.is_some() {
        copy_bytes(src, dst, u64::MAX, progress)?
    } else {
        io::copy(src, dst)?
    };
    // Someone changed the file meanwhile, or the share stopped short.
    let short = copied < len && rustix::fs::fstatfs(&*dst).is_ok_and(|fs| is_smb(&fs));
    if short || from_share && (copied < len || shrank(src, len)?) {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    progress.check()
}

fn data_extent(
    src: &std::fs::File,
    offset: u64,
    len: u64,
) -> rustix::io::Result<Option<(u64, u64)>> {
    use rustix::fs::{SeekFrom, seek};
    use rustix::io::Errno;

    if offset >= len {
        return Ok(None);
    }
    let start = match seek(src, SeekFrom::Data(offset)) {
        Ok(start) if start < len => start,
        Ok(_) | Err(Errno::NXIO) => return Ok(None),
        Err(error) => return Err(error),
    };
    let end = seek(src, SeekFrom::Hole(start))?.min(len);
    if start < offset || end <= start {
        return Err(Errno::IO);
    }
    Ok(Some((start, end)))
}

fn copy_bytes(
    src: &mut std::fs::File,
    dst: &mut std::fs::File,
    limit: u64,
    progress: &CopyProgress<'_>,
) -> io::Result<u64> {
    use std::io::Read;

    let mut remaining = limit;
    while remaining != 0 {
        progress.check()?;
        let chunk = remaining.min(1024 * 1024);
        let copied = io::copy(&mut src.by_ref().take(chunk), dst)?;
        remaining -= copied;
        if copied < chunk {
            break;
        }
    }
    Ok(limit - remaining)
}

// A folder being filled by a copy: private to its owner until
// [`finish_copied_dir`] gives it the source's bits.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

// Gives a copied folder its source's times and permission bits, after its
// contents are in place (adding entries would move the times, and a
// read-only source mode would refuse them).
pub(crate) fn finish_copied_dir(
    src: &Path,
    source: &std::fs::Metadata,
    dst: &Path,
) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let original = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(src)?;
    let target = std::fs::File::open(dst)?;
    target.set_times(copied_times(source))?;
    copy_access(&original, &target, source)
}

fn copy_access(
    source: &std::fs::File,
    target: &std::fs::File,
    metadata: &std::fs::Metadata,
) -> io::Result<()> {
    use rustix::fs::{XattrFlags, fgetxattr, flistxattr, fremovexattr, fsetxattr};
    use rustix::io::Errno;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};

    const ACCESS: &[u8] = b"system.posix_acl_access";
    const DEFAULT: &[u8] = b"system.posix_acl_default";
    let mut mode = copied_mode(metadata);
    let mut names = vec![0; 65536];
    let length = match flistxattr(source, &mut names[..]) {
        Ok(length) => length,
        Err(Errno::OPNOTSUPP) => 0,
        Err(error) => return Err(error.into()),
    };
    let attributes = names[..length].split(|byte| *byte == 0);
    let has_acl = attributes
        .clone()
        .any(|name| name == ACCESS || name == DEFAULT);
    let target_meta = target.metadata()?;
    let mut keep_acl = metadata.uid() == target_meta.uid();
    if metadata.gid() != target_meta.gid()
        && (has_acl || (mode >> 3) & 7 != mode & 7)
        && fchown(target, None, Some(metadata.gid())).is_err()
    {
        keep_acl = false;
        let shared = (mode >> 3) & mode & 7;
        mode = (mode & !0o77) | (shared << 3) | shared;
    }
    // A destination can inherit access rules from its parent even with a private creation mode.
    for name in [ACCESS, DEFAULT] {
        if name == ACCESS || metadata.is_dir() {
            match fremovexattr(target, name) {
                Ok(()) | Err(Errno::NODATA | Errno::OPNOTSUPP) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    let mut value = vec![0; 65536];
    for name in attributes {
        let user = name.starts_with(b"user.");
        if !user && (!keep_acl || (name != ACCESS && name != DEFAULT)) {
            continue;
        }
        let count = fgetxattr(source, name, &mut value[..])?;
        match fsetxattr(target, name, &value[..count], XattrFlags::empty()) {
            Ok(()) => {}
            Err(Errno::OPNOTSUPP) => {
                if !user {
                    keep_acl = false;
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    // The group bits of an ACL are a mask. A named user can also have fewer
    // rights than "other", so neither set of bits is safe without the ACL.
    if has_acl && !keep_acl {
        mode &= 0o700;
    }
    target.set_permissions(std::fs::Permissions::from_mode(mode))
}

// A per-process counter in `staging_name` and `backup_name`, so concurrent moves
// to one destination pick distinct siblings.
fn next_stage_counter() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

// Reserves an unused sibling name for `dst` with the given marker, retrying
// [`STAGE_RESERVE_RETRIES`] times.
//
// The check is racy; callers consume the name immediately with no-replace
// `rename(2)`, and cross-fs staging uses `stage_source_exclusive` instead.
pub(crate) fn reserve_unused_sibling(dst: &Path, marker: &str) -> io::Result<PathBuf> {
    for _ in 0..STAGE_RESERVE_RETRIES {
        let candidate = marker_sibling(dst, marker)?;
        if candidate.symlink_metadata().is_err() {
            return Ok(candidate);
        }
    }
    Err(io::Error::other(crate::i18n::format(
        "files-could-not-reserve-a-unique-marker-7a0accf4",
        &[
            ("marker", (marker).to_owned()),
            ("arg0", (dst.display()).to_string()),
            ("arg1", (STAGE_RESERVE_RETRIES).to_string()),
        ],
    )))
}

pub(crate) fn marker_sibling(dst: &Path, marker: &str) -> io::Result<PathBuf> {
    let parent = dst.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::format(
                "files-cannot-stage-has-no-parent-a4d7719b",
                &[("arg0", (dst.display()).to_string())],
            ),
        )
    })?;
    if dst.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::i18n::format(
                "files-cannot-stage-has-no-filename-d7b99f94",
                &[("arg0", dst.display().to_string())],
            ),
        ));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    Ok(parent.join(format!(
        ".{marker}.{:x}.{nanos:x}.{:x}",
        std::process::id(),
        next_stage_counter(),
    )))
}

// Whether `dest_dir` has each source's name already. A share takes a while to
// answer, so several names are asked for at once. A name without an answer here
// is asked for again.
fn taken_names(srcs: &[PathBuf], dest_dir: &Path, cancel: Option<&CancelToken>) -> Vec<bool> {
    const AT_ONCE: usize = 8;
    if srcs.len() < 2 || !smb_share(dest_dir) {
        return Vec::new();
    }
    let ask = |srcs: &[PathBuf]| -> Vec<bool> {
        srcs.iter()
            .map(|src| {
                !cancel.is_some_and(CancelToken::is_terminal)
                    && src
                        .file_name()
                        .is_some_and(|name| dest_dir.join(name).symlink_metadata().is_ok())
            })
            .collect()
    };
    std::thread::scope(|scope| {
        let threads: Vec<_> = srcs
            .chunks(srcs.len().div_ceil(AT_ONCE))
            .map_while(|part| {
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || ask(part))
                    .ok()
            })
            .collect();
        threads
            .into_iter()
            .map_while(|thread| thread.join().ok())
            .flatten()
            .collect()
    })
}

// Splits a paste of `srcs` into `dest_dir` into the part that needs no decision
// and the part that does.
//
// Returns the whole plan (see [`crate::conflict::PastePlan`]). A Cut into its own
// folder is a no-op; a Copy into it plans the first free numbered sibling, such as
// `report (2).txt`.
pub(crate) fn plan_paste(
    srcs: &[PathBuf],
    dest_dir: &Path,
    mode: crate::conflict::ClipMode,
    cancel: Option<&CancelToken>,
) -> crate::conflict::PastePlan {
    let mut plan = crate::conflict::PastePlan::default();
    let mut reserved = std::collections::BTreeSet::new();
    let taken = taken_names(srcs, dest_dir, cancel);
    for (index, src) in srcs.iter().enumerate() {
        if cancel.is_some_and(CancelToken::is_terminal) {
            break;
        }
        let Some(name) = src.file_name() else {
            continue;
        };
        let mut dst = dest_dir.join(name);
        let mut known = taken.get(index).copied();
        let is_dir = crate::conflict::is_real_dir(src);
        if is_dir && is_within(dest_dir, src) {
            // Copying would re-enter its own output until the path is too long;
            // moving cannot work at all.
            plan.refused.push((
                src.clone(),
                dst,
                crate::i18n::tr("Cannot paste a folder into itself").to_owned(),
            ));
            continue;
        }
        if *src == dst {
            // Names are reserved across the batch so two planned copies cannot pick
            // the same not-yet-created destination.
            if mode == crate::conflict::ClipMode::Cut {
                continue;
            }
            dst = unique_copy_destination(src, dest_dir, &mut reserved);
            known = None;
        }
        if reserved.contains(&dst) {
            // Another item in this batch already takes the name (two
            // `report.txt` from different folders): keep both.
            dst = unique_copy_destination(src, dest_dir, &mut reserved);
            known = None;
        }
        if known.unwrap_or_else(|| dst.symlink_metadata().is_ok()) {
            plan.conflicts.push(crate::conflict::Conflict {
                kind: crate::conflict::classify(src, &dst),
                dst_info: describe_for_conflict(&dst),
                src_info: describe_for_conflict(src),
                src: src.clone(),
                dst,
                nested: false,
            });
        } else {
            reserved.insert(dst.clone());
            if is_dir
                && (mode == crate::conflict::ClipMode::Copy || on_other_filesystem(src, dest_dir))
            {
                plan.copy_folders.insert(dst.clone());
            }
            plan.clear.push((src.clone(), dst));
        }
    }
    plan
}

// Whether moving `src` into `dest_dir` has to copy its bytes.
fn on_other_filesystem(src: &Path, dest_dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (src.symlink_metadata(), dest_dir.metadata()) {
        (Ok(src), Ok(dest)) => src.dev() != dest.dev(),
        _ => false,
    }
}

// Chooses the first free sibling name for a same-folder copy.
//
// `report.txt` becomes `report (2).txt`; a directory named `report.txt` becomes
// `report.txt (2)`. `reserved` holds names already chosen in this pass.
// Whether `path` is `folder` or inside it, by canonical identity when both
// resolve and lexically otherwise.
fn is_within(path: &Path, folder: &Path) -> bool {
    match (std::fs::canonicalize(path), std::fs::canonicalize(folder)) {
        (Ok(path), Ok(folder)) => path.starts_with(folder),
        _ => path.starts_with(folder),
    }
}

fn unique_copy_destination(
    src: &Path,
    dest_dir: &Path,
    reserved: &mut std::collections::BTreeSet<PathBuf>,
) -> PathBuf {
    let name = src.file_name().map_or_else(
        || "Copy".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let is_dir = src
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir());
    let stem = if is_dir {
        name.as_str().into()
    } else {
        src.file_stem()
            .map_or_else(|| name.as_str().into(), |stem| stem.to_string_lossy())
    };
    let extension = (!is_dir)
        .then(|| src.extension().map(|extension| extension.to_string_lossy()))
        .flatten();

    (2..)
        .map(|index| {
            let candidate = match extension.as_deref() {
                Some(extension) if !extension.is_empty() => {
                    format!("{stem} ({index}).{extension}")
                }
                _ => format!("{stem} ({index})"),
            };
            dest_dir.join(candidate)
        })
        .find(|candidate| candidate.symlink_metadata().is_err() && !reserved.contains(candidate))
        .expect("an unbounded numeric suffix must eventually be free")
}

// Plans restoring one Trash entry to the full original path in `.trashinfo`.
//
// A missing original parent is refused, not recreated. An occupied destination
// becomes the same typed conflict paste uses.
pub(crate) fn plan_trash_restore(
    entry: &crate::trash::TrashEntry,
) -> Result<crate::conflict::PastePlan, String> {
    if entry.original_path == entry.trashed_path {
        return Err(crate::i18n::format(
            "files-could-not-restore-the-original-location-76a94d1f",
            &[("arg0", (entry.name).clone())],
        ));
    }
    let Some(parent) = entry.original_path.parent() else {
        return Err(crate::i18n::format(
            "files-could-not-restore-the-original-folder-76538c0c",
            &[("arg0", (entry.name).clone())],
        ));
    };
    if !parent.is_dir() {
        return Err(crate::i18n::format(
            "files-could-not-restore-the-original-folder-76538c0c",
            &[("arg0", (entry.name).clone())],
        ));
    }
    if !entry.trashed_path.exists() {
        return Err(crate::i18n::format(
            "files-could-not-restore-the-trash-entry-1368df06",
            &[("arg0", (entry.name).clone())],
        ));
    }

    let mut plan = crate::conflict::PastePlan::default();
    if entry.original_path.exists() {
        plan.conflicts.push(crate::conflict::Conflict {
            kind: crate::conflict::classify(&entry.trashed_path, &entry.original_path),
            dst_info: describe_for_conflict(&entry.original_path),
            src_info: describe_for_conflict(&entry.trashed_path),
            src: entry.trashed_path.clone(),
            dst: entry.original_path.clone(),
            nested: false,
        });
    } else {
        plan.clear
            .push((entry.trashed_path.clone(), entry.original_path.clone()));
    }
    Ok(plan)
}

// What the conflict dialog shows of one side.
fn describe_for_conflict(path: &Path) -> crate::conflict::ItemInfo {
    let Ok(metadata) = path.symlink_metadata() else {
        return crate::conflict::ItemInfo::default();
    };
    let is_dir = metadata.is_dir();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mime = super::file_mime(path, &name);
    let summary = if is_dir {
        super::properties::summarize_directory(path)
    } else {
        let kind = if metadata.is_symlink() {
            EntryKind::Symlink
        } else {
            EntryKind::File
        };
        format!("{} · {}", kind.label(&mime), format_bytes(metadata.len()))
    };
    crate::conflict::ItemInfo {
        is_dir,
        mime,
        size: metadata.len(),
        modified: metadata.modified().ok(),
        summary,
    }
}

// Copies `src` over `dst`, leaving `src` intact (`ConflictChoice::Replace`).
//
// The old destination stays intact until the replacement is staged, fsynced and
// published, so a failure never leaves a truncated final path. The source is
// never removed, whatever the [`PublishOutcome`].
#[cfg(test)]
pub(crate) fn copy_replacing_with(src: &Path, dst: &Path, seams: MoveSeams) -> Result<(), String> {
    copy_replacing_with_progress(src, dst, seams, &mut CopyProgress::new(None, &mut || {}))
        .map(|_| ())
}

// A requested cancellation can discard the stage until publication begins.
fn copy_replacing_with_progress(
    src: &Path,
    dst: &Path,
    seams: MoveSeams,
    progress: &mut CopyProgress<'_>,
) -> Result<Option<crate::journal::Displaced>, String> {
    progress.ordinary_copy = !seams.replace;
    let result = stage_source_and_flush_with_progress(src, dst, &seams, progress);
    progress.ordinary_copy = false;
    let (staged, _) = result?;
    if let Err(err) = progress.check() {
        let cleanup = remove_copied_stage_report(&staged);
        return Err(format!("{err}{cleanup}"));
    }
    match publish_with_backup(&staged, dst, &seams) {
        PublishOutcome::Published { displaced } => Ok(displaced),
        PublishOutcome::PublishedBackupRetained {
            backup,
            cleanup_error,
        } => Err(crate::i18n::format(
            "files-copied-to-but-backup-residue-at-878ad30f",
            &[
                ("arg0", (dst.display()).to_string()),
                ("arg1", (backup.display()).to_string()),
                ("cleanup_error", (cleanup_error)),
                ("arg2", (src.display()).to_string()),
            ],
        )),
        PublishOutcome::PublishedUncertain {
            backup,
            fsync_error,
        } => Err(match backup {
            Some(b) => crate::i18n::format(
                "files-copied-bytes-to-but-durability-of-446f54af",
                &[
                    ("arg0", (dst.display()).to_string()),
                    ("fsync_error", (fsync_error)),
                    ("arg1", (b.display()).to_string()),
                    ("arg2", (src.display()).to_string()),
                ],
            ),
            None => crate::i18n::format(
                "files-copied-bytes-to-but-durability-of-4bccf563",
                &[
                    ("arg0", (dst.display()).to_string()),
                    ("fsync_error", (fsync_error)),
                    ("arg1", (src.display()).to_string()),
                ],
            ),
        }),
        PublishOutcome::NotPublished { publish_error } => {
            // Staged duplicates the intact source, so removing it loses no data.
            let cleanup = remove_copied_stage_report(&staged);
            Err(format!("{publish_error}{cleanup}"))
        }
        PublishOutcome::Catastrophic {
            publish_error,
            rollback_error,
            backup,
        } => {
            let cleanup = remove_copied_stage_report(&staged);
            Err(crate::i18n::format(
                "files-catastrophic-copy-publish-for-publish-failed-f66070c2",
                &[
                    ("arg0", (dst.display()).to_string()),
                    ("publish_error", (publish_error)),
                    ("rollback_error", (rollback_error)),
                    ("arg1", (backup.display()).to_string()),
                    ("arg2", (src.display()).to_string()),
                    ("cleanup", (cleanup)),
                ],
            ))
        }
    }
}

// What Undo needs after a Replace: the published identity and where the
// replaced entry went. `None` when either is unknown.
fn replace_record(
    dst: &Path,
    displaced: Option<crate::journal::Displaced>,
) -> Option<Box<crate::conflict::ReplaceRecord>> {
    let displaced = displaced?;
    let incoming = crate::journal::InodeIdent::of(dst).ok()?;
    Some(Box::new(crate::conflict::ReplaceRecord {
        incoming,
        displaced,
    }))
}

// Unions folder `src` into folder `dst` (`ConflictChoice::Merge`).
//
// Entries free in `dst` are placed without replacing anything and matching
// subfolders merge recursively. Every other collision is returned undecided:
// merging authorises neither replacing a file nor swapping a file and a folder.
// A `Cut` removes each source folder once empty. An entry read error aborts.
fn merge_children(
    src: &Path,
    dst: &Path,
    mode: crate::conflict::ClipMode,
    remainder: &mut crate::conflict::MergeRemainder,
    progress: &mut CopyProgress<'_>,
    published_children: &mut bool,
) -> Result<(), String> {
    use crate::conflict::{ClipMode, is_real_dir};
    let undecided_before = remainder.conflicts.len();
    let rd = std::fs::read_dir(src).map_err(transfer_error)?;
    for dent in rd {
        progress.check().map_err(transfer_error)?;
        let dent = dent.map_err(|e| {
            crate::i18n::format(
                match mode {
                    ClipMode::Cut => "files-aborting-merge-of-into-could-not-5c2514a6",
                    ClipMode::Copy => "files-aborting-copy-merge-of-into-could-da1743d7",
                },
                &[
                    ("arg0", (src.display()).to_string()),
                    ("arg1", (dst.display()).to_string()),
                    ("e", (e).to_string()),
                ],
            )
        })?;
        let child_src = dent.path();
        let child_dst = dst.join(dent.file_name());
        if is_real_dir(&child_src) && is_real_dir(&child_dst) {
            merge_children(
                &child_src,
                &child_dst,
                mode,
                remainder,
                progress,
                published_children,
            )?;
        } else if child_dst.symlink_metadata().is_ok() {
            remainder.conflicts.push(crate::conflict::Conflict {
                kind: crate::conflict::classify(&child_src, &child_dst),
                dst_info: describe_for_conflict(&child_dst),
                src_info: describe_for_conflict(&child_src),
                src: child_src,
                dst: child_dst,
                nested: true,
            });
        } else {
            match mode {
                ClipMode::Cut => {
                    move_replacing_with_progress(
                        &child_src,
                        &child_dst,
                        MoveSeams::PLACE,
                        progress,
                    )?;
                }
                ClipMode::Copy => {
                    copy_replacing_with_progress(
                        &child_src,
                        &child_dst,
                        MoveSeams::PLACE,
                        progress,
                    )?;
                }
            }
            *published_children = true;
        }
    }
    if mode == ClipMode::Copy {
        return Ok(());
    }
    if remainder.conflicts.len() > undecided_before {
        remainder.source_dirs.push(src.to_path_buf());
        return Ok(());
    }
    // A leftover entry the app did not create (hidden file, racing writer)
    // must surface as an error, not success.
    std::fs::remove_dir(src).map_err(|e| {
        crate::i18n::format(
            "files-merged-children-of-into-but-the-07f3eb1b",
            &[
                ("arg0", (src.display()).to_string()),
                ("arg1", (dst.display()).to_string()),
                ("e", (e).to_string()),
            ],
        )
    })
}

// Removes the merged Cut source folders in `dirs` that are now empty, keeping
// the ones that still hold skipped or undecided entries.
pub(crate) fn remove_emptied_merge_sources(dirs: &mut Vec<PathBuf>) {
    dirs.retain(|dir| match std::fs::remove_dir(dir) {
        Ok(()) => false,
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    });
}

// Runs one conflict decision against the filesystem.
//
// A `Cut` moves and a `Copy` writes byte copies; `Skip` never arrives here.
//
// [`ClipMode`]: crate::conflict::ClipMode
#[cfg(test)]
pub(crate) fn perform_conflict_choice(
    src: &Path,
    dst: &Path,
    choice: crate::conflict::ConflictChoice,
    mode: crate::conflict::ClipMode,
) -> crate::conflict::ItemOutcome {
    perform_conflict_choice_with_progress(
        src,
        dst,
        choice,
        mode,
        &mut CopyProgress::new(None, &mut || {}),
    )
}

pub(crate) fn perform_conflict_choice_with_progress(
    src: &Path,
    dst: &Path,
    choice: crate::conflict::ConflictChoice,
    mode: crate::conflict::ClipMode,
    progress: &mut CopyProgress<'_>,
) -> crate::conflict::ItemOutcome {
    use crate::conflict::{ClipMode, ConflictChoice, ItemOutcome, is_real_dir};
    if progress.check().is_err() {
        return ItemOutcome::Cancelled {
            published_children: false,
        };
    }
    let mut published_children = false;
    let outcome = match (mode, choice) {
        (_, ConflictChoice::Skip) => ItemOutcome::Skipped,
        (ClipMode::Cut, ConflictChoice::KeepBoth) => {
            let unique = crate::conflict::unique_sibling_path(
                src,
                dst.parent().unwrap_or_else(|| Path::new(".")),
            );
            match move_replacing_with_progress(src, &unique, MoveSeams::PLACE, progress) {
                Ok(_) => ItemOutcome::Moved,
                Err(e) => ItemOutcome::Failed(e),
            }
        }
        (ClipMode::Copy, ConflictChoice::KeepBoth) => {
            let unique = crate::conflict::unique_sibling_path(
                src,
                dst.parent().unwrap_or_else(|| Path::new(".")),
            );
            match copy_replacing_with_progress(src, &unique, MoveSeams::PLACE, progress) {
                Ok(_) => ItemOutcome::Copied,
                Err(e) => ItemOutcome::Failed(e),
            }
        }
        (_, ConflictChoice::Merge) if !(is_real_dir(src) && is_real_dir(dst)) => {
            ItemOutcome::Failed(crate::i18n::format(
                "files-cannot-merge-it-is-no-longer-a-folder-8c2e41d7",
                &[("arg0", dst.display().to_string())],
            ))
        }
        (_, ConflictChoice::Merge) => {
            let mut remainder = crate::conflict::MergeRemainder::default();
            match merge_children(
                src,
                dst,
                mode,
                &mut remainder,
                progress,
                &mut published_children,
            ) {
                Ok(()) if remainder.conflicts.is_empty() => ItemOutcome::Merged,
                Ok(()) => ItemOutcome::MergedPartly(remainder),
                Err(e) => ItemOutcome::Failed(e),
            }
        }
        (ClipMode::Cut, ConflictChoice::Replace) => {
            match move_replacing_with_progress(src, dst, MoveSeams::PRODUCTION, progress) {
                Ok(displaced) => ItemOutcome::Replaced(replace_record(dst, displaced)),
                Err(e) => ItemOutcome::Failed(e),
            }
        }
        (ClipMode::Copy, ConflictChoice::Replace) => {
            match copy_replacing_with_progress(src, dst, MoveSeams::PRODUCTION, progress) {
                Ok(displaced) => ItemOutcome::Replaced(replace_record(dst, displaced)),
                Err(e) => ItemOutcome::Failed(e),
            }
        }
        (ClipMode::Cut, ConflictChoice::Place) => {
            match move_replacing_with_progress(src, dst, MoveSeams::PLACE, progress) {
                Ok(_) => ItemOutcome::Moved,
                Err(e) => ItemOutcome::Failed(e),
            }
        }
        (ClipMode::Copy, ConflictChoice::Place) => {
            match copy_replacing_with_progress(src, dst, MoveSeams::PLACE, progress) {
                Ok(_) => ItemOutcome::Copied,
                Err(e) => ItemOutcome::Failed(e),
            }
        }
    };
    if matches!(outcome, ItemOutcome::Failed(_)) && progress.interrupted.get() {
        ItemOutcome::Cancelled { published_children }
    } else {
        outcome
    }
}

#[cfg(test)]
mod paste_failure_tests {
    use super::*;
    use crate::conflict::{ClipMode, ConflictQueue, ItemOutcome, PastePlan};

    #[test]
    fn cancelled_copy_reports_a_failed_flush_and_keeps_a_racing_name() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let src = root.path().join("source");
        std::fs::write(&src, "new").unwrap();
        let mut batch = SmallCopies::new(&target, ClipMode::Copy).unwrap();
        let cancelled = std::cell::Cell::new(false);
        let check = || cancelled.get();
        let mut report = || {};
        let progress = CopyProgress::new(Some(&check), &mut report);
        let plan = PastePlan {
            clear: ["first", "second", "third", "fourth"]
                .map(|name| (src.clone(), target.join(name)))
                .to_vec(),
            copy_folders: Default::default(),
            conflicts: vec![],
            refused: vec![],
        };
        std::fs::write(target.join("second"), "old").unwrap();
        let mut queue = ConflictQueue::from_plan(
            target.clone(),
            ClipMode::Copy,
            plan,
            &mut |src, dst, _, _| {
                cancelled.set(dst == target.join("fourth"));
                batch.place(src, dst, &[], &progress).unwrap()
            },
        );
        assert!(queue.cancelled);
        assert_eq!(queue.completed_items(), 2);
        batch.finish_with(&mut queue, |_| {
            Err(io::Error::from_raw_os_error(libc::ENOSPC))
        });
        assert!(queue.changed_anything());
        assert_eq!(queue.completed_items(), 0);
        assert_eq!(queue.resolved.len(), 4);
        for index in [0, 2] {
            let item = &queue.resolved[index];
            assert!(
                matches!(&item.outcome, ItemOutcome::Failed(reason) if queue.summary() == *reason)
            );
            assert!(item.moved_identity.is_none());
        }
        assert_eq!(std::fs::read(target.join("first")).unwrap(), b"new");
        assert_eq!(std::fs::read(target.join("second")).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(target).unwrap().count(), 3);
    }

    #[test]
    fn small_file_with_a_hole_is_copied_whole_from_a_share() {
        use std::os::unix::fs::FileExt;
        let root = tempfile::tempdir().unwrap();
        let (src, dst) = (root.path().join("source"), root.path().join("copy"));
        let file = std::fs::File::create(&src).unwrap();
        file.write_all_at(b"end", 100_000).unwrap();
        file.set_len(SMALL_FILE).unwrap();
        let mut entry_copied = || {};
        let mut progress = CopyProgress::new(None, &mut entry_copied);
        progress.from_share = true;
        copy_file_with_links(&src, &dst, &progress, None, true, None).unwrap();
        assert!(std::fs::read(src).unwrap() == std::fs::read(dst).unwrap());
    }

    #[test]
    fn copied_files_keep_named_access_rules_and_user_attributes() {
        use rustix::fs::{XattrFlags, fgetxattr, fsetxattr};
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("source");
        let dst = root.path().join("copy");
        let original = std::fs::File::create(&src).unwrap();
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, bits, id) in [
            (1u16, 6u16, u32::MAX),
            (2, 4, 12345),
            (4, 0, u32::MAX),
            (16, 4, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            acl.extend(tag.to_le_bytes());
            acl.extend(bits.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        let attrs = [
            ("system.posix_acl_access", acl.as_slice()),
            ("user.note", b"private"),
        ];
        for (name, value) in attrs {
            fsetxattr(&original, name, value, XattrFlags::empty()).unwrap();
        }
        copy_file_preserving(&src, &dst, &CopyProgress::new(None, &mut || {})).unwrap();
        let copy = std::fs::File::open(dst).unwrap();
        for (name, value) in attrs {
            let mut buf = [0; 128];
            let size = fgetxattr(&copy, name, &mut buf[..]).unwrap();
            assert_eq!(&buf[..size], value);
        }
    }

    #[test]
    fn a_share_sends_exactly_what_it_promised_or_the_copy_fails() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("photo");
        std::fs::write(&path, vec![7; 5000]).unwrap();
        let mut tick = || {};
        let progress = CopyProgress::new(None, &mut tick);
        for (promised, whole) in [(5000, true), (6000, false), (4000, true)] {
            let mut src = std::fs::File::open(&path).unwrap();
            let mut dst = tempfile::tempfile().unwrap();
            let copied = copy_file_data(&mut src, &mut dst, promised, true, &progress);
            assert_eq!(copied.is_ok(), whole, "{promised}");
            assert_eq!(dst.metadata().unwrap().len(), promised.min(5000));
        }
    }

    #[test]
    fn a_failed_folder_copy_names_the_item() {
        let root = tempfile::tempdir().unwrap();
        let (src, dst) = (root.path().join("src"), root.path().join("dst"));
        for dir in [&src, &dst] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("film.mkv"), "x").unwrap();
        }
        let error = copy_tree_into(
            &src,
            &dst,
            &mut CopyProgress::new(None, &mut || {}),
            &mut CopiedSources::default(),
        )
        .unwrap_err();
        assert!(error.starts_with("film.mkv: "), "{error}");
    }

    #[test]
    fn cancelled_batch_preserves_published_file_and_discards_partial_file() {
        let root = tempfile::tempdir().expect("fixture");
        let target = root.path().join("target");
        std::fs::create_dir(&target).expect("target");
        let first = root.path().join("first");
        let large = root.path().join("large");
        let last = root.path().join("last");
        std::fs::write(&first, b"complete").expect("first");
        const LENGTH: u64 = 8 * 1024 * 1024;
        std::fs::write(&large, vec![1; LENGTH as usize]).unwrap();
        std::fs::write(&last, b"last").expect("last");
        let plan = plan_paste(&[first, large.clone(), last], &target, ClipMode::Copy, None);

        let observed = std::cell::Cell::new(0);
        let cancelled = || {
            if !target.join("first").is_file() {
                return false;
            }
            for entry in std::fs::read_dir(&target).unwrap() {
                let entry = entry.unwrap();
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".files-app-stage.")
                    && entry
                        .path()
                        .join("entry")
                        .metadata()
                        .map_or(0, |md| md.len())
                        > 0
                {
                    observed.set(
                        entry
                            .path()
                            .join("entry")
                            .metadata()
                            .map_or(0, |md| md.len()),
                    );
                    return true;
                }
            }
            observed.get() > 0
        };
        let queue = ConflictQueue::from_plan(
            target.clone(),
            ClipMode::Copy,
            plan,
            &mut |src, dst, choice, mode| {
                perform_conflict_choice_with_progress(
                    src,
                    dst,
                    choice,
                    mode,
                    &mut CopyProgress::new(Some(&cancelled), &mut || {}),
                )
            },
        );
        assert!((1..LENGTH).contains(&observed.get()));
        assert!(queue.cancelled);
        assert_eq!(queue.completed_items(), 1);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
        assert_eq!(std::fs::read(target.join("first")).unwrap(), b"complete");
        assert_eq!(std::fs::metadata(large).unwrap().len(), LENGTH);
    }

    #[test]
    fn paste_reports_destination_full_and_preserves_the_source() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let destination = temp.path().join("destination");
        std::fs::write(&source, b"source bytes").unwrap();
        let plan = PastePlan {
            clear: vec![(source.clone(), destination.clone())],
            ..PastePlan::default()
        };
        let queue = ConflictQueue::from_plan(
            temp.path().to_owned(),
            ClipMode::Copy,
            plan,
            &mut |src, dst, _, _| match copy_replacing_with(
                src,
                dst,
                MoveSeams {
                    stage_copy_override: Some(|_, staged| {
                        std::fs::write(staged, b"partial")?;
                        Err(io::Error::from_raw_os_error(libc::ENOSPC))
                    }),
                    ..MoveSeams::PLACE
                },
            ) {
                Ok(()) => ItemOutcome::Copied,
                Err(error) => ItemOutcome::Failed(error),
            },
        );
        assert_eq!(
            queue.summary(),
            crate::i18n::format("files-not-enough-space", &[])
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"source bytes");
        assert!(!destination.exists());
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    }
}
