// Descriptor-relative, no-follow cross-filesystem restore for Trash
// directories and symlinks.

use super::{PublishCustody, RestoreError, RestoredPayload};
use enzui_security::secure_dir::RetainedDir;
use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, Stat, Timespec, Timestamps, fchmod, fstat,
    fsync, futimens, mkdirat, openat, readlinkat, renameat_with, statat, symlinkat, unlinkat,
    utimensat,
};
use rustix::io::Errno;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_COPY_DEPTH: usize = 128;
const COPY_BUFFER_BYTES: usize = 64 * 1024;
static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) fn restore_non_regular_cross_device(
    files_dir: &RetainedDir,
    payload_name: &OsStr,
    expected_source_identity: (u64, u64),
    dest_parent: &RetainedDir,
    dest_name: &OsStr,
    original_path: &Path,
) -> Result<RestoredPayload, RestoreError> {
    validate_basename(payload_name).map_err(|()| RestoreError::InvalidTrashPath)?;
    validate_basename(dest_name).map_err(|()| RestoreError::InvalidOriginalPath)?;

    let src_stat = statat(files_dir.as_fd(), payload_name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| RestoreError::Io(e.into()))?;
    if (src_stat.st_dev, src_stat.st_ino) != expected_source_identity {
        return Err(RestoreError::SourceIdentityChanged);
    }

    match FileType::from_raw_mode(src_stat.st_mode) {
        FileType::Directory => restore_directory_cross_device(
            files_dir,
            payload_name,
            expected_source_identity,
            dest_parent,
            dest_name,
            original_path,
        ),
        FileType::Symlink => restore_symlink_cross_device(
            files_dir,
            payload_name,
            &src_stat,
            expected_source_identity,
            dest_parent,
            dest_name,
            original_path,
        ),
        _ => Err(RestoreError::CrossDeviceUnsupported),
    }
}

fn restore_directory_cross_device(
    files_dir: &RetainedDir,
    payload_name: &OsStr,
    expected_source_identity: (u64, u64),
    dest_parent: &RetainedDir,
    dest_name: &OsStr,
    original_path: &Path,
) -> Result<RestoredPayload, RestoreError> {
    match statat(dest_parent.as_fd(), dest_name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => {
            return Err(RestoreError::DestinationOccupied {
                at: original_path.to_path_buf(),
            });
        }
        Err(Errno::NOENT) => {}
        Err(err) => return Err(RestoreError::Io(err.into())),
    }

    let src_fd = openat(
        files_dir.as_fd(),
        payload_name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| RestoreError::Io(e.into()))?;
    let src_stat = fstat(&src_fd).map_err(|e| RestoreError::Io(e.into()))?;
    if (src_stat.st_dev, src_stat.st_ino) != expected_source_identity {
        return Err(RestoreError::SourceIdentityChanged);
    }

    let (stage_name, stage_fd, stage_identity) = create_staging_dir(dest_parent.as_fd())?;

    let copy_result = (|| -> Result<(), RestoreError> {
        let mut copy_buf = vec![0_u8; COPY_BUFFER_BYTES];
        copy_dir_contents(src_fd.as_fd(), stage_fd.as_fd(), 0, &mut copy_buf)?;
        apply_dir_attrs(stage_fd.as_fd(), &src_stat)?;
        fsync(&stage_fd).map_err(|e| RestoreError::Io(e.into()))?;
        let current_src = statat(files_dir.as_fd(), payload_name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| RestoreError::Io(e.into()))?;
        if (current_src.st_dev, current_src.st_ino) != expected_source_identity {
            return Err(RestoreError::SourceIdentityChanged);
        }
        Ok(())
    })();

    drop(src_fd);

    if let Err(err) = copy_result {
        drop(stage_fd);
        let _ = remove_dir_tree_if_identity(dest_parent.as_fd(), &stage_name, stage_identity);
        return Err(err);
    }

    drop(stage_fd);

    if let Err(err) = renameat_with(
        dest_parent.as_fd(),
        &stage_name,
        dest_parent.as_fd(),
        dest_name,
        RenameFlags::NOREPLACE,
    ) {
        let _ = remove_dir_tree_if_identity(dest_parent.as_fd(), &stage_name, stage_identity);
        return Err(if err == Errno::EXIST {
            RestoreError::DestinationOccupied {
                at: original_path.to_path_buf(),
            }
        } else {
            RestoreError::Io(err.into())
        });
    }

    if let Err(err) = dest_parent.sync_all() {
        return Err(RestoreError::Pending {
            custody: PublishCustody::Both,
            diagnostic: err.to_string(),
        });
    }

    match dest_parent.entry_identity(dest_name) {
        Ok(id) if id == stage_identity => {}
        Ok(_) => {
            return Err(RestoreError::Pending {
                custody: PublishCustody::Uncertain,
                diagnostic: "restored directory identity changed after publication".to_owned(),
            });
        }
        Err(err) => {
            return Err(RestoreError::Pending {
                custody: PublishCustody::Uncertain,
                diagnostic: err.to_string(),
            });
        }
    }

    match remove_dir_tree_if_identity(files_dir.as_fd(), payload_name, expected_source_identity) {
        Ok(true) => {}
        Ok(false) => {
            return Err(RestoreError::Pending {
                custody: PublishCustody::Both,
                diagnostic: "trashed directory identity changed before removal".to_owned(),
            });
        }
        Err(err) => {
            return Err(RestoreError::Pending {
                custody: PublishCustody::Both,
                diagnostic: err.to_string(),
            });
        }
    }

    if let Err(err) = files_dir.sync_all() {
        return Err(RestoreError::Pending {
            custody: PublishCustody::Destination,
            diagnostic: err.to_string(),
        });
    }

    Ok(RestoredPayload {
        copied_across_devices: true,
        destination_identity: stage_identity,
    })
}

