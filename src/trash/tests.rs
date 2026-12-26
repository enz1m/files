// Trash writes to `<trash>/files/NAME` with a `<trash>/info/NAME.trashinfo`
// whose `Path=` names the origin, for files and directories; collisions get
// `NAME.1`, and a read-only mount fails instead of falling back into `$HOME`.
//
// Every test stages a private `home_data_dir`, so nothing reaches the user's
// real `~/.local/share/Trash`.
use super::*;
use std::fs;
use std::time::SystemTime;

fn tmp(tag: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "files-app-1181-trash-{}-{}-{}",
        tag,
        std::process::id(),
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&base).unwrap();
    base
}

fn workspace(tag: &str) -> (PathBuf, PathBuf) {
    let root = tmp(tag);
    let home_data = root.join("data");
    fs::create_dir_all(&home_data).unwrap();
    (root, home_data)
}

#[test]
fn unusual_names_round_trip_through_the_listing() {
    use std::os::unix::ffi::OsStrExt;
    let (root, home_data) = workspace("unusual-names");
    for name in [
        std::ffi::OsStr::new("a\nb.txt"),
        std::ffi::OsStr::from_bytes(b"latin1-\xe9.txt"),
    ] {
        let src = root.join(name);
        fs::write(&src, b"x").unwrap();
        let expected = root.canonicalize().unwrap().join(name);
        move_to_trash_with(&src, &home_data).unwrap();
        let entries = list_trash(&home_data);
        assert!(
            entries.iter().any(|entry| entry.original_path == expected),
            "{expected:?} must survive the Path= round trip"
        );
    }
}

use enzui_core::tempstage as core_tempstage;
use enzui_security::durable as security_durable;

fn info_workspace(tag: &str) -> (PathBuf, PathBuf) {
    let (_root, home_data) = workspace(tag);
    let info_dir = home_data.join("Trash").join("info");
    fs::create_dir_all(&info_dir).expect("info dir seeded");
    fs::create_dir_all(home_data.join("Trash").join("files")).expect("files dir seeded");
    let info_path = info_dir.join("doc.txt.trashinfo");
    (home_data, info_path)
}

fn recorded_info_bytes(origin: &Path) -> Vec<u8> {
    format!(
        "[Trash Info]\nPath={}\nDeletionDate=2024-01-01T00:00:00\n",
        origin.display()
    )
    .into_bytes()
}

fn clear_all_faults() {
    core_tempstage::fault::clear();
    security_durable::fault::clear();
    publish_fault::clear();
    retire_fault::clear();
    scan_fault::clear();
}

struct FaultsGuard;
impl Drop for FaultsGuard {
    fn drop(&mut self) {
        clear_all_faults();
    }
}

#[test]
fn publish_metadata_twin_substitution_around_link_refuses_to_remove_foreign_bytes() {
    let _guard = FaultsGuard;
    let (_home_data, info_path) = info_workspace("publish-substitution");
    let bytes = recorded_info_bytes(Path::new("/tmp/origin/doc.txt"));
    let stolen_path = info_path.clone();

    // Substitute the linked name for a foreign inode after link,
    // before parent sync.
    publish_fault::arm_after_link(Box::new(move |_p: &Path| {
        let _ = fs::remove_file(&stolen_path);
        fs::write(&stolen_path, b"foreign-metadata").expect("plant substitute");
    }));

    let err =
        publish_metadata_twin(&info_path, &bytes).expect_err("substitution around link is refused");

    match err {
        PublishError::SubstitutedForeignTwin { .. } => {}
        other => panic!("expected SubstitutedForeignTwin, got {other:?}"),
    }
    assert_eq!(
        fs::read(&info_path).expect("foreign twin still readable"),
        b"foreign-metadata",
        "the substituted foreign bytes must never be removed"
    );
}

