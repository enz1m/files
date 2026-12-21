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

fn settle_missing(app: &mut App, path: &Path) {
    app.model.cwd = path.to_path_buf();
    app.model.screen = Screen::Directory;
    app.arm_dir_watch();
    let _ = app.reload();
    let _ = app.update(Msg::DirPrepared {
        path: path.to_path_buf(),
        generation: app.model.load_generation,
        policy: model::ProjectionPolicy::from_model(&app.model),
        mtime: None,
        missing: true,
        result: Err("gone".to_owned()),
    });
}

#[test]
fn a_missing_restored_folder_falls_back_to_home() {
    let (mut app, _startup) = App::new();
    let home = app.model.home.clone();
    let missing = home.join("deleted-folder");
    app.restored_folder = Some(missing.clone());

    settle_missing(&mut app, &missing);
    assert_eq!(app.model.cwd, home);
    assert!(app.model.load_error.is_none());
    assert!(!app.model.can_go_back());

    settle_missing(&mut app, &missing);
    assert_eq!(app.model.cwd, missing);
    assert_eq!(app.model.load_error.as_deref(), Some("gone"));
}

#[test]
fn a_missing_home_folder_is_reported_without_long_retries() {
    let (app, _startup) = App::new();
    let path = services::home_dir().join(format!("files-missing-{}", std::process::id()));
    let started = std::time::Instant::now();
    let (_, missing, result) = iced::futures::executor::block_on(load_prepared_dir(
        path,
        model::ProjectionPolicy::from_model(&app.model),
        None,
    ));
    assert!(missing);
    assert_eq!(
        result.err().as_deref(),
        Some("This folder no longer exists.")
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn enter_without_a_focused_row_opens_the_selected_entry() {
    let (mut app, _startup) = App::new();
    let window = iced::window::Id::unique();
    app.main_window = Some(window);
    app.model.cwd = PathBuf::from("/base");
    app.model.screen = Screen::Directory;
    let folder = PathBuf::from("/base/folder");
    app.model.set_entries(vec![model::FileEntry {
        path: folder.clone(),
        name: "folder".to_owned(),
        kind: model::EntryKind::Dir,
        size: 0,
        modified: None,
        is_hidden: false,
        mime: "inode/directory".to_owned(),
    }]);
    let enter = |modifiers| {
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter),
            modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Enter),
            location: iced::keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    };
    let plain = enter(iced::keyboard::Modifiers::empty());
    let classify = |event, status| classify_event_with_status(event, status, window);
    assert!(classify(&plain, iced::event::Status::Captured).is_none());
    let shifted = enter(iced::keyboard::Modifiers::SHIFT);
    assert!(classify(&shifted, iced::event::Status::Ignored).is_none());

    let message = classify(&plain, iced::event::Status::Ignored).unwrap();
    let _ = app.update(message.clone());
    assert_eq!(app.model.cwd, Path::new("/base"));
    app.model.select_only(folder.clone());
    let _ = app.update(message);
    assert_eq!(app.model.cwd, folder);
}