fn restore_symlink_cross_device(
    files_dir: &RetainedDir,
    payload_name: &OsStr,
    src_stat: &Stat,
    expected_source_identity: (u64, u64),
    dest_parent: &RetainedDir,
    dest_name: &OsStr,
    original_path: &Path,
) -> Result<RestoredPayload, RestoreError> {
    let target = readlinkat(files_dir.as_fd(), payload_name, Vec::new())
        .map_err(|e| RestoreError::Io(e.into()))?;
    let current_src = statat(files_dir.as_fd(), payload_name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| RestoreError::Io(e.into()))?;
    if (current_src.st_dev, current_src.st_ino) != expected_source_identity {
        return Err(RestoreError::SourceIdentityChanged);
    }

    if let Err(err) = symlinkat(&target, dest_parent.as_fd(), dest_name) {
        return Err(if err == Errno::EXIST {
            RestoreError::DestinationOccupied {
                at: original_path.to_path_buf(),
            }
        } else {
            RestoreError::Io(err.into())
        });
    }
    let _ = utimensat(
        dest_parent.as_fd(),
        dest_name,
        &timestamps_from_stat(src_stat),
        AtFlags::SYMLINK_NOFOLLOW,
    );

    let dest_identity = match dest_parent.entry_identity(dest_name) {
        Ok(id) => id,
        Err(err) => {
            return Err(RestoreError::Pending {
                custody: PublishCustody::Uncertain,
                diagnostic: err.to_string(),
            });
        }
    };

    if let Err(err) = dest_parent.sync_all() {
        return Err(RestoreError::Pending {
            custody: PublishCustody::Both,
            diagnostic: err.to_string(),
        });
    }

    let post_src = match statat(files_dir.as_fd(), payload_name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(err) => {
            return Err(RestoreError::Pending {
                custody: PublishCustody::Both,
                diagnostic: io::Error::from(err).to_string(),
            });
        }
    };
    if (post_src.st_dev, post_src.st_ino) != expected_source_identity {
        return Err(RestoreError::Pending {
            custody: PublishCustody::Both,
            diagnostic: "trashed symlink identity changed before removal".to_owned(),
        });
    }
    if let Err(err) = unlinkat(files_dir.as_fd(), payload_name, AtFlags::empty()) {
        return Err(RestoreError::Pending {
            custody: PublishCustody::Both,
            diagnostic: io::Error::from(err).to_string(),
        });
    }
    if let Err(err) = files_dir.sync_all() {
        return Err(RestoreError::Pending {
            custody: PublishCustody::Destination,
            diagnostic: err.to_string(),
        });
    }

    Ok(RestoredPayload {
        copied_across_devices: true,
        destination_identity: dest_identity,
    })
}

