// Bulk-rename tests driven through `App::update` against a real temp directory.
//
// `bulk_rename`'s unit tests would pass with the reducer unwired, so these
// read the filesystem after each dispatch.

use super::*;
use crate::bulk_rename::PieceOption;
use enzui_widgets::token_field::TokenFieldEvent;
use std::fs;

struct TmpDir(PathBuf);
impl TmpDir {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "files-app-rename-test-{}-{}-{}",
            std::process::id(),
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        TmpDir(base)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn app_with_files(cwd: &Path, names: &[&str]) -> App {
    for n in names {
        fs::write(cwd.join(n), n.as_bytes()).unwrap();
    }
    let (mut app, _t) = App::new();
    app.model.cwd = cwd.to_path_buf();
    app.model.screen = Screen::Directory;
    app.model.shared.sort_folders_first = false;
    app.model
        .set_entries(services::read_directory(cwd).unwrap());
    app
}

fn on_disk(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|d| d.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn select(app: &mut App, names: &[&str]) {
    let cwd = app.model.cwd.clone();
    for n in names {
        let _ = app.update(Msg::ToggleSelect(cwd.join(n)));
    }
}

#[test]
fn a_colliding_batch_is_refused_and_the_disk_is_untouched() {
    let tmp = TmpDir::new("collide");
    let mut app = app_with_files(tmp.path(), &["a.txt", "b.txt"]);
    select(&mut app, &["a.txt", "b.txt"]);
    let before = on_disk(tmp.path());

    let _ = app.update(Msg::BeginBulkRename);
    // Without any piece both files get one name.
    let _ = app.update(Msg::BulkRenameName(TokenFieldEvent::Remove(0)));
    let _ = app.update(Msg::BulkRenameName(TokenFieldEvent::Text(0, "same".into())));

    let state = app.model.bulk_rename.as_ref().unwrap();
    assert!(state.plan().is_blocked(), "the fixture must be blocked");
    assert!(!state.can_apply());
    assert!(
        app.planned_rename_operations().is_none(),
        "a blocked plan must produce NO operations"
    );

    let _ = app.update(Msg::ApplyBulkRename);
    assert!(
        !app.model.bulk_rename_busy,
        "a refused batch must not start; busy is the observable tell"
    );
    assert_eq!(
        on_disk(tmp.path()),
        before,
        "a refused batch must leave the filesystem byte-for-byte unchanged"
    );
    assert!(
        app.model.bulk_rename.is_some(),
        "and the dialog stays open so the user can fix the rule"
    );
}

#[test]
fn a_rename_permutation_survives_the_two_phase_pass() {
    let tmp = TmpDir::new("swap");
    fs::write(tmp.path().join("a"), b"A").unwrap();
    fs::write(tmp.path().join("b"), b"B").unwrap();
    let ops = vec![
        (tmp.path().join("a"), tmp.path().join("b")),
        (tmp.path().join("b"), tmp.path().join("a")),
    ];
    let outcome = services::apply_bulk_rename(&ops);
    assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
    assert_eq!(on_disk(tmp.path()), vec!["a".to_owned(), "b".to_owned()]);
    assert_eq!(
        fs::read(tmp.path().join("a")).unwrap(),
        b"B".to_vec(),
        "the contents really swapped"
    );
    assert_eq!(fs::read(tmp.path().join("b")).unwrap(), b"A".to_vec());
}

#[test]
fn bulk_rules_report_non_utf8_names_without_blocking_renamable_files() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp = TmpDir::new("non-utf8");
    let raw = tmp.path().join(OsStr::from_bytes(b"bad-\xff.bin"));
    fs::write(&raw, b"raw name").expect("raw file");
    let mut app = app_with_files(tmp.path(), &["bad-good.bin"]);
    select(&mut app, &["bad-good.bin"]);
    let _ = app.update(Msg::ToggleSelect(raw.clone()));
    let _ = app.update(Msg::BeginBulkRename);
    let _ = app.update(Msg::BulkRenameOption(PieceOption::Find("bad-".into())));
    let _ = app.update(Msg::BulkRenameOption(PieceOption::Replace("fixed-".into())));

    let state = app.model.bulk_rename.as_ref().expect("dialog");
    let plan = state.plan();
    let skipped = plan
        .rows
        .iter()
        .find(|row| row.original == raw)
        .expect("raw file in preview");
    assert_eq!(skipped.status, bulk_rename::RenameStatus::SkippedNonUtf8);
    assert!(state.can_apply());
    let outcome = services::apply_bulk_rename(&plan.operations());
    assert_eq!(outcome.renamed.len(), 1);
    assert_eq!(fs::read(&raw).expect("raw file preserved"), b"raw name");
    assert!(tmp.path().join("fixed-good.bin").is_file());
}

#[test]
fn a_built_name_keeps_file_endings_and_never_takes_a_name_still_in_use() {
    let tmp = TmpDir::new("pieces");
    let mut app = app_with_files(tmp.path(), &["a.tar.gz", "b.JPG", "new 1.JPG"]);
    fs::create_dir(tmp.path().join("c.d")).unwrap();
    app.model
        .set_entries(services::read_directory(tmp.path()).unwrap());
    select(&mut app, &["a.tar.gz", "b.JPG", "c.d"]);
    let names = |app: &App| -> Vec<String> {
        let state = app.model.bulk_rename.as_ref().unwrap();
        let rows = &state.plan().rows;
        rows.iter().map(|row| row.new_name.clone()).collect()
    };

    let _ = app.update(Msg::BeginBulkRename);
    let _ = app.update(Msg::BulkRenameName(TokenFieldEvent::Remove(0)));
    let _ = app.update(Msg::BulkRenameName(TokenFieldEvent::Text(0, "new ".into())));
    let _ = app.update(Msg::BulkRenameName(TokenFieldEvent::Caret(0, 4)));
    let _ = app.update(Msg::BulkRenameAdd(bulk_rename::Piece::Number));
    assert_eq!(names(&app), ["new 1.tar.gz", "new 2.JPG", "new 3"]);
    let _ = app.update(Msg::BulkRenameOption(PieceOption::Start(0)));
    assert_eq!(names(&app)[1], "new 1.JPG");
    assert!(!app.model.bulk_rename.as_ref().unwrap().can_apply());
}
