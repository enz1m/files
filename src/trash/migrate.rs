// Moves items from a sandbox-private Trash into the shared home Trash.
//
// Each item keeps its `.trashinfo` bytes. Its name is reserved in the
// destination with `O_EXCL`, so an existing item there is never replaced and
// a colliding name gets a numeric suffix. The source metadata is removed only
// after the payload has moved, so an interrupted run leaves every item listed
// in one of the two Trash directories. Returns how many items moved.
//
// The sandbox mounts the app data directory separately from the home, so the
// rename fails with `EXDEV` even on one filesystem. Regular files are then
// copied by the descriptor-bound move; other items are copied under a hidden
// staging name in the shared `files/`, compared with their source and renamed
// into place, so an incomplete copy never appears as a Trash item. FIFOs and
// sockets are recreated; device nodes inside a folder stay in the private
// Trash. One instance migrates at a time under a lock on the private Trash,
// and it first removes a stage that an interrupted run left; that copy's
// source is still in the private Trash.
//
// A private Trash that refuses removal keeps its records, so an item whose
// record and contents already match a shared item is not copied again.

use std::collections::HashSet;
use std::io::{Read, Seek, Write};
use std::path::Path;

use crate::private_data::TrashRootAuthority;
use crate::services::CopiedSources;

pub(crate) fn migrate_private_trash(
    private_trash: &Path,
    home_trash: &Path,
    home: &TrashRootAuthority,
) -> usize {
    let Some(private) = super::try_admit_existing_trash_root(private_trash, true) else {
        return 0;
    };
    let Ok(lock) = std::fs::File::open(private_trash) else {
        return 0;
    };
    if rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_err() {
        return 0;
    }
    // A Trash item with this name has a record and is never removed.
    let stage = home_trash.join("files").join(STAGE_NAME);
    let stage_record = home_trash
        .join("info")
        .join(format!("{STAGE_NAME}.trashinfo"));
    if stage_record.symlink_metadata().is_err()
        && crate::services::remove_copied_stage(&stage).is_err()
    {
        return 0;
    }
    let Ok(names) = private.files_root().entry_names() else {
        return 0;
    };
    let mut claimed = HashSet::new();
    names
        .into_iter()
        .take(super::MAX_CANDIDATES_SCANNED)
        .filter(|stat| {
            let item = Item {
                private: &private,
                private_trash,
                home_trash,
                home,
            };
            item.migrate(&stat.name, &mut claimed)
        })
        .count()
}

const STAGE_NAME: &str = ".files-migrating";

struct Item<'a> {
    private: &'a TrashRootAuthority,
    private_trash: &'a Path,
    home_trash: &'a Path,
    home: &'a TrashRootAuthority,
}