fn create_staging_dir(
    dest_parent: BorrowedFd<'_>,
) -> Result<(OsString, OwnedFd, (u64, u64)), RestoreError> {
    let pid = std::process::id();
    let mode = Mode::RUSR | Mode::WUSR | Mode::XUSR;
    for _ in 0..64 {
        let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = OsString::from(format!(".enzui-restore-{pid}-{seq:x}"));
        match mkdirat(dest_parent, &name, mode) {
            Ok(()) => {
                let fd = openat(
                    dest_parent,
                    &name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| {
                    let _ = unlinkat(dest_parent, &name, AtFlags::REMOVEDIR);
                    RestoreError::Io(e.into())
                })?;
                let st = fstat(&fd).map_err(|e| {
                    let _ = unlinkat(dest_parent, &name, AtFlags::REMOVEDIR);
                    RestoreError::Io(e.into())
                })?;
                return Ok((name, fd, (st.st_dev, st.st_ino)));
            }
            Err(Errno::EXIST) => continue,
            Err(err) => return Err(RestoreError::Io(err.into())),
        }
    }
    Err(RestoreError::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique restore staging directory",
    )))
}

fn copy_dir_contents(
    src_dir: BorrowedFd<'_>,
    dst_dir: BorrowedFd<'_>,
    depth: usize,
    copy_buf: &mut [u8],
) -> Result<(), RestoreError> {
    if depth >= MAX_COPY_DEPTH {
        return Err(RestoreError::Io(io::Error::other(
            "directory nesting exceeded restore limit",
        )));
    }
    let dup = openat(
        src_dir,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| RestoreError::Io(e.into()))?;
    let entries = Dir::read_from(dup).map_err(|e| RestoreError::Io(e.into()))?;

    for entry_res in entries {
        let entry = entry_res.map_err(|e| RestoreError::Io(e.into()))?;
        let raw_name = entry.file_name().to_bytes();
        if raw_name == b"." || raw_name == b".." {
            continue;
        }
        let name = OsStr::from_bytes(raw_name);
        let st = statat(src_dir, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| RestoreError::Io(e.into()))?;
        match FileType::from_raw_mode(st.st_mode) {
            FileType::RegularFile => copy_regular_file(src_dir, dst_dir, name, &st, copy_buf)?,
            FileType::Directory => {
                let src_sub = openat(
                    src_dir,
                    name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| RestoreError::Io(e.into()))?;
                let open_st = fstat(&src_sub).map_err(|e| RestoreError::Io(e.into()))?;
                if (open_st.st_dev, open_st.st_ino) != (st.st_dev, st.st_ino) {
                    return Err(RestoreError::SourceIdentityChanged);
                }
                mkdirat(dst_dir, name, Mode::RUSR | Mode::WUSR | Mode::XUSR)
                    .map_err(|e| RestoreError::Io(e.into()))?;
                let dst_sub = openat(
                    dst_dir,
                    name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| RestoreError::Io(e.into()))?;
                copy_dir_contents(src_sub.as_fd(), dst_sub.as_fd(), depth + 1, copy_buf)?;
                apply_dir_attrs(dst_sub.as_fd(), &open_st)?;
                fsync(&dst_sub).map_err(|e| RestoreError::Io(e.into()))?;
            }
            FileType::Symlink => {
                let target = readlinkat(src_dir, name, Vec::new())
                    .map_err(|e| RestoreError::Io(e.into()))?;
                symlinkat(&target, dst_dir, name).map_err(|e| RestoreError::Io(e.into()))?;
                let _ = utimensat(
                    dst_dir,
                    name,
                    &timestamps_from_stat(&st),
                    AtFlags::SYMLINK_NOFOLLOW,
                );
            }
            _ => return Err(RestoreError::CrossDeviceUnsupported),
        }
    }
    Ok(())
}

fn copy_regular_file(
    src_dir: BorrowedFd<'_>,
    dst_dir: BorrowedFd<'_>,
    name: &OsStr,
    expected_stat: &Stat,
    copy_buf: &mut [u8],
) -> Result<(), RestoreError> {
    let src_fd = openat(
        src_dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| RestoreError::Io(e.into()))?;
    let open_st = fstat(&src_fd).map_err(|e| RestoreError::Io(e.into()))?;
    if FileType::from_raw_mode(open_st.st_mode) != FileType::RegularFile
        || (open_st.st_dev, open_st.st_ino) != (expected_stat.st_dev, expected_stat.st_ino)
    {
        return Err(RestoreError::SourceIdentityChanged);
    }

    let dst_fd = openat(
        dst_dir,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|e| RestoreError::Io(e.into()))?;

    let mut src_file = File::from(src_fd);
    let mut dst_file = File::from(dst_fd);
    loop {
        let count = src_file.read(copy_buf).map_err(RestoreError::Io)?;
        if count == 0 {
            break;
        }
        dst_file
            .write_all(&copy_buf[..count])
            .map_err(RestoreError::Io)?;
    }

    fchmod(&dst_file, Mode::from_raw_mode(open_st.st_mode & 0o777))
        .map_err(|e| RestoreError::Io(e.into()))?;
    futimens(&dst_file, &timestamps_from_stat(&open_st)).map_err(|e| RestoreError::Io(e.into()))?;
    fsync(&dst_file).map_err(|e| RestoreError::Io(e.into()))?;
    Ok(())
}

