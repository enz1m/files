// Replace keeps the replaced entry recoverable, and Undo returns it.

use super::*;
use crate::conflict::{ClipMode, ConflictChoice, ItemOutcome, ReplaceRecord};
use crate::services::{MoveSeams, move_replacing_with, perform_conflict_choice};

// Sets the per-thread replacement Trash for one test and clears it on drop.
struct TrashHome;

impl TrashHome {
    fn none() -> Self {
        crate::trash::set_test_replacement_home(Some(None));
        Self
    }

    fn set(home: &Path) -> Self {
        crate::trash::set_test_replacement_home(Some(Some(home.to_path_buf())));
        Self
    }
}

impl Drop for TrashHome {
    fn drop(&mut self) {
        crate::trash::set_test_replacement_home(None);
    }
}

fn replace(src: &Path, dst: &Path, mode: ClipMode) -> ReplaceRecord {
    match perform_conflict_choice(src, dst, ConflictChoice::Replace, mode) {
        ItemOutcome::Replaced(Some(record)) => *record,
        other => panic!("expected a recorded replacement, got {other:?}"),
    }
}

fn admit(journal: &mut OpJournal, src: &Path, dst: &Path, copied: bool, record: ReplaceRecord) {
    journal
        .record(
            OpRecord::Replace {
                src: src.to_path_buf(),
                dst: dst.to_path_buf(),
                copied,
                incoming: record.incoming,
                displaced: record.displaced,
            },
            now_ms(),
        )
        .expect("replace admission fits the byte cap");
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|rd| {
            rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn trashed(record: &ReplaceRecord) -> (PathBuf, PathBuf) {
    match &record.displaced {
        Displaced::Trashed {
            trashed_path,
            info_path,
            ..
        } => (trashed_path.clone(), info_path.clone()),
        other => panic!("expected the replaced entry in the Trash, got {other:?}"),
    }
}

#[test]
fn moving_over_a_file_trashes_it_and_undo_restores_both() {
    let scratch = ScratchDir::new("replace-move-file");
    let _home = TrashHome::set(&scratch.path().join("data"));
    let src = scratch.path().join("in/report.txt");
    let dst = scratch.path().join("out/report.txt");
    write_file(&src, b"new");
    write_file(&dst, b"old");

    let record = replace(&src, &dst, ClipMode::Cut);
    let (trashed_path, info_path) = trashed(&record);
    assert_eq!(fs::read(&dst).unwrap(), b"new");
    assert!(!src.exists());
    assert_eq!(fs::read(&trashed_path).unwrap(), b"old");
    assert_eq!(trashed_path.file_name().unwrap(), "report.txt");
    let info = fs::read_to_string(&info_path).unwrap();
    assert!(
        info.contains(&format!("Path={}", dst.display())),
        "the Trash names the replaced location: {info}"
    );
    assert_eq!(entries(&scratch.path().join("out")), ["report.txt"]);

    let mut journal = OpJournal::new();
    admit(&mut journal, &src, &dst, false, record);
    let (entry, result) = take_and_apply_undo(&mut journal);
    assert_eq!(result, InverseResult::Applied);
    assert!(!is_redoable(&entry.op));
    assert_eq!(fs::read(&dst).unwrap(), b"old");
    assert_eq!(fs::read(&src).unwrap(), b"new");
    assert!(!trashed_path.exists() && !info_path.exists());
    assert_eq!(entries(&scratch.path().join("out")), ["report.txt"]);
}

#[test]
fn copying_over_a_file_trashes_it_and_undo_trashes_the_copy() {
    let scratch = ScratchDir::new("replace-copy-file");
    let _home = TrashHome::set(&scratch.path().join("data"));
    let src = scratch.path().join("in/report.txt");
    let dst = scratch.path().join("out/report.txt");
    write_file(&src, b"new");
    write_file(&dst, b"old");

    let record = replace(&src, &dst, ClipMode::Copy);
    let (trashed_path, _) = trashed(&record);
    assert_eq!(fs::read(&trashed_path).unwrap(), b"old");
    assert_eq!(fs::read(&dst).unwrap(), b"new");
    assert_eq!(fs::read(&src).unwrap(), b"new");

    let mut journal = OpJournal::new();
    admit(&mut journal, &src, &dst, true, record);
    let (_, result) = take_and_apply_undo(&mut journal);
    assert_eq!(result, InverseResult::Applied);
    assert_eq!(fs::read(&dst).unwrap(), b"old");
    assert_eq!(fs::read(&src).unwrap(), b"new", "the source is untouched");
    assert_eq!(entries(&scratch.path().join("out")), ["report.txt"]);
    // The undone copy may have been edited since, so it stays recoverable
    // in the Trash, under the name the restored entry had there.
    assert_eq!(entries(trashed_path.parent().unwrap()), ["report.txt"]);
    assert_eq!(fs::read(&trashed_path).unwrap(), b"new");
}

#[test]
fn a_folder_replacing_a_file_and_a_file_replacing_a_folder_are_both_undone() {
    for (tag, mode) in [("cut", ClipMode::Cut), ("copy", ClipMode::Copy)] {
        let scratch = ScratchDir::new(&format!("replace-mismatch-{tag}"));
        let _home = TrashHome::set(&scratch.path().join("data"));
        let folder = scratch.path().join("in/album");
        let file = scratch.path().join("out/album");
        write_file(&folder.join("a.jpg"), b"a");
        write_file(&folder.join("sub/b.jpg"), b"b");
        write_file(&file, b"old file");

        let record = replace(&folder, &file, mode);
        assert_eq!(fs::read(file.join("sub/b.jpg")).unwrap(), b"b");
        let (trashed_path, _) = trashed(&record);
        assert_eq!(fs::read(&trashed_path).unwrap(), b"old file");
        let mut journal = OpJournal::new();
        admit(&mut journal, &folder, &file, mode == ClipMode::Copy, record);
        let (_, result) = take_and_apply_undo(&mut journal);
        assert_eq!(result, InverseResult::Applied, "{tag}");
        assert_eq!(fs::read(&file).unwrap(), b"old file");
        assert_eq!(fs::read(folder.join("sub/b.jpg")).unwrap(), b"b");
        assert_eq!(entries(&scratch.path().join("out")), ["album"]);

        // And the other way round: a file over a folder.
        let incoming = scratch.path().join("in/notes");
        let existing = scratch.path().join("out/notes");
        write_file(&incoming, b"file");
        write_file(&existing.join("keep.txt"), b"kept");
        let record = replace(&incoming, &existing, mode);
        assert_eq!(fs::read(&existing).unwrap(), b"file");
        admit(
            &mut journal,
            &incoming,
            &existing,
            mode == ClipMode::Copy,
            record,
        );
        let (_, result) = take_and_apply_undo(&mut journal);
        assert_eq!(result, InverseResult::Applied, "{tag}");
        assert_eq!(fs::read(existing.join("keep.txt")).unwrap(), b"kept");
        assert_eq!(fs::read(&incoming).unwrap(), b"file");
    }
}

#[test]
fn without_a_trash_the_replaced_entry_is_kept_beside_the_destination() {
    let scratch = ScratchDir::new("replace-kept");
    let _home = TrashHome::none();
    let src = scratch.path().join("in/report.txt");
    let dst = scratch.path().join("out/report.txt");
    write_file(&src, b"new");
    write_file(&dst, b"old");

    let record = replace(&src, &dst, ClipMode::Cut);
    let Displaced::Kept { at, .. } = &record.displaced else {
        panic!("expected a kept entry, got {:?}", record.displaced);
    };
    assert_eq!(at.parent(), dst.parent());
    assert_eq!(fs::read(at).unwrap(), b"old");
    assert_eq!(fs::read(&dst).unwrap(), b"new");

    let mut journal = OpJournal::new();
    admit(&mut journal, &src, &dst, false, record);
    let (_, result) = take_and_apply_undo(&mut journal);
    assert_eq!(result, InverseResult::Applied);
    assert_eq!(fs::read(&dst).unwrap(), b"old");
    assert_eq!(fs::read(&src).unwrap(), b"new");
    assert_eq!(entries(&scratch.path().join("out")), ["report.txt"]);
}

fn cross_device(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from_raw_os_error(libc::EXDEV))
}

#[test]
fn a_cross_filesystem_replace_is_undone_by_copying_back() {
    let scratch = ScratchDir::new("replace-cross-fs");
    let _home = TrashHome::set(&scratch.path().join("data"));
    let src = scratch.path().join("in/album");
    let dst = scratch.path().join("out/album");
    write_file(&src.join("a.jpg"), b"new");
    write_file(&dst, b"old");

    // The forward move takes the copy path, as it would across filesystems.
    let displaced = crate::services::move_replacing_recorded(
        &src,
        &dst,
        MoveSeams {
            initial_rename: cross_device,
            ..MoveSeams::PRODUCTION
        },
    )
    .expect("staged replacement")
    .expect("displaced entry recorded");
    assert!(!src.exists());
    let record = ReplaceRecord {
        incoming: InodeIdent::of(&dst).unwrap(),
        displaced,
    };
    let mut journal = OpJournal::new();
    admit(&mut journal, &src, &dst, false, record);
    let entry = journal.take_undo_target().unwrap();
    let hooks = InverseHooks {
        same_fs_rename_impl: cross_device,
        ..InverseHooks::PRODUCTION
    };
    let result = dispatch_inverse(&compute_inverse(&entry), hooks);
    assert_eq!(result, InverseResult::Applied);
    assert_eq!(fs::read(src.join("a.jpg")).unwrap(), b"new");
    assert_eq!(fs::read(&dst).unwrap(), b"old");
}

#[test]
fn a_failed_return_puts_the_incoming_entry_back() {
    let scratch = ScratchDir::new("replace-undo-rollback");
    let _home = TrashHome::set(&scratch.path().join("data"));
    let src = scratch.path().join("in/report.txt");
    let dst = scratch.path().join("out/report.txt");
    write_file(&src, b"new");
    write_file(&dst, b"old");
    let record = replace(&src, &dst, ClipMode::Cut);
    let (trashed_path, info_path) = trashed(&record);
    let mut journal = OpJournal::new();
    admit(&mut journal, &src, &dst, false, record);

    let entry = journal.take_undo_target().unwrap();
    let hooks = InverseHooks {
        retire_impl: |_, _| {
            Err(crate::trash::RetireError::RemovalFailed {
                detail: "injected".to_owned(),
            })
        },
        ..InverseHooks::PRODUCTION
    };
    let result = dispatch_inverse(&compute_inverse(&entry), hooks);
    assert!(
        matches!(result, InverseResult::Conflict(_)),
        "a refused return is reported: {result:?}"
    );
    assert_eq!(fs::read(&dst).unwrap(), b"new", "incoming entry is back");
    assert!(!src.exists());
    assert_eq!(fs::read(&trashed_path).unwrap(), b"old");
    assert!(info_path.exists());

    // The entry stays undoable once the fault clears.
    journal.undo_return(entry);
    let (_, result) = take_and_apply_undo(&mut journal);
    assert_eq!(result, InverseResult::Applied);
    assert_eq!(fs::read(&dst).unwrap(), b"old");
    assert_eq!(fs::read(&src).unwrap(), b"new");
}

thread_local! {
    static OCCUPY: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[test]
fn a_name_taken_during_undo_keeps_both_entries() {
    let scratch = ScratchDir::new("replace-undo-occupied");
    let _home = TrashHome::set(&scratch.path().join("data"));
    let src = scratch.path().join("in/report.txt");
    let dst = scratch.path().join("out/report.txt");
    write_file(&src, b"new");
    write_file(&dst, b"old");
    let record = replace(&src, &dst, ClipMode::Cut);
    let (trashed_path, _) = trashed(&record);
    let mut journal = OpJournal::new();
    admit(&mut journal, &src, &dst, false, record);

    OCCUPY.with(|o| *o.borrow_mut() = Some(dst.clone()));
    let entry = journal.take_undo_target().unwrap();
    let hooks = InverseHooks {
        // Runs after the incoming entry left `dst`, before the old returns.
        after_precheck: |path| {
            if path.ancestors().any(|a| a.ends_with("Trash/files")) {
                OCCUPY.with(|o| {
                    if let Some(dst) = o.borrow_mut().take() {
                        fs::write(dst, b"foreign").unwrap();
                    }
                });
            }
        },
        ..InverseHooks::PRODUCTION
    };
    let result = dispatch_inverse(&compute_inverse(&entry), hooks);
    assert!(matches!(result, InverseResult::Conflict(_)), "{result:?}");
    assert_eq!(fs::read(&dst).unwrap(), b"foreign", "never overwritten");
    assert_eq!(fs::read(&src).unwrap(), b"new");
    assert_eq!(fs::read(&trashed_path).unwrap(), b"old");
}

#[test]
fn a_changed_destination_refuses_undo_without_moving_anything() {
    let scratch = ScratchDir::new("replace-undo-changed");
    let _home = TrashHome::set(&scratch.path().join("data"));
    let src = scratch.path().join("in/report.txt");
    let dst = scratch.path().join("out/report.txt");
    write_file(&src, b"new");
    write_file(&dst, b"old");
    let record = replace(&src, &dst, ClipMode::Copy);
    let (trashed_path, _) = trashed(&record);
    let mut journal = OpJournal::new();
    admit(&mut journal, &src, &dst, true, record);

    fs::remove_file(&dst).unwrap();
    write_file(&dst, b"saved over");
    let (_, result) = take_and_apply_undo(&mut journal);
    assert!(matches!(
        result,
        InverseResult::Conflict(InverseConflict::IdentityChanged { .. })
    ));
    assert_eq!(fs::read(&dst).unwrap(), b"saved over");
    assert_eq!(fs::read(&trashed_path).unwrap(), b"old");
}

#[test]
fn a_failed_displacement_keeps_the_old_entry_and_reports_it() {
    let scratch = ScratchDir::new("replace-displace-fails");
    let src = scratch.path().join("in/report.txt");
    let dst = scratch.path().join("out/report.txt");
    write_file(&src, b"new");
    write_file(&dst, b"old");
    let result = move_replacing_with(
        &src,
        &dst,
        MoveSeams {
            displace: |_, _| Err("injected".to_owned()),
            ..MoveSeams::PRODUCTION
        },
    );
    let error = result.expect_err("an unsettled displacement is reported");
    assert!(error.contains("injected"), "{error}");
    assert_eq!(fs::read(&dst).unwrap(), b"new");
    let kept: Vec<_> = entries(&scratch.path().join("out"))
        .into_iter()
        .filter(|name| name != "report.txt")
        .collect();
    assert_eq!(kept.len(), 1, "the old entry keeps a name");
    assert_eq!(
        fs::read(scratch.path().join("out").join(&kept[0])).unwrap(),
        b"old"
    );
}

#[test]
fn moving_onto_a_taken_name_never_unlinks_it_first() {
    // The first rename refuses to replace, so the replaced entry is always
    // moved aside and displaced rather than overwritten.
    let scratch = ScratchDir::new("replace-no-overwrite");
    let _home = TrashHome::none();
    let src = scratch.path().join("in/report.txt");
    let dst = scratch.path().join("out/report.txt");
    write_file(&src, b"new");
    write_file(&dst, b"old");
    let old = InodeIdent::of(&dst).unwrap();
    let record = replace(&src, &dst, ClipMode::Cut);
    match record.displaced {
        Displaced::Kept { inode, .. } => assert_eq!(inode, old),
        other => panic!("expected the old inode kept, got {other:?}"),
    }
}

// The destination is on its own filesystem: the forward move copies across,
// the replaced entry goes to that filesystem's Trash, and Undo copies the
// incoming entry back before restoring it.
#[test]
fn a_replace_onto_another_filesystem_uses_its_trash_and_is_undone() {
    const INNER_ENV: &str = "FILES_TEST_REPLACE_CROSS_INNER";
    if std::env::var_os(INNER_ENV).is_none() {
        let scratch = tempfile::tempdir().expect("tempdir");
        let mount_dir = scratch.path().join("mount");
        let home_data = scratch.path().join("home-data");
        fs::create_dir_all(&mount_dir).expect("create mount dir");
        fs::create_dir_all(&home_data).expect("create home data");
        let exe = std::env::current_exe().expect("test binary path");
        let script = r#"
            set -euo pipefail
            mount -t tmpfs -o size=16m tmpfs "$1"
            export FILES_TEST_REPLACE_CROSS_INNER=1
            export FILES_TEST_CROSS_MOUNT="$1"
            export FILES_TEST_CROSS_HOME="$2"
            exec "$3" --exact journal::tests::replace_tests::a_replace_onto_another_filesystem_uses_its_trash_and_is_undone --nocapture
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
            "cross-filesystem replace test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let mount_dir = PathBuf::from(std::env::var_os("FILES_TEST_CROSS_MOUNT").expect("mount"));
    let home_data = PathBuf::from(std::env::var_os("FILES_TEST_CROSS_HOME").expect("home"));
    let _home = TrashHome::set(&home_data);
    for (tag, mode) in [("cut", ClipMode::Cut), ("copy", ClipMode::Copy)] {
        let src = home_data.parent().unwrap().join(format!("in-{tag}/album"));
        let dst = mount_dir.join(format!("out-{tag}/album"));
        write_file(&src.join("a.jpg"), b"new");
        write_file(&dst.join("old.jpg"), b"old");

        let record = replace(&src, &dst, mode);
        let (trashed_path, _) = trashed(&record);
        assert!(
            trashed_path.starts_with(&mount_dir),
            "{tag}: the replaced folder stays on its filesystem: {}",
            trashed_path.display()
        );
        assert_eq!(fs::read(trashed_path.join("old.jpg")).unwrap(), b"old");
        assert_eq!(fs::read(dst.join("a.jpg")).unwrap(), b"new");
        assert_eq!(src.exists(), mode == ClipMode::Copy, "{tag}");

        let mut journal = OpJournal::new();
        admit(&mut journal, &src, &dst, mode == ClipMode::Copy, record);
        let (_, result) = take_and_apply_undo(&mut journal);
        assert_eq!(result, InverseResult::Applied, "{tag}");
        assert_eq!(fs::read(dst.join("old.jpg")).unwrap(), b"old");
        assert!(!dst.join("a.jpg").exists(), "{tag}");
        assert_eq!(fs::read(src.join("a.jpg")).unwrap(), b"new", "{tag}");
        // An undone copy goes to the Trash under the name the old folder had.
        assert_eq!(trashed_path.exists(), mode == ClipMode::Copy, "{tag}");
        assert_eq!(entries(&mount_dir.join(format!("out-{tag}"))), ["album"]);
    }
}
