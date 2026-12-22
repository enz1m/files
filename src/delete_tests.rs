// Filesystem effects, failure paths and the confirmation gate for
// `Msg::TrashSelection`, `Msg::AskPermanentDelete` and their aftermath.
//
// The reducer's `trash_selection` task trashes into `$XDG_DATA_HOME`, so
// filesystem assertions call `trash_batch_with` / `move_to_trash_with` with a
// temp home, and the reducer routing to one `Msg::TrashFinished` is pinned
// separately.
use super::*;
use crate::trash::move_to_trash_with;
use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

fn tmp(tag: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "files-app-1181-del-{}-{}-{}",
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

fn app_at(cwd: &Path) -> App {
    let (app, _t) = App::new();
    let mut app = app;
    app.model.cwd = cwd.to_path_buf();
    app.model.screen = Screen::Directory;
    app.model
        .set_entries(services::read_directory(cwd).unwrap());
    app
}

fn select(app: &mut App, paths: &[PathBuf]) {
    for p in paths {
        let _ = app.update(Msg::ToggleSelect(p.clone()));
    }
}

fn drive(task: Task<Msg>) -> Vec<Msg> {
    match iced_runtime::task::into_stream(task) {
        None => Vec::new(),
        Some(stream) => iced::futures::executor::block_on(async move {
            use iced::futures::StreamExt;
            stream
                .filter_map(|action| async move {
                    match action {
                        iced_runtime::Action::Output(m) => Some(m),
                        _ => None,
                    }
                })
                .collect::<Vec<_>>()
                .await
        }),
    }
}

fn dispatch(app: &mut App, first: Msg) {
    let mut pending = vec![first];
    let mut steps = 0;
    while let Some(message) = pending.pop() {
        steps += 1;
        assert!(steps < 32, "task chain did not settle");
        pending.extend(drive(app.update(message)));
    }
}

fn app_on_trash(home_data: &Path) -> App {
    let (mut app, _task) = App::new();
    app.shared.home_data_dir = home_data.to_path_buf();
    app.model.screen = Screen::Trash;
    app.model.cwd = PathBuf::from(services::TRASH_VIEW_ROOT);
    app.model.trash_entries = trash::list_trash(home_data);
    app
}

#[test]
fn cancelling_the_permanent_delete_leaves_the_disk_untouched() {
    use enzui_core::modal::DismissCause;
    use enzui_widgets::confirm_dialog::ConfirmDialogEvent;
    let dir = tmp("perm-cancel");
    let src = dir.join("safe.txt");
    fs::write(&src, b"safe").unwrap();
    let mut app = app_at(&dir);
    select(&mut app, std::slice::from_ref(&src));
    let _ = app.update(Msg::AskPermanentDelete);

    let _ = app.update(Msg::DeleteConfirmEvent(ConfirmDialogEvent::Resolved(
        DismissCause::CancelAction,
    )));
    assert!(
        app.model.pending_permanent_delete.is_none(),
        "the confirmation must have closed"
    );
    assert!(src.exists(), "a cancel must NOT delete the file");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn occupied_restore_uses_the_existing_conflict_queue_and_replace_policy() {
    let root = tmp("restore-conflict");
    let home_data = root.join("data");
    fs::create_dir_all(&home_data).unwrap();
    let origin = root.join("report.txt");
    fs::write(&origin, b"trashed version").unwrap();
    let trashed = move_to_trash_with(&origin, &home_data).unwrap();
    fs::write(&origin, b"new occupant").unwrap();
    let mut app = app_on_trash(&home_data);

    dispatch(&mut app, Msg::RestoreFromTrash(trashed));
    assert!(
        app.model.conflicts.is_some(),
        "occupied restore must pause in ConflictQueue"
    );
    assert_eq!(fs::read(&origin).unwrap(), b"new occupant");

    dispatch(
        &mut app,
        Msg::ResolveConflict(conflict::ConflictChoice::Replace),
    );
    assert_eq!(fs::read(&origin).unwrap(), b"trashed version");
    assert!(app.model.conflicts.is_none());
    assert!(app.model.trash_entries.is_empty());
    assert!(trash::list_trash(&home_data).is_empty());
}

#[test]
fn missing_original_directory_is_refused_while_an_ordinary_restore_works() {
    let root = tmp("restore-missing-parent");
    let home_data = root.join("data");
    let gone = root.join("gone");
    let kept = root.join("kept");
    fs::create_dir_all(&home_data).unwrap();
    fs::create_dir_all(&gone).unwrap();
    fs::create_dir_all(&kept).unwrap();
    let missing_origin = gone.join("missing.txt");
    let normal_origin = kept.join("normal.txt");
    fs::write(&missing_origin, b"missing-parent payload").unwrap();
    fs::write(&normal_origin, b"ordinary payload").unwrap();
    let missing_trash = move_to_trash_with(&missing_origin, &home_data).unwrap();
    let normal_trash = move_to_trash_with(&normal_origin, &home_data).unwrap();
    fs::remove_dir(&gone).unwrap();
    let mut app = app_on_trash(&home_data);

    dispatch(&mut app, Msg::RestoreFromTrash(missing_trash.clone()));
    assert!(
        !gone.exists(),
        "restore must not recreate the missing folder"
    );
    assert!(missing_trash.exists(), "the refused payload stays in Trash");
    assert!(
        app.model
            .status_message
            .as_deref()
            .is_some_and(|line| line.contains("original folder no longer exists")),
        "the refusal must be visible: {:?}",
        app.model.status_message
    );

    dispatch(&mut app, Msg::RestoreFromTrash(normal_trash));
    assert_eq!(fs::read(&normal_origin).unwrap(), b"ordinary payload");
    assert_eq!(trash::list_trash(&home_data).len(), 1);
}

#[test]
fn undo_and_redo_cover_every_file_of_one_trash_operation() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let data = home.join(".local/share");
    fs::create_dir_all(&data).unwrap();
    let files: Vec<PathBuf> = (0..journal::MAX_JOURNAL_ENTRIES + 2)
        .map(|n| home.join(format!("{n}.txt")))
        .collect();
    for file in &files {
        fs::write(file, b"note").unwrap();
    }
    let mut app = app_at(&home);
    app.shared.home_data_dir = data;

    select(&mut app, &files);
    dispatch(&mut app, Msg::TrashSelection);
    assert!(files.iter().all(|file| !file.exists()));
    dispatch(&mut app, Msg::UndoLastOperation);
    assert!(files.iter().all(|file| file.exists()));
    dispatch(&mut app, Msg::RedoLastUndone);
    assert!(files.iter().all(|file| !file.exists()));
}

#[test]
fn undo_toast_restores_only_its_own_trash_operation() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    fs::create_dir(&data).unwrap();
    let source = root.path().join("report.txt");
    fs::write(&source, b"report").unwrap();

    let mut app = app_at(root.path());
    app.shared.home_data_dir = data.clone();
    select(&mut app, std::slice::from_ref(&source));
    dispatch(&mut app, Msg::TrashSelection);

    let (id, _) = app
        .trash_undo_toast
        .expect("single trash action should offer Undo");
    assert!(!source.exists());
    dispatch(
        &mut app,
        Msg::Toast(ToastEvent::Action(id, crate::i18n::tr("Undo").into())),
    );
    assert_eq!(fs::read(&source).unwrap(), b"report");
    assert!(trash::list_trash(&data).is_empty());

    select(&mut app, std::slice::from_ref(&source));
    dispatch(&mut app, Msg::TrashSelection);
    let (stale_id, _) = app.trash_undo_toast.unwrap();
    dispatch(&mut app, Msg::UndoLastOperation);
    assert!(app.trash_undo_toast.is_none());

    let renamed = root.path().join("renamed.txt");
    fs::rename(&source, &renamed).unwrap();
    let inode = journal::InodeIdent::of(&renamed).unwrap();
    app.model
        .shared
        .journal
        .record(
            journal::OpRecord::Rename {
                src: source.clone(),
                dst: renamed.clone(),
                dst_inode: inode,
            },
            journal::now_ms(),
        )
        .unwrap();
    dispatch(
        &mut app,
        Msg::Toast(ToastEvent::Action(stale_id, crate::i18n::tr("Undo").into())),
    );
    assert_eq!(fs::read(&renamed).unwrap(), b"report");
    assert!(!source.exists());
}
