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
fn mount_table_fields_are_unescaped() {
    assert_eq!(unescape_mount_field("/media/My\\040Disk"), PathBuf::from("/media/My Disk"));
    assert_eq!(unescape_mount_field("/a\\134b"), PathBuf::from("/a\\b"));
    // not an escape: left as it is (and never more than a byte)
    assert_eq!(unescape_mount_field("/x\\9yz"), PathBuf::from("/x\\9yz"));
    assert_eq!(unescape_mount_field("/x\\777"), PathBuf::from("/x\\777"));
    assert_eq!(unescape_mount_field("/é\\040"), PathBuf::from("/é "));
}

// On a machine with a bind mount outside the home (a phone's shared folder),
// `ENZ_MOUNT_TRASH_DIR=<scratch dir on it>`: a file and a folder trashed there go
// to that mount's `.Trash-$uid` (no `Trash` folder beside it), the Trash listing
// shows them, and deleting them from the Trash removes them.
#[test]
#[ignore = "needs a scratch folder on another mount (ENZ_MOUNT_TRASH_DIR)"]
fn a_bind_mounts_trash_is_used_and_listed() {
    let Some(dir) = std::env::var_os("ENZ_MOUNT_TRASH_DIR").map(PathBuf::from) else {
        return;
    };
    let (_root, home_data) = workspace("mount");
    let mount = mount_point_from_table(&dir).unwrap();
    assert!(!same_mount(&dir, &home_data), "{} is on the home's mount", dir.display());
    let file = dir.join("mount-trash-probe.txt");
    let folder = dir.join("mount-trash-probe-folder");
    fs::write(&file, b"x").unwrap();
    fs::create_dir_all(folder.join("inner")).unwrap();
    let a = move_to_trash_with(&file, &home_data).unwrap();
    let b = move_to_trash_with(&folder, &home_data).unwrap();
    let trash = mount_trash_dirs(&home_data).into_iter().find(|t| t.parent() == Some(mount.as_path())).unwrap();
    assert!(a.starts_with(&trash) && b.starts_with(&trash), "{} {}", a.display(), b.display());
    assert!(!mount.join("Trash").exists());
    let listed: Vec<_> = list_trash(&home_data)
        .into_iter()
        .filter(|e| e.trashed_path == a || e.trashed_path == b)
        .collect();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|e| e.retained_root.is_some()));
    // the file comes back where it was; the folder is deleted for good
    let (back, gone): (Vec<_>, Vec<_>) = listed.into_iter().partition(|e| e.trashed_path == a);
    restore_without_replacing(&back[0]).unwrap();
    assert!(file.is_file() && !a.exists());
    let out = delete_trash_entries(&gone);
    assert_eq!(out.deleted.len(), 1, "{out:?}");
    assert!(!b.exists());
    fs::remove_file(&file).unwrap();
}
