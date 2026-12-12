// Folder loading under slow or hung filesystems (review batch 3).

use super::*;

// Navigating clears the old folder's files: nothing from the previous folder
// can be selected or acted on under the new path while it loads (B3.3).
#[test]
fn navigation_never_shows_the_previous_folders_files() {
    let (mut app, _task) = App::new();
    app.model.screen = Screen::Directory;
    app.model.cwd = std::env::temp_dir();
    let _ = app.update(Msg::DirLoaded {
        path: app.model.cwd.clone(),
        generation: app.model.load_generation,
        result: Ok(vec![model::FileEntry {
            path: std::env::temp_dir().join("old.txt"),
            name: "old.txt".to_owned(),
            kind: model::EntryKind::File,
            size: 1,
            modified: None,
            is_hidden: false,
            mime: "text/plain".to_owned(),
        }]),
    });
    app.model
        .navigate_to(std::env::temp_dir().join("elsewhere"));
    assert!(app.model.entries.is_empty());
    assert!(app.model.selection.is_empty());
    assert!(app.model.listing_pending);
}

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
fn an_async_restored_tab_waits_for_its_own_listing() {
    use iced::futures::{StreamExt, executor::block_on};

    let scratch = tempfile::tempdir().unwrap();
    let directory = scratch.path().join("late-share");
    let settings = scratch.path().join("view-settings");
    view_settings_store::store(Some(&settings))
        .save_blocking(&view_settings_store::ViewSettings {
            tabs: vec![directory.clone()],
            ..view_settings_store::ViewSettings::default()
        })
        .unwrap();

    let mut roots = PersistenceRoots::disarmed();
    roots.view_settings_path = Some(settings);
    roots.async_view_settings_boot = true;
    let (mut app, boot) = App::new_with_persistence(roots, false);
    assert!(app.model.listing_pending);
    let home = app.model.cwd.clone();
    let boot_generation = app.model.load_generation;
    let _ = app.update(Msg::DirLoaded {
        path: home.clone(),
        generation: boot_generation,
        result: Ok(Vec::new()),
    });
    assert!(!app.model.listing_pending);

    let mut boot = iced_runtime::task::into_stream(boot).unwrap();
    let settings_loaded = block_on(async {
        loop {
            if let iced_runtime::Action::Output(message @ Msg::ViewSettingsLoaded(_)) =
                boot.next().await.expect("boot settings completion")
            {
                break message;
            }
        }
    });
    let _ = app.update(settings_loaded);
    assert_eq!(app.model.cwd, directory);
    assert!(app.model.listing_pending);
    assert!(app.model.load_error.is_none());

    let _ = app.update(Msg::DirLoaded {
        path: home,
        generation: boot_generation,
        result: Ok(Vec::new()),
    });
    let generation = app.model.load_generation;
    let _ = app.update(Msg::ListingSlow { generation });
    assert!(app.model.listing_pending && app.model.listing_slow);

    let _ = app.update(Msg::DirLoaded {
        path: directory,
        generation,
        result: Ok(Vec::new()),
    });
    assert!(!app.model.listing_pending && !app.model.listing_slow);
    assert!(app.model.entries.is_empty());
    assert!(app.model.load_error.is_none());
}

#[test]
fn a_new_mount_supersedes_the_empty_listing_of_its_mountpoint() {
    let scratch = tempfile::tempdir().unwrap();
    let directory = scratch.path().to_path_buf();
    let (mut app, _boot) =
        App::new_with_start_directory(PersistenceRoots::disarmed(), false, Some(directory.clone()));
    let unmounted_generation = app.model.load_generation;
    let mut location = crate::storage::capture_fixture(&app.model.home).remove(0);
    location.mount = Some(directory.clone());
    location.kind = crate::storage::Kind::Network;
    let _ = app.update(Msg::StorageLoaded(Ok(crate::storage::Inventory {
        locations: vec![location],
        cloud: Vec::new(),
    })));
    let _ = app.update(Msg::DirLoaded {
        path: directory.clone(),
        generation: unmounted_generation,
        result: Ok(Vec::new()),
    });
    assert!(app.model.listing_pending);
    assert!(app.model.load_error.is_none());

    let entry = directory.join("Notes.txt");
    std::fs::write(&entry, "ready").unwrap();
    let _ = app.update(Msg::DirLoaded {
        path: directory.clone(),
        generation: app.model.load_generation,
        result: services::read_directory(&directory).map_err(|error| error.to_string()),
    });
    assert!(!app.model.listing_pending);
    assert_eq!(app.model.visible_provider.len(), 1);
    assert_eq!(app.model.entries[0].path, entry);
}

