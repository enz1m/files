use super::super::copy_stage::CopyStage;
use super::*;
use crate::conflict::{
    ClipMode, Conflict, ConflictChoice, ConflictKind, ConflictQueue, ItemOutcome,
};
use crate::journal::{Displaced, InodeIdent};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};

#[derive(serde::Serialize, serde::Deserialize)]
struct Pair {
    name: Vec<u8>,
    backup: Vec<u8>,
    old: u64,
    new: u64,
    size: u64,
}

fn regular(path: &Path) -> io::Result<std::fs::Metadata> {
    let md = path.symlink_metadata()?;
    if md.is_file() && md.nlink() == 1 {
        Ok(md)
    } else {
        Err(io::ErrorKind::InvalidInput.into())
    }
}

// Each question uses a fresh handle. Bypass the page cache in both
// directions so only the server that handled the flush can answer.
const MARKERS: [&str; 3] = [".sync-probe", ".sync-before", ".sync-after"];

fn marker(dir: &Path, name: &str) -> io::Result<File> {
    File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_DIRECT | libc::O_NOFOLLOW)
        .open(dir.join(name))
}

fn confirm(file: &File) -> io::Result<()> {
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    let mut page = Page([0; 4096]);
    page.0[..11].copy_from_slice(b"Files sync?");
    file.write_all_at(&page.0, 0)?;
    file.sync_all()?;
    file.read_exact_at(&mut page.0, 0)?;
    if &page.0[..11] != b"Files sync!" {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(())
}

// A plain rename can make CIFS unlink a busy destination and retry.
fn publish(src: &Path, dst: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, src, CWD, dst, RenameFlags::NOREPLACE)?;
    Ok(())
}

