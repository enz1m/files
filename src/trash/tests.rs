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
fn trashinfo_records_local_wall_time() {
    const ZONE: &str = "Asia/Kathmandu";
    if std::env::var("TZ").as_deref() != Ok(ZONE) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "trash::tests::trashinfo_records_local_wall_time"])
            .env("TZ", ZONE)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let home_data = root.path().join("data");
    fs::create_dir(&home_data).unwrap();
    let source = root.path().join("example.txt");
    fs::write(&source, b"example").unwrap();
    let zone = glib::TimeZone::new(Some(ZONE));
    let expected = || {
        glib::DateTime::now(&zone)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S")
            .unwrap()
    };
    let before = expected();
    let trashed = move_to_trash_with(&source, &home_data).unwrap();
    let after = expected();
    let entries = list_trash(&home_data);
    let entry = entries
        .iter()
        .find(|entry| entry.trashed_path == trashed)
        .unwrap();
    let date = entry.deletion_date.as_str();
    assert_eq!(date.len(), 19);
    assert!(
        before.as_str() <= date && date <= after.as_str(),
        "{before} <= {date} <= {after}"
    );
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

#[test]
fn maximum_length_trash_names_keep_distinct_twins_and_restore_the_original() {
    let root = tempfile::tempdir().unwrap();
    let home_data = root.path().join("data");
    fs::create_dir(&home_data).unwrap();
    let mut sources = Vec::new();
    let mut payloads = Vec::new();
    let name = format!("{}.jpeg", "é".repeat(125));
    assert_eq!(name.len(), 255);
    for folder in ["left", "right"] {
        let parent = root.path().join(folder);
        fs::create_dir(&parent).unwrap();
        let source = parent.join(&name);
        fs::write(&source, folder.as_bytes()).unwrap();
        let payload = move_to_trash_with(&source, &home_data).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&payload).unwrap(), folder.as_bytes());
        sources.push(source);
        payloads.push(payload);
    }
    assert_ne!(payloads[0], payloads[1]);
    let entries = list_trash(&home_data);
    for (source, payload) in sources.iter().zip(payloads) {
        let entry = entries
            .iter()
            .find(|entry| entry.trashed_path == payload)
            .unwrap();
        assert_eq!(&entry.original_path, source);
        assert_eq!(entry.name, name);
        let twin = format!(
            "{}.trashinfo",
            payload.file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(entry.info_path.file_name().unwrap(), twin.as_str());
        restore_without_replacing(entry).unwrap();
        assert_eq!(
            fs::read(source).unwrap(),
            source
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .as_encoded_bytes()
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
fn retire_metadata_twin_refuses_substituted_bytes_without_touching_them() {
    let _guard = FaultsGuard;
    let (_home, info_path) = info_workspace("retire-substituted");
    let admitted_bytes = recorded_info_bytes(Path::new("/tmp/origin/doc.txt"));
    fs::write(&info_path, b"foreign-metadata").unwrap();

    let err =
        retire_metadata_twin(&info_path, &admitted_bytes).expect_err("substituted bytes refused");
    match err {
        RetireError::Substituted { .. } => {}
        other => panic!("expected Substituted, got {other:?}"),
    }
    assert_eq!(
        fs::read(&info_path).unwrap(),
        b"foreign-metadata",
        "foreign bytes must never be removed"
    );
}

fn plant_fifo(path: &Path) {
    use rustix::fs::{CWD, Mode};
    use std::os::unix::fs::FileTypeExt;
    rustix::fs::mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR)
        .expect("mkfifoat must create a FIFO at the twin name");
    let md = fs::symlink_metadata(path).expect("fifo lstat");
    assert!(md.file_type().is_fifo(), "fixture must plant a FIFO");
}

// Completion beacon: a blocking open surfaces as a timeout panic, not an
// unbounded worker join.
fn assert_returned_within(
    label: &str,
    budget: std::time::Duration,
    work: impl FnOnce() + Send + 'static,
) {
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        work();
        let _ = tx.send(());
    });
    match rx.recv_timeout(budget) {
        Ok(()) => {
            handle.join().expect("worker joined");
        }
        Err(_) => panic!(
            "{label} did not return within {budget:?}; a blocking open regressed the non-blocking flag"
        ),
    }
}