fn apply_dir_attrs(dir_fd: BorrowedFd<'_>, src_stat: &Stat) -> Result<(), RestoreError> {
    fchmod(dir_fd, Mode::from_raw_mode(src_stat.st_mode & 0o777))
        .map_err(|e| RestoreError::Io(e.into()))?;
    futimens(dir_fd, &timestamps_from_stat(src_stat)).map_err(|e| RestoreError::Io(e.into()))?;
    Ok(())
}

fn timestamps_from_stat(st: &Stat) -> Timestamps {
    Timestamps {
        last_access: Timespec {
            tv_sec: st.st_atime,
            tv_nsec: i64::try_from(st.st_atime_nsec).unwrap_or(0),
        },
        last_modification: Timespec {
            tv_sec: st.st_mtime,
            tv_nsec: i64::try_from(st.st_mtime_nsec).unwrap_or(0),
        },
    }
}

fn validate_basename(name: &OsStr) -> Result<(), ()> {
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || bytes == b"."
        || bytes == b".."
        || bytes.contains(&b'/')
        || bytes.contains(&b'\0')
    {
        return Err(());
    }
    Ok(())
}

// Removes `name` and its subtree only while `name` still names `expected_identity`,
// opening directories without following symlinks and restoring owner-rwx on
// read-only subdirectories so cleanup completes.
fn remove_dir_tree_if_identity(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    expected_identity: (u64, u64),
) -> io::Result<bool> {
    let pre = match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(Errno::NOENT) => return Ok(true),
        Err(err) => return Err(err.into()),
    };
    if (pre.st_dev, pre.st_ino) != expected_identity
        || FileType::from_raw_mode(pre.st_mode) != FileType::Directory
    {
        return Ok(false);
    }

    let dir_fd = openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let opened = fstat(&dir_fd).map_err(io::Error::from)?;
    if (opened.st_dev, opened.st_ino) != expected_identity {
        return Ok(false);
    }

    if !clean_dir_contents(dir_fd.as_fd(), 0)? {
        return Ok(false);
    }
    drop(dir_fd);

    let post = match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => st,
        Err(Errno::NOENT) => return Ok(true),
        Err(err) => return Err(err.into()),
    };
    if (post.st_dev, post.st_ino) != expected_identity {
        return Ok(false);
    }
    unlinkat(parent, name, AtFlags::REMOVEDIR).map_err(io::Error::from)?;
    Ok(true)
}

fn clean_dir_contents(dir_fd: BorrowedFd<'_>, depth: usize) -> io::Result<bool> {
    if depth >= MAX_COPY_DEPTH {
        return Ok(false);
    }
    let st = fstat(dir_fd).map_err(io::Error::from)?;
    if (st.st_mode & 0o700) != 0o700 {
        let _ = fchmod(dir_fd, Mode::from_raw_mode((st.st_mode & 0o777) | 0o700));
    }

    let dup = openat(
        dir_fd,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let entries = Dir::read_from(dup).map_err(io::Error::from)?;
    let mut names: Vec<OsString> = Vec::new();
    for entry_res in entries {
        let entry = entry_res.map_err(io::Error::from)?;
        let raw = entry.file_name().to_bytes();
        if raw == b"." || raw == b".." {
            continue;
        }
        names.push(OsStr::from_bytes(raw).to_os_string());
    }

    for child in names {
        let child_st = match statat(dir_fd, &child, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(Errno::NOENT) => continue,
            Err(err) => return Err(err.into()),
        };
        if FileType::from_raw_mode(child_st.st_mode) == FileType::Directory {
            if !remove_dir_tree_if_identity(dir_fd, &child, (child_st.st_dev, child_st.st_ino))? {
                return Ok(false);
            }
        } else {
            unlinkat(dir_fd, &child, AtFlags::empty()).map_err(io::Error::from)?;
        }
    }
    Ok(true)
}
