// Search looks in subfolders by default, streams bounded walks, and explains
// an empty result.

use crate::model::FileEntry;
use std::path::Path;

fn walk(root: &Path, needle: &str, include_hidden: bool) -> (Vec<FileEntry>, usize) {
    let mut hits = Vec::new();
    let mut batches = 0;
    crate::services::recursive_search(root, needle, include_hidden, &|| false, &mut |batch| {
        batches += 1;
        hits.extend(batch);
        true
    });
    (hits, batches)
}

fn names(hits: &[FileEntry]) -> Vec<String> {
    let mut names: Vec<_> = hits.iter().map(|hit| hit.name.clone()).collect();
    names.sort();
    names
}

#[test]
fn the_walk_does_not_follow_symlink_loops_and_stops_at_its_cap() {
    let home = tempfile::tempdir().unwrap();
    let loop_dir = home.path().join("loop");
    std::fs::create_dir(&loop_dir).unwrap();
    std::os::unix::fs::symlink(home.path(), loop_dir.join("back")).unwrap();
    std::os::unix::fs::symlink(".", loop_dir.join("self")).unwrap();
    std::fs::write(loop_dir.join("match.txt"), b"m").unwrap();
    let (hits, _) = walk(home.path(), "match", false);
    assert_eq!(names(&hits), ["match.txt"]);
    // The links themselves match by name, once each.
    let (hits, _) = walk(home.path(), "back", false);
    assert_eq!(names(&hits), ["back"]);

    let many = home.path().join("many");
    std::fs::create_dir(&many).unwrap();
    for index in 0..crate::services::MAX_SEARCH_HITS + 10 {
        std::fs::write(many.join(format!("hit-{index}")), b"").unwrap();
    }
    let (hits, batches) = walk(home.path(), "hit-", false);
    assert_eq!(hits.len(), crate::services::MAX_SEARCH_HITS);
    assert!(batches > 1, "hits arrive in more than one batch");

    // A cancelled walk, or one whose receiver left, reports nothing more.
    let mut reported = 0;
    crate::services::recursive_search(home.path(), "hit-", false, &|| true, &mut |batch| {
        reported += batch.len();
        true
    });
    assert_eq!(reported, 0);
    let mut calls = 0;
    crate::services::recursive_search(home.path(), "hit-", false, &|| false, &mut |_| {
        calls += 1;
        false
    });
    assert_eq!(calls, 1);
}

#[test]
fn escape_closes_search_and_clears_query() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = crate::App::new();
    app.model.cwd = dir.path().to_path_buf();
    let _ = app.update(crate::Msg::ToggleSearch);
    assert!(app.model.search_active);
    let _ = app.update(crate::Msg::SearchChanged("nested".into()));
    assert_eq!(app.model.search_query, "nested");

    let esc = iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
        modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
        physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Escape),
        location: iced::keyboard::Location::Standard,
        modifiers: iced::keyboard::Modifiers::empty(),
        text: None,
        repeat: false,
    });
    let window = iced::window::Id::unique();
    assert!(matches!(
        crate::classify_event_with_status(&esc, iced::event::Status::Ignored, window),
        Some(crate::Msg::CloseSearch)
    ));
    assert!(
        crate::classify_event_with_status(&esc, iced::event::Status::Captured, window).is_none()
    );

    let _ = app.update(crate::Msg::CloseSearch);
    assert!(!app.model.search_active);
    assert!(app.model.search_query.is_empty());
    assert!(app.model.search_results.is_empty());
}

#[test]
fn recursive_search_results_report_relative_subfolder_location() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = crate::App::new();
    app.model.cwd = dir.path().to_path_buf();

    let direct = FileEntry {
        path: dir.path().join("alpha.txt"),
        name: "alpha.txt".into(),
        kind: crate::model::EntryKind::File,
        size: 1,
        modified: None,
        mime: "text/plain".into(),
        is_hidden: false,
    };
    let nested = FileEntry {
        path: dir.path().join("subA/nested.txt"),
        name: "nested.txt".into(),
        ..direct.clone()
    };
    let deeper = FileEntry {
        path: dir.path().join("subA/deep/nested.txt"),
        name: "nested.txt".into(),
        ..direct.clone()
    };

    assert_eq!(
        crate::view::search_result_location(&app.model, &nested),
        None
    );

    app.model.search_active = true;
    app.model.search_scope = crate::model::SearchScope::Everywhere;
    app.model.search_query = "nested".into();

    assert_eq!(
        crate::view::search_result_location(&app.model, &direct),
        None
    );
    assert_eq!(
        crate::view::search_result_location(&app.model, &nested).as_deref(),
        Some("subA")
    );
    assert_eq!(
        crate::view::search_result_location(&app.model, &deeper).as_deref(),
        Some("subA/deep")
    );

    app.model.search_scope = crate::model::SearchScope::Folder;
    assert_eq!(
        crate::view::search_result_location(&app.model, &nested),
        None
    );
}