#[test]
fn list_trash_roots_admits_mount_local_entries_and_rejects_traversal() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let root = tempfile::tempdir().expect("tempdir");
    let home_data = root.path().join("home-data");
    fs::create_dir(&home_data).expect("home_data");
    let topdir = root.path().join("mount-top");
    let sub = topdir.join("docs");
    fs::create_dir_all(&sub).expect("docs dir");

    let uid = current_uid();
    let user_trash = topdir.join(format!(".Trash-{uid}"));
    for dir in [
        user_trash.clone(),
        user_trash.join("files"),
        user_trash.join("info"),
    ] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("create user trash dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    fs::write(user_trash.join("files/note.txt"), b"mount payload").expect("write payload");
    fs::write(
        user_trash.join("info/note.txt.trashinfo"),
        "[Trash Info]\nPath=docs/note.txt\nDeletionDate=2025-01-02T03:04:05\n",
    )
    .expect("write info");
    fs::write(user_trash.join("files/escape.txt"), b"bad").expect("write escape payload");
    fs::write(
        user_trash.join("info/escape.txt.trashinfo"),
        "[Trash Info]\nPath=../outside.txt\nDeletionDate=2025-01-02T03:04:06\n",
    )
    .expect("write escape info");

    let shared_parent = topdir.join(".Trash");
    fs::create_dir(&shared_parent).expect("create .Trash");
    fs::set_permissions(&shared_parent, fs::Permissions::from_mode(0o1777))
        .expect("chmod sticky .Trash");
    let shared_trash = shared_parent.join(uid.to_string());
    for dir in [
        shared_trash.clone(),
        shared_trash.join("files"),
        shared_trash.join("info"),
    ] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("create shared uid trash dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    fs::write(shared_trash.join("files/shared.txt"), b"shared payload").expect("write shared");
    fs::write(
        shared_trash.join("info/shared.txt.trashinfo"),
        "[Trash Info]\nPath=docs/shared.txt\nDeletionDate=2025-01-02T03:04:07\n",
    )
    .expect("write shared info");

    let home_auth = try_admit_trash_root(&home_data.join("Trash"), true).ok();
    let listing = list_trash_roots(&home_data, home_auth, std::slice::from_ref(&topdir));
    assert_eq!(
        listing.refused_metadata, 1,
        "parent-dir traversal Path= must be refused"
    );

    let note = listing
        .entries
        .iter()
        .find(|e| e.trashed_path == user_trash.join("files/note.txt"))
        .expect("mount-local .Trash-$uid entry listed");
    assert_eq!(
        note.original_path,
        sub.join("note.txt"),
        "relative Path= must resolve against mount topdir"
    );
    assert!(
        note.retained_root.is_some(),
        "mount-local entry must carry descriptor-bound authority"
    );
    restore_without_replacing(note).expect("restore from .Trash-$uid");
    assert_eq!(
        fs::read(sub.join("note.txt")).expect("restored note"),
        b"mount payload",
        "restored bytes must match"
    );
    assert!(
        !user_trash.join("info/note.txt.trashinfo").exists(),
        "info twin retired after restore"
    );

    let shared = listing
        .entries
        .iter()
        .find(|e| e.trashed_path == shared_trash.join("files/shared.txt"))
        .expect("mount-local .Trash/$uid entry listed");
    assert_eq!(
        shared.original_path,
        sub.join("shared.txt"),
        "shared trash relative Path= must resolve against mount topdir"
    );
    restore_without_replacing(shared).expect("restore from .Trash/$uid");
    assert_eq!(
        fs::read(sub.join("shared.txt")).expect("restored shared"),
        b"shared payload",
        "restored shared bytes must match"
    );
}

#[test]
fn mount_local_trash_end_to_end_uses_spec_dirs_admits_undo_and_lists() {
    const INNER_ENV: &str = "FILES_TEST_MOUNT_LOCAL_INNER";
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
            export FILES_TEST_MOUNT_LOCAL_INNER=1
            export FILES_TEST_MOUNT_DIR="$1"
            export FILES_TEST_HOME_DATA="$2"
            exec "$3" --exact trash::tests::mount_local_trash_end_to_end_uses_spec_dirs_admits_undo_and_lists --nocapture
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
            "mount-namespace test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    use std::os::unix::fs::PermissionsExt;
    let mount_dir = PathBuf::from(std::env::var_os("FILES_TEST_MOUNT_DIR").expect("mount dir"));
    let home_data = PathBuf::from(std::env::var_os("FILES_TEST_HOME_DATA").expect("home data"));
    let uid = current_uid();

    let sub = mount_dir.join("work");
    fs::create_dir_all(&sub).expect("create work dir");
    let file_origin = sub.join("mount.txt");
    fs::write(&file_origin, b"mount-local bytes").expect("write file");
    let uid_trash = mount_dir.join(format!(".Trash-{uid}"));
    assert_eq!(
        pick_trash_root(&file_origin, &home_data).expect("pick mount-local trash root"),
        uid_trash,
        "pick_trash_root must select $topdir/.Trash-$uid by default"
    );
    let trashed = move_to_trash_with(&file_origin, &home_data).expect("trash mount-local file");
    assert!(
        trashed.starts_with(uid_trash.join("files")),
        "must trash into $topdir/.Trash-$uid/files, got {trashed:?}"
    );
    assert!(
        !mount_dir.join("Trash").exists(),
        "nonstandard $topdir/Trash must not be created"
    );
    assert!(trashed.exists(), "returned trashed payload path must exist");
    assert_eq!(
        fs::read(&trashed).expect("read trashed payload"),
        b"mount-local bytes",
        "trashed bytes must match"
    );
    let info_path = crate::trashinfo_path_of(&trashed);
    assert!(info_path.exists(), "returned path's .trashinfo must exist");
    let info_text = fs::read_to_string(&info_path).expect("read trashinfo");
    assert!(
        info_text.contains("Path=work/mount.txt\n"),
        "mount-local .trashinfo must store relative Path=, got {info_text:?}"
    );
    let trashed_inode = crate::journal::InodeIdent::of(&trashed).expect("capture payload inode");
    let (_info_inode, info_bytes) =
        capture_admitted_metadata_twin(&info_path).expect("capture info twin");
    assert!(!info_bytes.is_empty(), "captured info bytes non-empty");

    let home_auth = try_admit_trash_root(&home_data.join("Trash"), true).ok();
    let listing = list_trash_with_mounts(&home_data, home_auth);
    let listed = listing
        .entries
        .iter()
        .find(|e| e.trashed_path == trashed)
        .expect("mount-local item must appear in Trash view listing");
    assert_eq!(
        listed.original_path, file_origin,
        "listed origin must resolve to the full mount path"
    );
    assert!(
        listed.retained_root.is_some(),
        "listed mount-local entry must carry authority"
    );

    let undo_op = crate::journal::InverseOp::RestoreFromTrash {
        trashed_path: trashed.clone(),
        info_path: info_path.clone(),
        origin: file_origin.clone(),
        expected_trashed_inode: trashed_inode,
        expected_info_bytes: info_bytes,
    };
    assert_eq!(
        crate::journal::apply_inverse(&undo_op),
        crate::journal::InverseResult::Applied,
        "mount-local trash Undo must succeed"
    );
    assert_eq!(
        fs::read(&file_origin).expect("restored file"),
        b"mount-local bytes",
        "Undo must restore original bytes"
    );
    assert!(!trashed.exists(), "trashed payload retired by Undo");
    assert!(!info_path.exists(), "info twin retired by Undo");

    let dir_origin = sub.join("folder");
    fs::create_dir(&dir_origin).expect("create folder");
    fs::write(dir_origin.join("child.txt"), b"nested").expect("write child");
    let trashed_dir = move_to_trash_with(&dir_origin, &home_data).expect("trash mount-local dir");
    assert!(
        trashed_dir.starts_with(uid_trash.join("files")),
        "directory must trash into $topdir/.Trash-$uid/files"
    );
    assert!(trashed_dir.is_dir(), "trashed directory exists");
    let home_auth = try_admit_trash_root(&home_data.join("Trash"), true).ok();
    let dir_listing = list_trash_with_mounts(&home_data, home_auth);
    let listed_dir = dir_listing
        .entries
        .iter()
        .find(|e| e.trashed_path == trashed_dir)
        .expect("trashed directory must appear in Trash listing");
    restore_without_replacing(listed_dir).expect("restore mount-local directory");
    assert_eq!(
        fs::read(dir_origin.join("child.txt")).expect("restored nested file"),
        b"nested",
        "restored directory contents must match"
    );

    let shared_parent = mount_dir.join(".Trash");
    fs::create_dir(&shared_parent).expect("create .Trash");
    fs::set_permissions(&shared_parent, fs::Permissions::from_mode(0o1777))
        .expect("chmod sticky .Trash");
    let shared_origin = sub.join("shared.txt");
    fs::write(&shared_origin, b"shared-dir bytes").expect("write shared file");
    let shared_trashed =
        move_to_trash_with(&shared_origin, &home_data).expect("trash into .Trash/$uid");
    assert!(
        shared_trashed.starts_with(shared_parent.join(uid.to_string()).join("files")),
        "sticky .Trash must route to $topdir/.Trash/$uid/files, got {shared_trashed:?}"
    );
    assert!(shared_trashed.exists(), "shared trashed payload exists");
    let home_auth = try_admit_trash_root(&home_data.join("Trash"), true).ok();
    let shared_listing = list_trash_with_mounts(&home_data, home_auth);
    let listed_shared = shared_listing
        .entries
        .iter()
        .find(|e| e.trashed_path == shared_trashed)
        .expect("entry in .Trash/$uid must be listed");
    restore_without_replacing(listed_shared).expect("restore from .Trash/$uid");
    assert_eq!(
        fs::read(&shared_origin).expect("restored shared file"),
        b"shared-dir bytes",
        "shared restore bytes must match"
    );

    fs::set_permissions(&shared_parent, fs::Permissions::from_mode(0o777))
        .expect("drop sticky bit");
    let fallback_origin = sub.join("fallback.txt");
    fs::write(&fallback_origin, b"fallback bytes").expect("write fallback");
    let fallback_trashed = move_to_trash_with(&fallback_origin, &home_data)
        .expect("trash falling back to .Trash-$uid");
    assert!(
        fallback_trashed.starts_with(uid_trash.join("files")),
        "non-sticky .Trash must be ignored, got {fallback_trashed:?}"
    );
}

#[test]
fn a_trashed_folder_is_deleted_for_good_with_its_contents() {
    let (root, home_data) = workspace("folder-delete");
    let folder = root.join("album");
    fs::create_dir_all(folder.join("inner")).unwrap();
    fs::write(folder.join("inner").join("a.jpg"), b"x").unwrap();
    let trashed = move_to_trash_with(&folder, &home_data).unwrap();
    let entries: Vec<_> = list_trash(&home_data).into_iter().filter(|e| e.trashed_path == trashed).collect();
    assert_eq!(entries.len(), 1);
    let out = delete_trash_entries(&entries);
    assert_eq!(out.deleted, vec![trashed.clone()], "{out:?}");
    assert!(!trashed.exists() && !entries[0].info_path.exists());
}

#[test]
fn mount_table_fields_are_unescaped() {
    assert_eq!(unescape_mount_field("/media/My\\040Disk"), PathBuf::from("/media/My Disk"));
    assert_eq!(unescape_mount_field("/a\\134b"), PathBuf::from("/a\\b"));
    // not an escape: left as it is (and never more than a byte)
    assert_eq!(unescape_mount_field("/x\\9yz"), PathBuf::from("/x\\9yz"));
    assert_eq!(unescape_mount_field("/x\\777"), PathBuf::from("/x\\777"));
    assert_eq!(unescape_mount_field("/é\\040"), PathBuf::from("/é "));
}

#[test]
fn automatic_emptying_removes_only_items_older_than_the_limit() {
    let (root, home_data) = workspace("auto-empty");
    for name in ["old.txt", "recent.txt", "undated.txt"] {
        let src = root.join(name);
        fs::write(&src, b"x").unwrap();
        move_to_trash_with(&src, &home_data).unwrap();
    }
    let info = home_data.join("Trash/info");
    let dated = |name: &str, date: &str| {
        let path = info.join(format!("{name}.trashinfo"));
        let body = fs::read_to_string(&path).unwrap();
        let body = body
            .lines()
            .filter(|line| !line.starts_with("DeletionDate="))
            .map(|line| format!("{line}\n"))
            .collect::<String>();
        fs::write(&path, format!("{body}{date}")).unwrap();
    };
    let ago = |days: i64| {
        glib::DateTime::now_local()
            .unwrap()
            .add_days(-(days as i32))
            .unwrap()
            .format("DeletionDate=%Y-%m-%dT%H:%M:%S\n")
            .unwrap()
            .to_string()
    };
    dated("old.txt", &ago(AUTO_EMPTY_DAYS + 1));
    dated("recent.txt", &ago(AUTO_EMPTY_DAYS - 1));
    dated("undated.txt", "");
    let outcome = empty_expired(&home_data);
    assert_eq!(outcome.deleted.len(), 1, "{outcome:?}");
    let mut left: Vec<_> = list_trash(&home_data)
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    left.sort();
    assert_eq!(left, ["recent.txt", "undated.txt"]);
    assert!(!info.join("old.txt.trashinfo").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn deleting_a_trashed_folder_removes_all_of_it_and_nothing_a_link_names() {
    use std::os::unix::fs::PermissionsExt;
    let (root, home_data) = workspace("delete-folder");
    let kept = root.join("kept");
    fs::create_dir(&kept).unwrap();
    fs::write(kept.join("document"), b"x").unwrap();

    let folder = root.join("folder");
    fs::create_dir_all(folder.join("a/".repeat(100))).unwrap();
    std::os::unix::fs::symlink(&kept, folder.join("link")).unwrap();
    let locked = folder.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("file"), b"x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    let trashed = move_to_trash_with(&folder, &home_data).unwrap();
    let outcome = delete_trash_entries(&list_trash(&home_data));

    assert!(outcome.failed.is_empty(), "{outcome:?}");
    assert!(!trashed.exists());
    assert!(list_trash(&home_data).is_empty());
    assert_eq!(fs::read(kept.join("document")).unwrap(), b"x");
    let _ = fs::remove_dir_all(root);
}