#[test]
fn capture_admitted_metadata_twin_refuses_fifo_without_blocking() {
    let _guard = FaultsGuard;
    let (_home, info_path) = info_workspace("capture-fifo");
    plant_fifo(&info_path);
    let probe = info_path.clone();
    assert_returned_within(
        "capture_admitted_metadata_twin",
        std::time::Duration::from_secs(3),
        move || {
            let err =
                capture_admitted_metadata_twin(&probe).expect_err("FIFO at twin name refused");
            // `open(FIFO, O_RDONLY|O_NONBLOCK)` returns without a
            // writer; the descriptor kind check then refuses the
            // non-regular file with `InvalidData`.
            assert_eq!(
                err.kind(),
                io::ErrorKind::InvalidData,
                "raw errno: {:?}",
                err.raw_os_error()
            );
        },
    );
    use std::os::unix::fs::FileTypeExt;
    let md = fs::symlink_metadata(&info_path).expect("fifo preserved");
    assert!(md.file_type().is_fifo(), "FIFO must not be removed");
}

#[test]
fn cross_filesystem_fallback_refuses_a_fifo_without_blocking_or_touching_the_source() {
    let root = tmp("copy-across-fifo");
    let nested = root.join("folder");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("keep.txt"), b"keep").unwrap();
    plant_fifo(&nested.join("pipe"));
    let top_level = root.join("pipe");
    plant_fifo(&top_level);
    let info = root.join("entry.trashinfo");
    fs::write(&info, b"[Trash Info]\n").unwrap();

    for source in [nested.clone(), top_level.clone()] {
        let payload = root.join("payload");
        let (probe_source, probe_payload, probe_info) =
            (source.clone(), payload.clone(), info.clone());
        assert_returned_within(
            "copy_across",
            std::time::Duration::from_secs(5),
            move || {
                copy_across(&probe_source, &probe_payload, &probe_info)
                    .expect_err("a FIFO is refused");
            },
        );
        assert!(
            fs::symlink_metadata(&payload).is_err(),
            "no partial payload remains"
        );
    }
    assert_eq!(fs::read(nested.join("keep.txt")).unwrap(), b"keep");
    use std::os::unix::fs::FileTypeExt;
    for fifo in [nested.join("pipe"), top_level] {
        assert!(fs::symlink_metadata(fifo).unwrap().file_type().is_fifo());
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn shared_trash_dir_requires_sticky_real_directory() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
    let root = tempfile::tempdir().expect("tempdir");

    let no_sticky = root.path().join("no-sticky");
    fs::create_dir(&no_sticky).expect("create topdir");
    fs::DirBuilder::new()
        .mode(0o777)
        .create(no_sticky.join(".Trash"))
        .expect("create .Trash");
    fs::set_permissions(no_sticky.join(".Trash"), fs::Permissions::from_mode(0o777))
        .expect("chmod .Trash");
    assert!(
        !shared_trash_dir_is_valid(&no_sticky, None),
        ".Trash without sticky bit must be rejected"
    );

    let linked = root.path().join("linked");
    let target = root.path().join("target");
    fs::create_dir(&linked).expect("create topdir");
    fs::create_dir(&target).expect("create target");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o1777)).expect("chmod target");
    symlink(&target, linked.join(".Trash")).expect("symlink .Trash");
    assert!(
        !shared_trash_dir_is_valid(&linked, None),
        "symlinked .Trash must be rejected"
    );

    let valid = root.path().join("valid");
    fs::create_dir(&valid).expect("create topdir");
    fs::create_dir(valid.join(".Trash")).expect("create .Trash");
    fs::set_permissions(valid.join(".Trash"), fs::Permissions::from_mode(0o1777))
        .expect("chmod sticky .Trash");
    assert!(
        shared_trash_dir_is_valid(&valid, None),
        "sticky non-symlink .Trash must be accepted"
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