impl Item<'_> {
    // `claimed` holds the shared items this run placed or matched, so two
    // identical private items never resolve to one shared item.
    fn migrate(&self, stem: &std::ffi::OsStr, claimed: &mut HashSet<String>) -> bool {
        let Some(stem_str) = stem.to_str() else {
            return false;
        };
        let info_name = std::ffi::OsString::from(format!("{stem_str}.trashinfo"));
        let Some(body) = read_valid_trashinfo(&self.private.info_root(), &info_name) else {
            return false;
        };
        let source = self.private_trash.join("files").join(stem);
        let shared_files = self.home_trash.join("files");
        if let Some((name, copied)) = self.placed_earlier(stem_str, &body, &source, claimed) {
            claimed.insert(name);
            return self.retire_source(&info_name, &copied, &source);
        }
        let files_root = self.home.files_root();
        let info_root = self.home.info_root();
        let Ok((unique, mut info_file)) = super::reserve_payload_and_info_names_descriptor_relative(
            &files_root,
            &info_root,
            stem_str,
        ) else {
            return false;
        };
        let new_info = format!("{unique}.trashinfo");
        if info_file
            .write_all(&body)
            .and_then(|()| info_file.sync_all())
            .is_err()
        {
            drop(info_file);
            let _ = info_root.unlink_entry(std::ffi::OsStr::new(&new_info));
            return false;
        }
        drop(info_file);
        claimed.insert(unique.clone());
        let moved = match super::move_payload_descriptor_bound(
            &files_root,
            &source,
            &unique,
            self.private_trash,
        ) {
            Ok(()) => Ok(CopiedSources::default()),
            Err(super::PayloadMoveFailure::Terminal(_)) if !is_regular_file(&source) => {
                copy_into_place(&source, &shared_files, &unique)
            }
            Err(super::PayloadMoveFailure::Terminal(_)) => Err(Custody::Source),
            // A published copy whose source refused removal, as in a read-only
            // private Trash, is whole once it matches the source.
            Err(super::PayloadMoveFailure::CustodyPreserved {
                custody: super::PublishCustody::Both,
                ..
            }) => same_contents(&source, &shared_files.join(&unique)).ok_or(Custody::Both),
            Err(super::PayloadMoveFailure::CustodyPreserved { .. }) => Err(Custody::Both),
        };
        match moved {
            Ok(copied) => {
                self.retire_source(&info_name, &copied, &source);
                true
            }
            Err(Custody::Source) => {
                let _ = info_root.unlink_entry(std::ffi::OsStr::new(&new_info));
                false
            }
            // Bytes may exist on both sides; keep both records.
            Err(Custody::Both) => false,
        }
    }

    // Drops the private record of an item whose shared copy is whole, then
    // the copied source entries. A source whose record stays is left
    // unchanged, so it still matches its shared copy on the next run.
    fn retire_source(
        &self,
        info_name: &std::ffi::OsStr,
        copied: &CopiedSources,
        source: &Path,
    ) -> bool {
        if self.private.info_root().unlink_entry(info_name).is_err() {
            return false;
        }
        remove_copied(copied, source);
        true
    }

    // A shared item named after `stem` whose record has exactly `body` and
    // whose contents match `source`, with the source entries compared.
    fn placed_earlier(
        &self,
        stem: &str,
        body: &[u8],
        source: &Path,
        claimed: &HashSet<String>,
    ) -> Option<(String, CopiedSources)> {
        let info_root = self.home.info_root();
        let names = info_root.entry_names().ok()?;
        names
            .into_iter()
            .take(super::MAX_CANDIDATES_SCANNED)
            .find_map(|stat| {
                let item = stat.name.to_str()?.strip_suffix(".trashinfo")?;
                if !names_variant_of(item, stem) || claimed.contains(item) {
                    return None;
                }
                let file = info_root.open_entry_read(&stat.name).ok()?;
                if read_bounded(file)? != body {
                    return None;
                }
                let copied = same_contents(source, &self.home_trash.join("files").join(item))?;
                Some((item.to_owned(), copied))
            })
    }
}

// Whether `item` is `stem` or `stem` with the numeric suffix a collision adds.
fn names_variant_of(item: &str, stem: &str) -> bool {
    match item.strip_prefix(stem) {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix('.')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

// Where the item's bytes are after a failed move.
enum Custody {
    Source,
    Both,
}

fn is_regular_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|md| md.is_file())
}

// Copies a non-regular item to a hidden name in `files_dir`, compares the copy
// with the source and renames it to `unique` without replacing. Returns the
// copied source entries.
fn copy_into_place(
    source: &Path,
    files_dir: &Path,
    unique: &str,
) -> Result<CopiedSources, Custody> {
    let stage = files_dir.join(STAGE_NAME);
    let Ok((copied, skipped)) = crate::services::copy_new_keeping_special_files(source, &stage)
    else {
        return Err(Custody::Source);
    };
    let placed = if same_contents(source, &stage).is_some() {
        crate::services::rename_paths_no_replace(&stage, &files_dir.join(unique))
            .and_then(|()| std::fs::File::open(files_dir)?.sync_all())
    } else {
        Err(std::io::Error::other("copy differs from its source"))
    };
    if placed.is_err() {
        if files_dir.join(unique).symlink_metadata().is_ok() && stage.symlink_metadata().is_err() {
            return Err(Custody::Both);
        }
        return match crate::services::remove_copied_stage(&stage) {
            Ok(()) => Err(Custody::Source),
            Err(_) => Err(Custody::Both),
        };
    }
    for device in skipped {
        eprintln!(
            "enzim-files: device node {} stays in the old Trash",
            device.display()
        );
    }
    Ok(copied)
}

