use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;

use rustix::fs::{AtFlags, Dir, Mode, OFlags, ResolveFlags};
use rustix::io::Errno;

struct Level {
    directory: OwnedFd,
    // Entries still to remove. The last one is the directory of the next level
    // while that level exists.
    names: Vec<OsString>,
}

// Removes the directory `name` in `parent` with everything beneath it, as long
// as the name still denotes `identity`; `Ok(false)` when it denotes something
// else.
//
// Links are removed, never followed, and a file system mounted beneath the
// directory is not entered. Folders without owner access get it first. An
// entry that cannot be removed does not keep the others: the first failure is
// returned after the rest is gone.
pub(super) fn remove_tree_if_identity(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    identity: (u64, u64),
) -> io::Result<bool> {
    let top = open_child(parent, name)?;
    let stat = rustix::fs::fstat(&top)?;
    if (stat.st_dev, stat.st_ino) != identity {
        return Ok(false);
    }
    let mut failure = None;
    let mut levels = vec![read_level(top)?];
    while let Some(level) = levels.last_mut() {
        let Some(name) = level.names.last() else {
            levels.pop();
            if let Some(above) = levels.last_mut()
                && let Some(name) = above.names.pop()
            {
                keep_first(
                    &mut failure,
                    rustix::fs::unlinkat(&above.directory, &name, AtFlags::REMOVEDIR),
                );
            }
            continue;
        };
        match rustix::fs::unlinkat(&level.directory, name, AtFlags::empty()) {
            // POSIX names EPERM for a directory, Linux EISDIR.
            Err(refused @ (Errno::ISDIR | Errno::PERM)) => {
                match open_child(level.directory.as_fd(), name).and_then(read_level) {
                    Ok(below) => levels.push(below),
                    Err(error) => {
                        level.names.pop();
                        keep_first(
                            &mut failure,
                            Err(match error {
                                Errno::NOTDIR | Errno::LOOP => refused,
                                error => error,
                            }),
                        );
                    }
                }
            }
            outcome => {
                level.names.pop();
                keep_first(&mut failure, outcome);
            }
        }
    }
    if let Some(error) = failure {
        return Err(error.into());
    }
    let stat = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if (stat.st_dev, stat.st_ino) != identity {
        return Ok(false);
    }
    rustix::fs::unlinkat(parent, name, AtFlags::REMOVEDIR)?;
    Ok(true)
}

fn keep_first(failure: &mut Option<Errno>, outcome: Result<(), Errno>) {
    if let Err(error) = outcome
        && error != Errno::NOENT
    {
        failure.get_or_insert(error);
    }
}

fn open_child(parent: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd, Errno> {
    rustix::fs::openat2(
        parent,
        name,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
    )
}

fn read_level(directory: OwnedFd) -> Result<Level, Errno> {
    use std::os::fd::AsRawFd;

    let mode = Mode::from_raw_mode(rustix::fs::fstat(&directory)?.st_mode);
    if !mode.contains(Mode::RWXU) {
        // An O_PATH descriptor refuses fchmod; its /proc name reaches the same
        // inode. A refusal shows when the entries are read or removed.
        let _ = rustix::fs::chmod(
            format!("/proc/self/fd/{}", directory.as_raw_fd()),
            mode | Mode::RWXU,
        );
    }
    let mut names = Vec::new();
    let entries = rustix::fs::openat(
        &directory,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    for entry in Dir::new(entries)? {
        let name = entry?.file_name().to_bytes().to_vec();
        if name != b"." && name != b".." {
            names.push(OsString::from_vec(name));
        }
    }
    Ok(Level { directory, names })
}
