// Folder loading under slow or hung filesystems (review batch 3).

use super::*;

// Navigating clears the old folder's files: nothing from the previous folder
// can be selected or acted on under the new path while it loads (B3.3).
// A named pipe is refused at once instead of blocking a worker (B3.10).
#[test]
fn a_named_pipe_is_never_opened_for_preview() {
    let dir = std::env::temp_dir().join(format!("files-fifo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fifo = dir.join("notes.txt");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let started = std::time::Instant::now();
    let opened = services::open_regular_file(&fifo);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(opened.is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn a_typed_location_that_cannot_open_keeps_the_field_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let file = home.join("My notes/plan.txt");
    std::fs::create_dir(home.join("My notes")).unwrap();
    std::fs::write(&file, []).unwrap();
    let (mut app, _task) = App::new();
    app.model.home = home.clone();
    app.model.cwd = home.clone();
    app.model.screen = Screen::Directory;

    let mut enter = |typed: &str| {
        let _ = app.update(Msg::BeginPathEdit);
        let _ = app.update(Msg::PathDraftChanged(typed.into()));
        let _ = app.update(Msg::CommitPathEdit);
        let path = services::expand_user_path(typed, &app.model.home);
        let result = services::check_typed_path(&path);
        let _ = app.update(Msg::TypedPathChecked { path, result });
        (
            app.model
                .path_edit_active
                .then(|| app.model.path_edit_draft.clone()),
            app.model.path_edit_error.clone(),
            app.model.cwd.clone(),
            app.model.focus_after_load.clone(),
        )
    };
    for (typed, error) in [
        ("~/Missing folder/", services::TypedPathError::Missing),
        ("smb://nas/photos", services::TypedPathError::Disconnected),
    ] {
        let kept = (Some(typed.into()), Some(error.notice()), home.clone(), None);
        assert_eq!(enter(typed), kept);
    }
    let folder = home.join("My notes");
    assert_eq!(enter("~/My notes/"), (None, None, folder.clone(), None));
    assert_eq!(
        enter("~/My notes/plan.txt/"),
        (None, None, folder, Some(file))
    );
}

#[test]
fn arrows_in_a_preview_show_the_next_file_in_the_same_window() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.txt", "c.txt"] {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    std::fs::write(dir.path().join("b.bin"), [0u8, 0xff, 0]).unwrap();
    let (mut app, _task) = App::new();
    app.model.cwd = dir.path().to_path_buf();
    app.model.screen = Screen::Directory;
    app.model.entries = services::read_directory(dir.path()).unwrap().into();
    app.model.refresh_visible_provider();
    let entry = |app: &App, name: &str| {
        let entries = app.model.projected_entries();
        (*entries.iter().find(|entry| entry.name == name).unwrap()).clone()
    };
    let (first, last) = (entry(&app, "a.txt"), entry(&app, "c.txt"));
    let window = iced::window::Id::unique();
    let open = Box::new(preview::Preview::read(&first));
    let _ = app.update(Msg::PreviewWindowOpened(window, open));

    let _ = app.update(Msg::StepPreview(window, model::SelectionDirection::Right));
    let read = Box::new(preview::Preview::read(&last));
    let _ = app.update(Msg::PreviewStepped(window, read));
    assert_eq!(app.previews[&window].path, last.path);
    assert!(app.model.selection.iter().eq([&last.path]));

    let stale = Box::new(preview::Preview::read(&first));
    let _ = app.update(Msg::PreviewStepped(window, stale));
    assert_eq!(app.previews[&window].path, last.path);
}