fn remove_copied(copied: &CopiedSources, source: &Path) {
    if copied.remove_from(source).is_err() {
        // A read-only folder keeps its entries until it is made writable.
        let _ = crate::services::make_dirs_writable(source);
        let _ = copied.remove_from(source);
    }
}

// The source entries, children before their folder, when `copy` holds the
// same tree as `source`: kinds, names, file bytes and link targets. Device
// nodes in a source folder are expected to be missing from the copy.
fn same_contents(source: &Path, copy: &Path) -> Option<CopiedSources> {
    let mut entries = CopiedSources::default();
    same_tree(source, copy, &mut entries)
        .ok()?
        .then_some(entries)
}

fn same_tree(source: &Path, copy: &Path, entries: &mut CopiedSources) -> std::io::Result<bool> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let src = source.symlink_metadata()?;
    let dst = copy.symlink_metadata()?;
    // One entry reached by two names is not a copy.
    if src.file_type() != dst.file_type() || (src.dev(), src.ino()) == (dst.dev(), dst.ino()) {
        return Ok(false);
    }
    let same = if src.is_dir() {
        let mut expected = std::fs::read_dir(copy)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<HashSet<_>>>()?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_block_device() || kind.is_char_device() {
                continue;
            }
            if !expected.remove(&entry.file_name())
                || !same_tree(&entry.path(), &copy.join(entry.file_name()), entries)?
            {
                return Ok(false);
            }
        }
        expected.is_empty()
    } else if src.is_symlink() {
        std::fs::read_link(source)? == std::fs::read_link(copy)?
    } else if src.is_file() {
        src.len() == dst.len() && same_bytes(source, copy)?
    } else {
        true
    };
    if same {
        entries.record(source, &src);
    }
    Ok(same)
}

fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::OpenOptionsExt;
    let open = |path: &Path| {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    };
    let (mut a, mut b) = (open(a)?, open(b)?);
    let (mut left, mut right) = (vec![0_u8; 64 * 1024], vec![0_u8; 64 * 1024]);
    loop {
        let n = a.read(&mut left)?;
        if n == 0 {
            return Ok(b.read(&mut right[..1])? == 0);
        }
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

fn read_bounded(file: std::fs::File) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    file.take(super::listing::MAX_LISTED_TRASHINFO_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .ok()?;
    (body.len() <= super::listing::MAX_LISTED_TRASHINFO_BYTES).then_some(body)
}

// The record's bytes when it is a regular file the Trash listing accepts with
// an absolute original path.
fn read_valid_trashinfo(
    info_root: &enzui_security::secure_dir::SecureRoot,
    info_name: &std::ffi::OsStr,
) -> Option<Vec<u8>> {
    let mut file = info_root.open_entry_read(info_name).ok()?;
    let fields = super::listing::scan_open_trashinfo(&file, None, None).ok()?;
    if !fields.original_path.is_absolute() {
        return None;
    }
    file.seek(std::io::SeekFrom::Start(0)).ok()?;
    read_bounded(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use enzui_test_support::test_scratch::ScratchDir;
    use std::fs;

    fn seed(trash: &Path, name: &str, original: &str, contents: &str) {
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::create_dir_all(trash.join("info")).unwrap();
        fs::write(trash.join("files").join(name), contents).unwrap();
        fs::write(
            trash.join("info").join(format!("{name}.trashinfo")),
            format!("[Trash Info]\nPath={original}\nDeletionDate=2024-01-02T03:04:05\n"),
        )
        .unwrap();
    }

    fn place(source: &Path, files: &Path, unique: &str) -> Result<(), Custody> {
        copy_into_place(source, files, unique).map(|copied| remove_copied(&copied, source))
    }

    fn home_authority(trash: &Path) -> TrashRootAuthority {
        super::super::try_admit_trash_root(trash, true).unwrap()
    }

    #[test]
    fn items_move_with_their_records_and_collisions_get_new_names() {
        let scratch = ScratchDir::new("trash-migrate");
        let private = scratch.path().join("app/data/Trash");
        let shared = scratch.path().join("share/Trash");
        seed(&private, "a.txt", "/home/u/a.txt", "private a");
        seed(&private, "b.txt", "/home/u/b.txt", "private b");
        fs::create_dir_all(private.join("files/dir")).unwrap();
        fs::write(private.join("files/dir/inner"), "inner").unwrap();
        fs::write(
            private.join("info/dir.trashinfo"),
            "[Trash Info]\nPath=/home/u/dir\nDeletionDate=2024-01-02T03:04:05\n",
        )
        .unwrap();
        seed(&shared, "a.txt", "/home/u/other/a.txt", "shared a");

        let moved = migrate_private_trash(&private, &shared, &home_authority(&shared));

        assert_eq!(moved, 3);
        assert_eq!(
            fs::read_to_string(shared.join("files/a.txt")).unwrap(),
            "shared a"
        );
        assert_eq!(
            fs::read_to_string(shared.join("files/a.txt.1")).unwrap(),
            "private a"
        );
        assert!(
            fs::read_to_string(shared.join("info/a.txt.1.trashinfo"))
                .unwrap()
                .contains("Path=/home/u/a.txt\n")
        );
        assert!(
            fs::read_to_string(shared.join("info/a.txt.trashinfo"))
                .unwrap()
                .contains("Path=/home/u/other/a.txt\n")
        );
        assert_eq!(
            fs::read_to_string(shared.join("files/dir/inner")).unwrap(),
            "inner"
        );
        assert!(shared.join("info/b.txt.trashinfo").is_file());
        assert_eq!(fs::read_dir(private.join("files")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(private.join("info")).unwrap().count(), 0);
    }

    #[test]
    fn items_without_a_valid_record_stay() {
        let scratch = ScratchDir::new("trash-migrate-orphan");
        let private = scratch.path().join("app/data/Trash");
        let shared = scratch.path().join("share/Trash");
        fs::create_dir_all(private.join("files")).unwrap();
        fs::create_dir_all(private.join("info")).unwrap();
        fs::write(private.join("files/orphan"), "x").unwrap();
        fs::write(private.join("files/bad"), "y").unwrap();
        fs::write(private.join("info/bad.trashinfo"), "[Trash Info]\n").unwrap();

        let moved = migrate_private_trash(&private, &shared, &home_authority(&shared));

        assert_eq!(moved, 0);
        assert!(private.join("files/orphan").is_file());
        assert!(private.join("info/bad.trashinfo").is_file());
        assert_eq!(fs::read_dir(shared.join("files")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(shared.join("info")).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_private_trash_is_a_no_op() {
        let scratch = ScratchDir::new("trash-migrate-none");
        let shared = scratch.path().join("share/Trash");
        let moved = migrate_private_trash(
            &scratch.path().join("absent/Trash"),
            &shared,
            &home_authority(&shared),
        );
        assert_eq!(moved, 0);
        assert!(!scratch.path().join("absent").exists());
    }

    // Inside the sandbox every move into the home Trash crosses a mount, so
    // folders and symlinks take the copy path.
    #[test]
    fn folders_and_symlinks_are_copied_into_place() {
        let scratch = ScratchDir::new("trash-migrate-copy");
        let source = scratch.path().join("private");
        let files = scratch.path().join("files");
        fs::create_dir_all(source.join("dir/sub")).unwrap();
        fs::write(source.join("dir/sub/inner"), "inner").unwrap();
        std::os::unix::fs::symlink("/elsewhere", source.join("link")).unwrap();
        fs::create_dir_all(&files).unwrap();
        fs::write(files.join("taken"), "kept").unwrap();

        assert!(place(&source.join("dir"), &files, "dir").is_ok());
        assert!(place(&source.join("link"), &files, "link").is_ok());
        assert!(matches!(
            place(&source.join("missing"), &files, "missing"),
            Err(Custody::Source)
        ));
        fs::create_dir(source.join("taken")).unwrap();
        assert!(matches!(
            place(&source.join("taken"), &files, "taken"),
            Err(Custody::Source)
        ));

        assert_eq!(
            fs::read_to_string(files.join("dir/sub/inner")).unwrap(),
            "inner"
        );
        assert_eq!(
            fs::read_link(files.join("link")).unwrap(),
            Path::new("/elsewhere")
        );
        assert_eq!(fs::read_to_string(files.join("taken")).unwrap(), "kept");
        assert!(source.join("taken").is_dir());
        assert!(!source.join("dir").exists());
        assert!(source.join("link").symlink_metadata().is_err());
        let mut names: Vec<_> = fs::read_dir(&files)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["dir", "link", "taken"]);
    }

    // Each launch retries what is left with a record, so a source that cannot
    // be removed must not be copied again.
    #[test]
    fn a_read_only_folder_is_placed_once() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("trash-migrate-readonly");
        let source = scratch.path().join("private");
        let files = scratch.path().join("files");
        fs::create_dir_all(source.join("ro/sub")).unwrap();
        fs::write(source.join("ro/sub/inner"), "inner").unwrap();
        fs::set_permissions(source.join("ro/sub"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(source.join("ro"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::create_dir_all(&files).unwrap();

        assert!(place(&source.join("ro"), &files, "ro").is_ok());

        assert_eq!(
            fs::read_to_string(files.join("ro/sub/inner")).unwrap(),
            "inner"
        );
        assert_eq!(
            fs::metadata(files.join("ro/sub"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o555
        );
        assert!(source.join("ro").symlink_metadata().is_err());
        crate::services::remove_copied_stage(&files.join("ro")).unwrap();
    }

    #[test]
    fn a_stage_left_by_an_interrupted_run_is_replaced() {
        let scratch = ScratchDir::new("trash-migrate-stale");
        let private = scratch.path().join("app/data/Trash");
        let shared = scratch.path().join("share/Trash");
        seed(&private, "a.txt", "/home/u/a.txt", "private a");
        let authority = home_authority(&shared);
        fs::create_dir_all(shared.join("files").join(STAGE_NAME).join("partial")).unwrap();

        assert_eq!(migrate_private_trash(&private, &shared, &authority), 1);
        assert!(!shared.join("files").join(STAGE_NAME).exists());

        // A real Trash item that happens to have the stage name stays.
        seed(&private, "b.txt", "/home/u/b.txt", "private b");
        seed(&shared, STAGE_NAME, "/home/u/.files-migrating", "trashed");
        assert_eq!(migrate_private_trash(&private, &shared, &authority), 1);
        assert_eq!(
            fs::read_to_string(shared.join("files").join(STAGE_NAME)).unwrap(),
            "trashed"
        );
    }

    #[test]
    fn a_second_instance_leaves_migration_to_the_lock_holder() {
        let scratch = ScratchDir::new("trash-migrate-lock");
        let private = scratch.path().join("app/data/Trash");
        let shared = scratch.path().join("share/Trash");
        seed(&private, "a.txt", "/home/u/a.txt", "private a");
        let held = fs::File::open(&private).unwrap();
        rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();

        assert_eq!(
            migrate_private_trash(&private, &shared, &home_authority(&shared)),
            0
        );
        assert!(private.join("files/a.txt").is_file());
    }

    #[test]
    fn fifos_and_sockets_in_a_folder_are_recreated() {
        use std::os::unix::fs::FileTypeExt;
        let scratch = ScratchDir::new("trash-migrate-special");
        let source = scratch.path().join("private");
        let files = scratch.path().join("files");
        fs::create_dir_all(source.join("dir")).unwrap();
        fs::create_dir_all(&files).unwrap();
        fs::write(source.join("dir/data"), "data").unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            source.join("dir/pipe"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o640),
            0,
        )
        .unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            source.join("dir/sock"),
            rustix::fs::FileType::Socket,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            source.join("pipe"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();

        assert!(place(&source.join("dir"), &files, "dir").is_ok());
        assert!(place(&source.join("pipe"), &files, "pipe").is_ok());

        assert_eq!(fs::read_to_string(files.join("dir/data")).unwrap(), "data");
        assert!(
            fs::symlink_metadata(files.join("dir/pipe"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
        assert!(
            fs::symlink_metadata(files.join("dir/sock"))
                .unwrap()
                .file_type()
                .is_socket()
        );
        assert!(
            fs::symlink_metadata(files.join("pipe"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
        assert!(source.join("dir").symlink_metadata().is_err());
        assert!(source.join("pipe").symlink_metadata().is_err());
        assert!(!files.join(STAGE_NAME).exists());
    }

    fn seed_dir(trash: &Path, name: &str, original: &str, inner: &str) {
        fs::create_dir_all(trash.join("files").join(name)).unwrap();
        fs::create_dir_all(trash.join("info")).unwrap();
        fs::write(trash.join("files").join(name).join("inner"), inner).unwrap();
        fs::write(
            trash.join("info").join(format!("{name}.trashinfo")),
            format!("[Trash Info]\nPath={original}\nDeletionDate=2024-01-02T03:04:05\n"),
        )
        .unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    // A private record that could not be removed after its item was placed
    // must not produce another copy.
    #[test]
    fn an_item_already_in_the_shared_trash_is_not_copied_again() {
        let scratch = ScratchDir::new("trash-migrate-placed");
        let private = scratch.path().join("app/data/Trash");
        let shared = scratch.path().join("share/Trash");
        seed_dir(&private, "ro", "/home/u/ro", "same");
        seed_dir(&shared, "ro", "/home/u/ro", "same");
        seed_dir(&private, "changed", "/home/u/changed", "new");
        seed_dir(&shared, "changed", "/home/u/changed", "old");

        let moved = migrate_private_trash(&private, &shared, &home_authority(&shared));

        assert_eq!(moved, 2);
        assert_eq!(names(&shared.join("files")), ["changed", "changed.1", "ro"]);
        assert_eq!(
            fs::read_to_string(shared.join("files/changed.1/inner")).unwrap(),
            "new"
        );
        assert_eq!(names(&private.join("files")), Vec::<String>::new());
        assert_eq!(names(&private.join("info")), Vec::<String>::new());
    }

    #[test]
    fn identical_private_items_each_get_a_shared_item() {
        let scratch = ScratchDir::new("trash-migrate-twins");
        let private = scratch.path().join("app/data/Trash");
        let shared = scratch.path().join("share/Trash");
        seed(&shared, "a", "/home/u/other/a", "unrelated");
        seed(&private, "a", "/home/u/a", "twin");
        seed(&private, "a.1", "/home/u/a", "twin");

        let moved = migrate_private_trash(&private, &shared, &home_authority(&shared));

        assert_eq!(moved, 2);
        let files = shared.join("files");
        let items = names(&files);
        // Directory iteration order determines which twin reserves a.1 first.
        assert!(items == ["a", "a.1", "a.1.1"] || items == ["a", "a.1", "a.2"]);
        assert_eq!(fs::read_to_string(files.join("a")).unwrap(), "unrelated");
        for name in &items[1..] {
            assert_eq!(fs::read_to_string(files.join(name)).unwrap(), "twin");
            assert!(shared.join(format!("info/{name}.trashinfo")).is_file());
        }
    }

    #[test]
    fn names_variant_of_accepts_only_collision_suffixes() {
        assert!(names_variant_of("a.txt", "a.txt"));
        assert!(names_variant_of("a.txt.12", "a.txt"));
        assert!(!names_variant_of("a.txt.", "a.txt"));
        assert!(!names_variant_of("a.txt.bak", "a.txt"));
        assert!(!names_variant_of("a.txt2", "a.txt"));
    }

    // Runs in a user and mount namespace so the private Trash sits on its own
    // tmpfs, which makes every move cross a mount as in the sandbox and lets
    // the private Trash be remounted read-only.
    #[test]
    fn a_private_trash_on_another_filesystem_migrates_once() {
        const INNER_ENV: &str = "FILES_TEST_MIGRATE_CROSS_INNER";
        let Some(mount) = std::env::var_os(INNER_ENV) else {
            let scratch = tempfile::tempdir().expect("tempdir");
            let mount = scratch.path().join("m");
            fs::create_dir_all(&mount).expect("mount dir");
            let script = r#"
                set -euo pipefail
                mount -t tmpfs -o size=16m tmpfs "$1"
                export FILES_TEST_MIGRATE_CROSS_INNER="$1"
                exec "$2" --exact trash::migrate::tests::a_private_trash_on_another_filesystem_migrates_once --nocapture
            "#;
            let output = std::process::Command::new("unshare")
                .args([
                    "--user",
                    "--map-root-user",
                    "--mount",
                    "bash",
                    "-c",
                    script,
                    "_",
                ])
                .arg(&mount)
                .arg(std::env::current_exe().expect("test binary"))
                .output()
                .expect("spawn unshare");
            assert!(
                output.status.success(),
                "cross-filesystem migration failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        let mount = std::path::PathBuf::from(mount);
        let scratch = ScratchDir::new("trash-migrate-cross");
        let shared = scratch.path().join("share/Trash");
        let authority = home_authority(&shared);
        let private = mount.join("Trash");
        let fifo = |path: &Path| {
            rustix::fs::mknodat(
                rustix::fs::CWD,
                path,
                rustix::fs::FileType::Fifo,
                rustix::fs::Mode::from_raw_mode(0o600),
                0,
            )
            .unwrap();
        };
        seed(&private, "a.txt", "/home/u/a.txt", "private a");
        seed_dir(&private, "special", "/home/u/special", "data");
        fifo(&private.join("files/special/pipe"));
        rustix::fs::mknodat(
            rustix::fs::CWD,
            private.join("files/special/sock"),
            rustix::fs::FileType::Socket,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();

        assert_eq!(migrate_private_trash(&private, &shared, &authority), 2);
        assert_eq!(
            fs::read_to_string(shared.join("files/a.txt")).unwrap(),
            "private a"
        );
        let copied = shared.join("files/special");
        assert!(
            fs::symlink_metadata(copied.join("pipe"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
        assert!(
            fs::symlink_metadata(copied.join("sock"))
                .unwrap()
                .file_type()
                .is_socket()
        );
        assert_eq!(names(&private.join("files")), Vec::<String>::new());
        assert_eq!(names(&private.join("info")), Vec::<String>::new());

        let fixed = mount.join("Fixed");
        seed_dir(&fixed, "kept", "/home/u/kept", "kept");
        let bound = std::process::Command::new("sh")
            .arg("-c")
            .arg(r#"mount --bind "$1" "$1" && mount -o remount,bind,ro "$1""#)
            .arg("_")
            .arg(fixed.join("info"))
            .status()
            .unwrap();
        assert!(bound.success(), "bind the private records read-only");
        let runs: Vec<_> = (0..3)
            .map(|_| migrate_private_trash(&fixed, &shared, &authority))
            .collect();
        assert_eq!(runs, [1, 0, 0]);
        assert_eq!(
            fs::read_to_string(fixed.join("files/kept/inner")).unwrap(),
            "kept"
        );
        assert_eq!(
            fs::read_to_string(shared.join("files/kept/inner")).unwrap(),
            "kept"
        );

        seed(&private, "b.txt", "/home/u/b.txt", "private b");
        seed_dir(&private, "ro", "/home/u/ro", "inner");
        fs::set_permissions(private.join("files/ro"), fs::Permissions::from_mode(0o555)).unwrap();
        seed_dir(&private, "withfifo", "/home/u/withfifo", "data");
        fifo(&private.join("files/withfifo/pipe"));
        let remounted = std::process::Command::new("mount")
            .args(["-o", "remount,bind,ro"])
            .arg(&mount)
            .status()
            .unwrap();
        assert!(remounted.success(), "remount read-only");

        let runs: Vec<_> = (0..3)
            .map(|_| migrate_private_trash(&private, &shared, &authority))
            .collect();

        assert_eq!(runs, [3, 0, 0]);
        assert_eq!(
            names(&shared.join("files")),
            ["a.txt", "b.txt", "kept", "ro", "special", "withfifo"]
        );
        assert_eq!(names(&shared.join("info")).len(), 6);
        assert!(
            fs::symlink_metadata(shared.join("files/withfifo/pipe"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
        assert_eq!(names(&private.join("files")), ["b.txt", "ro", "withfifo"]);
        crate::services::remove_copied_stage(&shared.join("files/ro")).unwrap();
    }
}
