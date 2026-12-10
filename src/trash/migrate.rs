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
// copied by the descriptor-bound move; folders and symlinks are copied under a
// hidden staging name in the shared `files/` and renamed into place, so an
// interrupted copy never appears as a Trash item. One instance migrates at a
// time under a lock on the private Trash, and it first removes a stage that an
// interrupted run left; that copy's source is still in the private Trash.

use std::io::{Read, Seek, Write};
use std::path::Path;

use crate::private_data::TrashRootAuthority;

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
    names
        .into_iter()
        .take(super::MAX_CANDIDATES_SCANNED)
        .filter(|stat| migrate_one(&private, private_trash, home_trash, home, &stat.name))
        .count()
}

const STAGE_NAME: &str = ".files-migrating";

fn migrate_one(
    private: &TrashRootAuthority,
    private_trash: &Path,
    home_trash: &Path,
    home: &TrashRootAuthority,
    stem: &std::ffi::OsStr,
) -> bool {
    let Some(stem_str) = stem.to_str() else {
        return false;
    };
    let info_name = std::ffi::OsString::from(format!("{stem_str}.trashinfo"));
    let Some(body) = read_valid_trashinfo(private, &info_name) else {
        return false;
    };
    let files_root = home.files_root();
    let info_root = home.info_root();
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
    let source = private_trash.join("files").join(stem);
    let moved =
        match super::move_payload_descriptor_bound(&files_root, &source, &unique, private_trash) {
            Ok(()) => Ok(()),
            Err(super::PayloadMoveFailure::Terminal(_)) if !is_regular_file(&source) => {
                copy_into_place(&source, &home_trash.join("files"), &unique)
            }
            Err(super::PayloadMoveFailure::Terminal(_)) => Err(Custody::Source),
            Err(super::PayloadMoveFailure::CustodyPreserved { .. }) => Err(Custody::Both),
        };
    match moved {
        Ok(()) => {
            // A leftover source record has no payload, so listings skip it.
            let _ = private.info_root().unlink_entry(&info_name);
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

// Where the item's bytes are after a failed move.
enum Custody {
    Source,
    Both,
}

fn is_regular_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|md| md.is_file())
}

// Copies a folder or symlink to a hidden name in `files_dir`, renames it to
// `unique` without replacing, then removes the copied source entries it can.
fn copy_into_place(source: &Path, files_dir: &Path, unique: &str) -> Result<(), Custody> {
    let stage = files_dir.join(STAGE_NAME);
    let Ok(copied) = crate::services::copy_new_for_move(source, &stage) else {
        return Err(Custody::Source);
    };
    let placed = crate::services::rename_paths_no_replace(&stage, &files_dir.join(unique))
        .and_then(|()| std::fs::File::open(files_dir)?.sync_all());
    if placed.is_err() {
        if files_dir.join(unique).symlink_metadata().is_ok() && stage.symlink_metadata().is_err() {
            return Err(Custody::Both);
        }
        return match crate::services::remove_copied_stage(&stage) {
            Ok(()) => Err(Custody::Source),
            Err(_) => Err(Custody::Both),
        };
    }
    if copied.remove_from(source).is_err() {
        // A read-only folder keeps its entries until it is made writable.
        let _ = crate::services::make_dirs_writable(source);
        let _ = copied.remove_from(source);
    }
    // The placed copy is whole. Whatever source entries remain lose their
    // record with the caller's success, so they are never copied again.
    Ok(())
}

// The record's bytes when it is a regular file the Trash listing accepts with
// an absolute original path.
fn read_valid_trashinfo(
    private: &TrashRootAuthority,
    info_name: &std::ffi::OsStr,
) -> Option<Vec<u8>> {
    let mut file = private.info_root().open_entry_read(info_name).ok()?;
    let fields = super::listing::scan_open_trashinfo(&file, None, None).ok()?;
    if !fields.original_path.is_absolute() {
        return None;
    }
    file.seek(std::io::SeekFrom::Start(0)).ok()?;
    let mut body = Vec::new();
    file.take(super::listing::MAX_LISTED_TRASHINFO_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .ok()?;
    (body.len() <= super::listing::MAX_LISTED_TRASHINFO_BYTES).then_some(body)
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

        assert!(copy_into_place(&source.join("dir"), &files, "dir").is_ok());
        assert!(copy_into_place(&source.join("link"), &files, "link").is_ok());
        assert!(matches!(
            copy_into_place(&source.join("missing"), &files, "missing"),
            Err(Custody::Source)
        ));
        fs::create_dir(source.join("taken")).unwrap();
        assert!(matches!(
            copy_into_place(&source.join("taken"), &files, "taken"),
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

        assert!(copy_into_place(&source.join("ro"), &files, "ro").is_ok());

        assert_eq!(
            fs::read_to_string(files.join("ro/sub/inner")).unwrap(),
            "inner"
        );
        assert_eq!(
            fs::metadata(files.join("ro/sub")).unwrap().permissions().mode() & 0o777,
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
}
