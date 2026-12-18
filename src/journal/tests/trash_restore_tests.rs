// Trash restore: missing parents, dangling links, source swaps, and
// rollback blocked at the trash.

use super::*;

#[test]
fn trash_restore_source_swap_after_precheck_rolls_back_with_identity_changed() {
    let scratch = ScratchDir::new("journal-trash-toctou-rollback");
    let dir = scratch.path();
    let (origin, trashed_path, info_path, seeded_info_bytes) = seed_trash_for_toctou(dir, b"real");

    let mut journal = OpJournal::new();
    let trashed_inode = InodeIdent::of(&trashed_path).unwrap();
    let _ = journal
        .record(
            OpRecord::Trash {
                origin: origin.clone(),
                trashed_path: trashed_path.clone(),
                info_path: info_path.clone(),
                trashed_inode,
                info_inode: InodeIdent::of(&info_path)
                    .unwrap_or_else(|_| InodeIdent::synthetic(0, 0)),
                info_bytes: seeded_info_bytes.clone(),
            },
            now_ms(),
        )
        .expect("admit trash");

    let entry = journal.take_undo_target().unwrap();
    let inverse = compute_inverse(&entry);
    // Substitute the trash payload between precheck and the actual
    // `restore_without_replacing` call.
    let hooks = InverseHooks {
        after_precheck: swap_at,
        ..InverseHooks::PRODUCTION
    };
    let result = dispatch_inverse(&inverse, hooks);
    match &result {
        InverseResult::Conflict(InverseConflict::IdentityChanged {
            path,
            expected,
            actual,
        }) => {
            assert_eq!(path, &trashed_path, "rolled back to the trash location");
            assert_eq!(expected.kind, FileKind::Regular);
            let a = actual.as_ref().expect("actual identity");
            assert_ne!(a.ino, expected.ino, "impostor has a different inode");
        }
        other => panic!("expected IdentityChanged, got {other:?}"),
    }
    journal.undo_return(entry);
    assert_eq!(journal.undo_len(), 1);
    // Rollback keeps the recorded bytes and metadata twin while returning the impostor to trash.
    assert!(!origin.exists());
    assert!(trashed_path.exists(), "impostor rolled back to trash");
    let backup = trashed_path.with_extension("orig-bak");
    assert!(backup.exists());
    assert_eq!(fs::read(&backup).unwrap(), b"real");
    assert!(
        info_path.exists(),
        "metadata twin preserved through the rollback"
    );
    assert_eq!(
        fs::read(&info_path).unwrap(),
        seeded_info_bytes,
        "metadata twin byte-for-byte preserved (a delayed-unlink regression reds this)"
    );
}