#[test]
fn first_rows_do_not_settle_or_replace_a_completed_listing() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..200 {
        std::fs::write(dir.path().join(format!("{i}.txt")), []).unwrap();
    }
    let (mut app, _) = App::new_with_start_directory(
        PersistenceRoots::disarmed(),
        false,
        Some(dir.path().to_owned()),
    );
    let generation = app.model.load_generation;
    let mut first = Vec::new();
    let all =
        services::read_directory_with_preview(dir.path(), |rows| first = rows.to_vec()).unwrap();
    let preview = Msg::DirPreview {
        generation,
        entries: first.clone(),
    };
    let _ = app.update(preview.clone());
    assert!(app.model.listing_pending);
    assert!(!first.is_empty() && first.len() < all.len());
    assert_eq!(app.model.entries.len(), first.len());
    let _ = app.update(Msg::DirLoaded {
        generation,
        path: dir.path().to_owned(),
        result: Ok(all),
    });
    let _ = app.update(preview);
    assert!(!app.model.listing_pending);
    assert_eq!(app.model.entries.len(), 200);
}

#[test]
fn late_sort_and_select_all_cannot_replace_newer_user_choices() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = App::new_with_start_directory(
        PersistenceRoots::disarmed(),
        false,
        Some(dir.path().to_owned()),
    );
    let entries = (0..2200)
        .map(|i| model::FileEntry {
            path: dir.path().join(i.to_string()),
            name: i.to_string(),
            kind: model::EntryKind::File,
            size: i,
            modified: None,
            is_hidden: false,
            mime: "text/plain".into(),
        })
        .collect();
    app.model.set_entries(entries);
    let select = app.update(Msg::SelectAll);
    app.model.select_only(dir.path().join("7"));
    crate::file_clipboard_tests::drive(&mut app, select);
    assert_eq!(app.model.selection.len(), 1);
    let sort = app.update(Msg::SortBy(model::SortKey::Name));
    app.model.set_entries(Vec::new());
    crate::file_clipboard_tests::drive(&mut app, sort);
    assert!(app.model.visible_provider.rows.is_empty());
}

#[test]
fn scrolling_defers_new_decodes_and_discards_tiles_that_passed() {
    use enzui_core::virtual_grid::TileGrid;
    let (mut app, _) = App::new();
    app.model.view_mode = model::ViewMode::Grid;
    app.model
        .grid_layout
        .set(TileGrid::new(120.0, 120.0).stretch_for_width(480.0));
    let root = tempfile::tempdir().unwrap();
    app.model.set_entries(
        (0..400)
            .map(|i| model::FileEntry {
                path: root.path().join(i.to_string()),
                name: format!("{i:03}.jpg"),
                kind: model::EntryKind::File,
                size: 12,
                modified: Some(std::time::SystemTime::now()),
                is_hidden: false,
                mime: "image/jpeg".into(),
            })
            .collect(),
    );
    let _timer = app.update(Msg::GridScrolled(120.0));
    assert!(app.thumbnail_operations.is_empty());
    assert!(!app.thumbnail_queue.is_empty());
    let passing = app.thumbnail_queue.clone();
    let _ = app.update(Msg::GridScrolled(6000.0));
    assert!(app.thumbnail_operations.is_empty());
    assert!(passing.keys().all(|p| !app.thumbnail_queue.contains_key(p)));
    *app.grid_scroll_at.as_ref().unwrap().lock().unwrap() =
        std::time::Instant::now() - std::time::Duration::from_secs(1);
    let _decodes = app.update(Msg::GridScrollSettled);
    assert_eq!(
        app.thumbnail_operations.len(),
        thumbnail::MAX_CONCURRENT_DECODES
    );
    let active: Vec<_> = app.thumbnail_operations.keys().cloned().collect();
    let _ = app.update(Msg::GridScrolled(120.0));
    assert!(app.thumbnail_operations.is_empty());
    assert!(active.iter().all(|p| !app.model.thumbnails.contains_key(p)));
}