fn absent(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

// Only a confirmed stage has a plan. The old sibling stays outside the
// disposable stage. If either identity is uncertain, keep the receipt.
pub(in crate::services) fn recover(
    parent: &File,
    name: &OsStr,
    ino: u64,
    bytes: &[u8],
) -> io::Result<()> {
    let base = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
    let dir = base.join(name);
    let (items, markers): (Vec<Pair>, [u64; 3]) = serde_json::from_slice(bytes)?;
    let handle = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(&dir)?;
    if handle.metadata()?.ino() != ino {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let stage = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
    let mut repaired = false;
    for (i, p) in items.iter().enumerate() {
        let new = stage.join(i.to_string());
        if absent(&new)? {
            // Already published, or subsequently moved by somebody else.
            continue;
        }
        let m = regular(&new)?;
        if m.ino() != p.new || m.len() != p.size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let dst = base.join(OsStr::from_bytes(&p.name));
        let old = base.join(OsStr::from_bytes(&p.backup));
        if absent(&old)? {
            if regular(&dst)?.ino() == p.old {
                std::fs::remove_file(new)?;
            }
        } else if regular(&old)?.ino() == p.old && absent(&dst)? {
            publish(&new, &dst)?;
            repaired = true;
        }
    }
    for (name, ino) in MARKERS.into_iter().zip(markers) {
        let path = stage.join(name);
        if !absent(&path)? && regular(&path)?.ino() == ino {
            std::fs::remove_file(path)?;
        }
    }
    if repaired && smb_share(&stage) {
        let file = marker(&stage, ".sync-after")?;
        let path = stage.join(".sync-after");
        let synced = confirm(&file);
        enzui_security::tempstage::remove_if_path_names_file(&path, &file)?;
        synced?;
    }
    if smb_share(&stage) {
        let parent = base.canonicalize()?;
        for p in &items {
            let dst = parent.join(OsStr::from_bytes(&p.name));
            let old = parent.join(OsStr::from_bytes(&p.backup));
            if !absent(&old)? && regular(&old)?.ino() == p.old && regular(&dst)?.ino() == p.new {
                displace_replaced(&old, &dst).map_err(io::Error::other)?;
            }
        }
    }
    if std::fs::read_dir(stage)?.next().is_some() {
        return Err(io::ErrorKind::DirectoryNotEmpty.into());
    }
    Ok(())
}

pub(crate) fn replace_batch(
    q: &ConflictQueue,
    choice: ConflictChoice,
    progress: &mut CopyProgress<'_>,
) -> VecDeque<ItemOutcome> {
    let mut done = VecDeque::new();
    if q.current.is_none() || q.clip_mode != ClipMode::Copy || choice != ConflictChoice::Replace {
        return done;
    }
    // Only the consecutive file decisions covered by this answer can run
    // ahead of the queue. The first unhandled item resumes ordinary copying.
    let all = q.apply_to_all || q.sticky.files == Some(choice);
    let mut pending = q
        .current
        .iter()
        .chain(
            q.remaining
                .iter()
                .take(if all { q.remaining.len() } else { 0 }),
        )
        .peekable();
    while let Some(&first) = pending.peek() {
        let mut group = replace_group(first, &mut pending, progress);
        if group.is_empty() {
            break;
        }
        let failed = group
            .back()
            .is_some_and(|item| matches!(item, ItemOutcome::Failed(_)));
        done.append(&mut group);
        if failed {
            break;
        }
    }
    done
}

fn replace_group<'a>(
    first: &'a Conflict,
    pending: &mut std::iter::Peekable<impl Iterator<Item = &'a Conflict>>,
    progress: &mut CopyProgress<'_>,
) -> VecDeque<ItemOutcome> {
    let mut done = VecDeque::new();
    let Some(parent) = first.dst.parent() else {
        return done;
    };
    if first.kind != ConflictKind::FileVsFile || progress.check().is_err() || !smb_share(parent) {
        return done;
    }
    let Ok(fs) = rustix::fs::statvfs(parent) else {
        return done;
    };
    let mut room = fs
        .f_bavail
        .saturating_mul(fs.f_frsize)
        .saturating_sub(1024 * 1024)
        .min(32 * 1024 * 1024);
    let mut items = Vec::new();
    let mut inputs = Vec::new();
    let mut names = std::collections::HashSet::new();
    while let Some(&c) = pending.peek() {
        if items.len() == 1024
            || c.kind != ConflictKind::FileVsFile
            || c.dst.parent() != Some(parent)
            || progress.check().is_err()
        {
            break;
        }
        let (Ok(src), Ok(old)) = (regular(&c.src), regular(&c.dst)) else {
            break;
        };
        if src.len() > SMALL_FILE || src.len() + 4096 > room || !names.insert(old.ino()) {
            break;
        }
        let Ok(backup) = marker_sibling(&c.dst, "files-app-backup") else {
            break;
        };
        let (Some(name), Some(backup)) = (c.dst.file_name(), backup.file_name()) else {
            break;
        };
        room -= src.len() + 4096;
        pending.next();
        inputs.push(c);
        items.push(Pair {
            name: name.as_bytes().to_vec(),
            backup: backup.as_bytes().to_vec(),
            old: old.ino(),
            new: 0,
            size: src.len(),
        });
    }
    if items.is_empty() {
        return done;
    }
    let Ok(mut stage) =
        marker_sibling(&first.dst, "files-app-stage.batch").and_then(CopyStage::create)
    else {
        return done;
    };
    let Some(dir) = stage.parent().map(Path::to_owned) else {
        return done;
    };
    let mut markers = [0; 3];
    let mut open_marker = |i: usize| -> io::Result<File> {
        let file = marker(&dir, MARKERS[i])?;
        markers[i] = stage.track(dir.join(MARKERS[i]), &file)?;
        Ok(file)
    };
    if open_marker(0).and_then(|f| confirm(&f)).is_err() {
        return done;
    }
    let mut prepare = || -> io::Result<(File, File)> { Ok((open_marker(1)?, open_marker(2)?)) };
    let (before, after) = match prepare() {
        Ok(files) => files,
        Err(e) => {
            done.push_back(ItemOutcome::Failed(transfer_error(e)));
            return done;
        }
    };
    let mut write = || -> io::Result<()> {
        for (i, (c, p)) in inputs.iter().zip(&mut items).enumerate() {
            progress.check()?;
            let new = dir.join(i.to_string());
            let file = new_copy_file(&new)?;
            p.new = stage.track(new.clone(), &file)?;
            copy_file_with_links(&c.src, &new, progress, None, true, Some(file))?;
            let m = regular(&new)?;
            if m.ino() != p.new || m.len() != p.size {
                return Err(io::ErrorKind::InvalidData.into());
            }
            (progress.entry_copied)();
        }
        confirm(&before)?;
        stage.verify_destination_parent(&first.dst)?;
        stage.protect(&serde_json::to_vec(&(&items, markers))?)
    };
    if let Err(e) = write() {
        if progress.check().is_ok() {
            done.push_back(ItemOutcome::Failed(transfer_error(e)));
        }
        return done;
    }
    let mut failed = None;
    let mut backups = Vec::new();
    for (i, (c, p)) in inputs.iter().zip(&items).enumerate() {
        if progress.check().is_err() {
            break;
        }
        let backup = parent.join(OsStr::from_bytes(&p.backup));
        let new = dir.join(i.to_string());
        let install = || -> io::Result<_> {
            stage.verify_destination_parent(&c.dst)?;
            let old = InodeIdent::of(&c.dst)?;
            let incoming = InodeIdent::of(&new)?;
            if old.ino != p.old || incoming.ino != p.new {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            publish(&c.dst, &backup)?;
            publish(&new, &c.dst)?;
            Ok((backup, old, incoming))
        };
        match install() {
            Ok(pair) => backups.push(pair),
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
        (progress.entry_copied)();
    }
    if let Err(e) = confirm(&after) {
        let error = transfer_error(e);
        done.extend(
            (0..(backups.len() + usize::from(failed.is_some())).max(1))
                .map(|_| ItemOutcome::Failed(error.clone())),
        );
        return done;
    }
    let reserve = crate::trash::replacement_slots(parent);
    let mut slots = VecDeque::new();
    for c in inputs.iter().take(backups.len()) {
        slots.push_back(reserve.as_ref().and_then(|reserve| {
            use std::io::Write;
            let (path, mut file, bytes, files) = reserve(&c.dst)?;
            file.write_all(&bytes).ok()?;
            close_output(file).ok()?;
            Some((path, bytes, files))
        }));
    }
    let grouped = slots.iter().any(Option::is_some);
    for (c, (backup, old, incoming)) in inputs.iter().zip(backups) {
        let slot = slots.pop_front().flatten();
        let record = || {
            let mismatch = || transfer_error(io::ErrorKind::InvalidData.into());
            if InodeIdent::of(&backup).map_err(transfer_error)? != old {
                return Err(mismatch());
            }
            let displaced = if let Some((trashed_path, info_bytes, files)) = slot {
                use rustix::fs::{CWD, RenameFlags, renameat_with};
                let name = trashed_path.file_name().ok_or_else(mismatch)?;
                let info_path = crate::trashinfo_path_of(&trashed_path);
                // Empty Trash may have removed the reservation while other entries were prepared.
                let ready = crate::trash::capture_admitted_metadata_twin(&info_path)
                    .is_ok_and(|(_, bytes)| bytes == info_bytes)
                    && files
                        .entry_identity(name)
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
                if !ready
                    || renameat_with(CWD, &backup, &files, name, RenameFlags::NOREPLACE).is_err()
                {
                    if InodeIdent::of(&backup).map_err(transfer_error)? != old {
                        return Err(mismatch());
                    }
                    let _ = crate::trash::retire_metadata_twin(&info_path, &info_bytes);
                    Displaced::Kept {
                        at: backup,
                        inode: old,
                    }
                } else {
                    let trashed_inode = InodeIdent::of(&trashed_path).map_err(transfer_error)?;
                    Displaced::Trashed {
                        trashed_path,
                        info_path,
                        trashed_inode,
                        info_bytes,
                    }
                }
            } else {
                displace_replaced(&backup, &c.dst)?.ok_or_else(mismatch)?
            };
            let actual = match &displaced {
                Displaced::Kept { inode, .. } => inode,
                Displaced::Trashed { trashed_inode, .. } => trashed_inode,
            };
            if *actual != old {
                return Err(mismatch());
            }
            Ok(Box::new(crate::conflict::ReplaceRecord {
                incoming,
                displaced,
            }))
        };
        done.push_back(match record() {
            Ok(r) => ItemOutcome::Replaced(Some(r)),
            Err(e) => ItemOutcome::Failed(e),
        });
    }
    if grouped && let Err(e) = confirm(&after) {
        let error = transfer_error(e);
        for item in &mut done {
            *item = ItemOutcome::Failed(error.clone());
        }
        return done;
    }
    if let Some(e) = failed {
        done.push_back(ItemOutcome::Failed(transfer_error(e)));
    } else {
        stage.release(done.len());
    }
    done
}

#[cfg(test)]
#[test]
fn recover_only_a_missing_replacement() {
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join(".files-app-stage.batch.test");
    fs::create_dir(&dir).unwrap();
    let parent = File::open(temp.path()).unwrap();
    let old = temp.path().join(".files-app-backup.test");
    let dst = temp.path().join("document");
    let new = dir.join("0");
    fs::write(&old, b"original").unwrap();
    fs::write(&new, b"confirmed").unwrap();
    fs::write(dir.join("foreign"), b"keep").unwrap();
    let plan = serde_json::to_vec(&(
        [Pair {
            name: b"document".to_vec(),
            backup: b".files-app-backup.test".to_vec(),
            old: regular(&old).unwrap().ino(),
            new: regular(&new).unwrap().ino(),
            size: 9,
        }],
        [0; 3],
    ))
    .unwrap();
    let restore = || {
        recover(
            &parent,
            dir.file_name().unwrap(),
            dir.metadata().unwrap().ino(),
            &plan,
        )
    };
    fs::write(&dst, b"other").unwrap();
    assert!(restore().is_err());
    assert_eq!(fs::read(&dst).unwrap(), b"other");
    fs::remove_file(&dst).unwrap();
    assert!(restore().is_err());
    assert_eq!(fs::read(dir.join("foreign")).unwrap(), b"keep");
    fs::remove_file(dir.join("foreign")).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), b"confirmed");
    fs::remove_file(&dst).unwrap();
    restore().unwrap();
    assert!(!dst.exists());

    assert_eq!(fs::read(old).unwrap(), b"original");
}