#[test]
fn cross_device_trash_undo_and_restore_handle_files_and_directories() {
    const INNER_ENV: &str = "FILES_TEST_CROSS_UNDO_INNER";
    if std::env::var_os(INNER_ENV).is_none() {
        let scratch = tempfile::tempdir().expect("tempdir");
        let mount_dir = scratch.path().join("mount");
        let home_data = scratch.path().join("home-data");
        fs::create_dir_all(&mount_dir).expect("create mount dir");
        fs::create_dir_all(&home_data).expect("create home_data");
        let exe = std::env::current_exe().expect("test binary path");
        let script = r#"
            set -euo pipefail
            mount -t tmpfs -o size=16m tmpfs "$1"
            export FILES_TEST_CROSS_UNDO_INNER=1
            export FILES_TEST_CROSS_MOUNT="$1"
            export FILES_TEST_CROSS_HOME="$2"
            exec "$3" --exact journal::tests::trash_restore_tests::cross_device_trash_undo_and_restore_handle_files_and_directories --nocapture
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
            .arg(&mount_dir)
            .arg(&home_data)
            .arg(&exe)
            .output()
            .expect("spawn unshare mount namespace");
        assert!(
            output.status.success(),
            "cross-device undo test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
    use std::time::{Duration, UNIX_EPOCH};

    let mount_dir = PathBuf::from(std::env::var_os("FILES_TEST_CROSS_MOUNT").expect("mount dir"));
    let home_data = PathBuf::from(std::env::var_os("FILES_TEST_CROSS_HOME").expect("home dir"));
    let trash_root = home_data.join("Trash");
    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    for dir in [&trash_root, &files_dir, &info_dir] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dir)
            .expect("create trash dir");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }

    let origin = mount_dir.join("atomic.txt");
    let trashed = files_dir.join("atomic.txt");
    let info = info_dir.join("atomic.txt.trashinfo");
    let info_bytes = format!(
        "[Trash Info]\nPath={}\nDeletionDate=2025-01-02T03:04:05\n",
        origin.display()
    )
    .into_bytes();
    fs::write(&trashed, b"cross-device payload").expect("write trashed file");
    fs::write(&info, &info_bytes).expect("write info");
    let undo_file = InverseOp::RestoreFromTrash {
        trashed_path: trashed.clone(),
        info_path: info.clone(),
        origin: origin.clone(),
        expected_trashed_inode: InodeIdent::of(&trashed).expect("payload inode"),
        expected_info_bytes: info_bytes,
    };
    assert_eq!(
        apply_inverse(&undo_file),
        InverseResult::Applied,
        "cross-device regular file Undo must succeed"
    );
    assert_eq!(
        fs::read(&origin).expect("restored bytes"),
        b"cross-device payload",
        "restored bytes must match"
    );
    assert!(!trashed.exists(), "payload retired after cross-device Undo");
    assert!(!info.exists(), "info twin retired after cross-device Undo");

    let occ_origin = mount_dir.join("occupied.txt");
    fs::write(&occ_origin, b"keep occupant").expect("seed occupant");
    let occ_trashed = files_dir.join("occupied.txt");
    let occ_info = info_dir.join("occupied.txt.trashinfo");
    let occ_info_bytes = format!(
        "[Trash Info]\nPath={}\nDeletionDate=2025-01-02T03:04:06\n",
        occ_origin.display()
    )
    .into_bytes();
    fs::write(&occ_trashed, b"trashed version").expect("write trashed");
    fs::write(&occ_info, &occ_info_bytes).expect("write info");
    let undo_occ = InverseOp::RestoreFromTrash {
        trashed_path: occ_trashed.clone(),
        info_path: occ_info.clone(),
        origin: occ_origin.clone(),
        expected_trashed_inode: InodeIdent::of(&occ_trashed).expect("payload inode"),
        expected_info_bytes: occ_info_bytes,
    };
    assert_eq!(
        apply_inverse(&undo_occ),
        InverseResult::Conflict(InverseConflict::DestinationOccupied {
            to: occ_origin.clone()
        }),
        "occupied cross-device destination must be refused"
    );
    assert_eq!(
        fs::read(&occ_origin).expect("occupant intact"),
        b"keep occupant",
        "existing occupant must remain untouched"
    );
    assert!(
        occ_trashed.exists(),
        "trashed payload preserved on conflict"
    );
    assert!(occ_info.exists(), "info twin preserved on conflict");

    // Cross-device directory Undo preserves files, nested dirs, symlinks, modes, and mtimes.
    let dir_origin = mount_dir.join("folder");
    let dir_trashed = files_dir.join("folder");
    let dir_info = info_dir.join("folder.trashinfo");
    fs::create_dir(&dir_trashed).expect("create trashed folder");
    let nested_dir = dir_trashed.join("nested");
    fs::create_dir(&nested_dir).expect("create nested dir");
    let nested_file = nested_dir.join("data.txt");
    fs::write(&nested_file, b"cross-device tree bytes").expect("write nested file");
    fs::set_permissions(&nested_file, fs::Permissions::from_mode(0o640)).expect("chmod file");
    let fixed_mtime = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&nested_file)
        .expect("open nested file")
        .set_modified(fixed_mtime)
        .expect("set nested mtime");
    symlink("nested/data.txt", dir_trashed.join("link-to-data")).expect("create symlink");
    symlink("/nonexistent/target", dir_trashed.join("dangling")).expect("create dangling link");
    fs::set_permissions(&nested_dir, fs::Permissions::from_mode(0o500)).expect("chmod ro dir");
    let dir_info_bytes = format!(
        "[Trash Info]\nPath={}\nDeletionDate=2025-01-02T03:04:07\n",
        dir_origin.display()
    )
    .into_bytes();
    fs::write(&dir_info, &dir_info_bytes).expect("write dir info");
    let undo_dir = InverseOp::RestoreFromTrash {
        trashed_path: dir_trashed.clone(),
        info_path: dir_info.clone(),
        origin: dir_origin.clone(),
        expected_trashed_inode: InodeIdent::of(&dir_trashed).expect("dir inode"),
        expected_info_bytes: dir_info_bytes,
    };
    assert_eq!(
        apply_inverse(&undo_dir),
        InverseResult::Applied,
        "cross-device directory Undo must succeed"
    );
    let restored_file = dir_origin.join("nested/data.txt");
    assert_eq!(
        fs::read(&restored_file).expect("restored nested bytes"),
        b"cross-device tree bytes",
        "restored nested file bytes must match"
    );
    let restored_file_md = fs::symlink_metadata(&restored_file).expect("restored file metadata");
    assert_eq!(
        restored_file_md.permissions().mode() & 0o777,
        0o640,
        "restored file mode must be preserved"
    );
    assert_eq!(
        restored_file_md.mtime(),
        1_700_000_000,
        "restored file mtime must be preserved"
    );
    let restored_nested_md =
        fs::symlink_metadata(dir_origin.join("nested")).expect("restored subdir metadata");
    assert_eq!(
        restored_nested_md.permissions().mode() & 0o777,
        0o500,
        "restored read-only subdir mode must be preserved"
    );
    assert_eq!(
        fs::read_link(dir_origin.join("link-to-data")).expect("read restored symlink"),
        PathBuf::from("nested/data.txt"),
        "symlink target must be preserved without following"
    );
    assert_eq!(
        fs::read_link(dir_origin.join("dangling")).expect("read dangling symlink"),
        PathBuf::from("/nonexistent/target"),
        "dangling symlink must be preserved as a symlink"
    );
    assert!(
        !dir_trashed.exists(),
        "trashed directory retired after Undo"
    );
    assert!(!dir_info.exists(), "dir info twin retired after Undo");

    // Cross-device ordinary Restore handles directories and retires Trash.
    let ord_origin = mount_dir.join("restored-folder");
    let ord_trashed = files_dir.join("restored-folder");
    let ord_info = info_dir.join("restored-folder.trashinfo");
    fs::create_dir(&ord_trashed).expect("create ord trashed folder");
    fs::write(ord_trashed.join("hello.txt"), b"ordinary restore").expect("write hello");
    symlink("hello.txt", ord_trashed.join("alias")).expect("create alias symlink");
    fs::write(
        &ord_info,
        format!(
            "[Trash Info]\nPath={}\nDeletionDate=2025-01-02T03:04:08\n",
            ord_origin.display()
        ),
    )
    .expect("write ord info");
    let authority = crate::trash::try_admit_existing_trash_root(&trash_root, true);
    let ord_entry = crate::trash::TrashEntry {
        trashed_path: ord_trashed.clone(),
        info_path: ord_info.clone(),
        original_path: ord_origin.clone(),
        name: "restored-folder".to_owned(),
        deletion_date: "2025-01-02T03:04:08".to_owned(),
        retained_root: authority.clone(),
        mime: "inode/directory".to_owned(),
    };
    crate::trash::restore_without_replacing(&ord_entry)
        .expect("ordinary cross-device directory Restore must succeed");
    assert_eq!(
        fs::read(ord_origin.join("hello.txt")).expect("ord restored bytes"),
        b"ordinary restore",
        "ordinary restored directory file must match"
    );
    assert_eq!(
        fs::read_link(ord_origin.join("alias")).expect("ord restored symlink"),
        PathBuf::from("hello.txt"),
        "ordinary restored symlink must match"
    );
    assert!(!ord_trashed.exists(), "ord trashed directory retired");
    assert!(!ord_info.exists(), "ord info twin retired");

    // Cross-device directory Restore refuses an occupied destination and leaves no staging residue.
    let occ_dir_origin = mount_dir.join("occupied-dir");
    fs::create_dir(&occ_dir_origin).expect("seed occupied dir");
    fs::write(occ_dir_origin.join("keep.txt"), b"occupant").expect("seed occupant file");
    let occ_dir_trashed = files_dir.join("occupied-dir");
    let occ_dir_info = info_dir.join("occupied-dir.trashinfo");
    fs::create_dir(&occ_dir_trashed).expect("create trashed occ dir");
    fs::write(occ_dir_trashed.join("trashed.txt"), b"from trash").expect("write trashed file");
    fs::write(
        &occ_dir_info,
        format!(
            "[Trash Info]\nPath={}\nDeletionDate=2025-01-02T03:04:09\n",
            occ_dir_origin.display()
        ),
    )
    .expect("write occ dir info");
    let occ_dir_entry = crate::trash::TrashEntry {
        trashed_path: occ_dir_trashed.clone(),
        info_path: occ_dir_info.clone(),
        original_path: occ_dir_origin.clone(),
        name: "occupied-dir".to_owned(),
        deletion_date: "2025-01-02T03:04:09".to_owned(),
        retained_root: authority.clone(),
        mime: "inode/directory".to_owned(),
    };
    assert!(
        matches!(
            crate::trash::restore_without_replacing(&occ_dir_entry),
            Err(crate::trash::RestoreError::DestinationOccupied { .. })
        ),
        "occupied directory destination must be refused"
    );
    assert_eq!(
        fs::read(occ_dir_origin.join("keep.txt")).expect("occupant dir intact"),
        b"occupant",
        "occupied directory must stay untouched"
    );
    assert!(
        occ_dir_trashed.join("trashed.txt").exists(),
        "trashed directory must remain intact on conflict"
    );
    assert!(occ_dir_info.exists(), "trashed dir info must remain intact");

    // Unsupported special file inside a directory cleans up staging and leaves Trash untouched.
    let fifo_origin = mount_dir.join("with-fifo");
    let fifo_trashed = files_dir.join("with-fifo");
    let fifo_info = info_dir.join("with-fifo.trashinfo");
    fs::create_dir(&fifo_trashed).expect("create fifo dir");
    fs::write(fifo_trashed.join("regular.txt"), b"keep in trash").expect("write regular");
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        fifo_trashed.join("pipe"),
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .expect("create fifo");
    fs::write(
        &fifo_info,
        format!(
            "[Trash Info]\nPath={}\nDeletionDate=2025-01-02T03:04:10\n",
            fifo_origin.display()
        ),
    )
    .expect("write fifo info");
    let fifo_entry = crate::trash::TrashEntry {
        trashed_path: fifo_trashed.clone(),
        info_path: fifo_info.clone(),
        original_path: fifo_origin.clone(),
        name: "with-fifo".to_owned(),
        deletion_date: "2025-01-02T03:04:10".to_owned(),
        retained_root: authority,
        mime: "inode/directory".to_owned(),
    };
    assert!(
        matches!(
            crate::trash::restore_without_replacing(&fifo_entry),
            Err(crate::trash::RestoreError::CrossDeviceUnsupported)
        ),
        "special file inside cross-device directory must fail cleanly"
    );
    assert!(
        !fifo_origin.exists(),
        "failed cross-device directory restore must not publish destination"
    );
    assert!(
        fifo_trashed.join("regular.txt").exists() && fifo_info.exists(),
        "Trash payload and info must remain intact after staging failure"
    );
    let left_staging = fs::read_dir(&mount_dir)
        .expect("read mount dir")
        .filter_map(Result::ok)
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".enzui-restore-")
        });
    assert!(
        !left_staging,
        "failed directory restore must remove its staging directory"
    );

    let same_origin = home_data.join("same-dir");
    let same_trashed = files_dir.join("same-dir");
    let same_info = info_dir.join("same-dir.trashinfo");
    fs::create_dir(&same_trashed).expect("create same-dev folder");
    fs::write(same_trashed.join("inside.txt"), b"same-fs").expect("write inside");
    let same_info_bytes = format!(
        "[Trash Info]\nPath={}\nDeletionDate=2025-01-02T03:04:11\n",
        same_origin.display()
    )
    .into_bytes();
    fs::write(&same_info, &same_info_bytes).expect("write same info");
    let undo_same = InverseOp::RestoreFromTrash {
        trashed_path: same_trashed.clone(),
        info_path: same_info.clone(),
        origin: same_origin.clone(),
        expected_trashed_inode: InodeIdent::of(&same_trashed).expect("same dir inode"),
        expected_info_bytes: same_info_bytes,
    };
    assert_eq!(
        apply_inverse(&undo_same),
        InverseResult::Applied,
        "same-device directory Undo must succeed"
    );
    assert_eq!(
        fs::read(same_origin.join("inside.txt")).expect("restored inside"),
        b"same-fs",
        "same-device restored directory contents must match"
    );
    assert!(!same_trashed.exists(), "same-device trashed dir retired");
    assert!(!same_info.exists(), "same-device info twin retired");
}
