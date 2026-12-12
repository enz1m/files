// Search looks in subfolders by default, streams bounded walks, and explains
// an empty result.

use crate::message::Msg;
use crate::model::{FileEntry, SearchFilterType, SearchScope};
use crate::view::{SearchEmpty, WidenSearch, search_empty};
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

fn english<T>(f: impl FnOnce() -> T) -> T {
    crate::i18n::for_locale("en-US".parse().unwrap()).scope(f)
}

#[test]
fn folder_query_edits_keep_projection_order_and_lookup_in_sync() {
    use crate::model::{EntrySource, FileEntryProvider, ProjectionPolicy, SortKey};
    use enzui_core::virtual_sequence::KeyedProvider;

    let dir = tempfile::tempdir().unwrap();
    for name in [
        "Report10.txt",
        "report2.txt",
        "report20.txt",
        "report20.csv",
        ".report20.txt",
        "Unrelated.txt",
        "ΟΣ.txt",
        "ΟΣΑ.txt",
    ] {
        std::fs::write(dir.path().join(name), []).unwrap();
    }
    let (mut app, _) = crate::App::new_with_start_directory(
        crate::PersistenceRoots::disarmed(),
        false,
        Some(dir.path().to_path_buf()),
    );
    app.model
        .set_entries(crate::services::read_directory(dir.path()).unwrap());
    let _ = app.update(Msg::ToggleSearch);
    let _ = app.update(Msg::SetSearchScope(false));
    let _ = app.update(Msg::SetFilterType(SearchFilterType::Document));
    let _ = app.update(Msg::SetSortKey(SortKey::Name));
    let _ = app.update(Msg::SetSortAscending(false));

    for query in [
        "re",
        "RE",
        "report",
        "report2",
        "report20.txt",
        "report",
        "ΟΣ",
        "ΟΣΑ",
        "",
    ] {
        let _ = app.update(Msg::SearchChanged(query.into()));
        let expected = FileEntryProvider::build(
            &app.model.entries,
            EntrySource::Directory,
            &ProjectionPolicy::from_model(&app.model),
            &app.model.visible_provider,
        );
        let actual = &app.model.visible_provider;
        if query == "report20.txt" {
            assert_eq!(app.model.projected_entries().len(), 1);
        }
        assert_eq!(actual.rows, expected.rows, "{query}");
        assert_eq!(actual.indices, expected.indices, "{query}");
        assert_eq!(
            actual.selection_order.as_ref().unwrap().order(),
            expected.selection_order.as_ref().unwrap().order(),
            "{query}",
        );
        for (index, row) in actual.rows.iter().enumerate() {
            assert_eq!(actual.index_of(&row.key), Some(index as u64), "{query}");
        }
    }

    // A projection built for other filters or another inventory is rebuilt.
    let _ = app.update(Msg::SearchChanged("re".into()));
    let mut stale = app.model.visible_provider.clone();
    app.model.search_filter_type = SearchFilterType::Image;
    let policy = ProjectionPolicy::from_model(&app.model);
    assert!(!stale.refine_folder_query(&app.model.entries, &policy, "r"));
    app.model.search_filter_type = SearchFilterType::Document;
    let policy = ProjectionPolicy::from_model(&app.model);
    assert!(!stale.refine_folder_query(&app.model.entries[1..], &policy, "r"));
    assert!(stale.refine_folder_query(&app.model.entries, &policy, "re"));
}

#[test]
fn search_starts_in_subfolders_and_each_new_search_does_again() {
    let home = tempfile::tempdir().unwrap();
    let (mut app, _) = crate::App::new_with_start_directory(
        crate::PersistenceRoots::disarmed(),
        false,
        Some(home.path().to_path_buf()),
    );
    let _ = app.update(Msg::ToggleSearch);
    assert_eq!(app.model.search_scope, SearchScope::Everywhere);
    let _ = app.update(Msg::SearchChanged("photo1".into()));
    assert!(
        app.model.search_walking,
        "a query starts the subfolder walk"
    );

    // Restricting is kept for this search only.
    let _ = app.update(Msg::SetSearchScope(false));
    assert_eq!(app.model.search_scope, SearchScope::Folder);
    assert!(!app.model.search_walking);
    let _ = app.update(Msg::ToggleSearch);
    let _ = app.update(Msg::ToggleSearch);
    assert_eq!(app.model.search_scope, SearchScope::Everywhere);

    let _ = app.update(Msg::SetSearchScope(false));
    let elsewhere = home.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let _ = app.update(Msg::NavigateTo(elsewhere));
    assert_eq!(app.model.search_scope, SearchScope::Everywhere);
    // Typing into a folder searches from it the same way.
    let _ = app.update(Msg::TypeAhead('b'));
    assert_eq!(app.model.search_scope, SearchScope::Everywhere);
}

#[test]
fn streamed_batches_replace_the_previous_walk_then_accumulate() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("qa/sub")).unwrap();
    for name in ["qa/photo1.jpg", "qa/sub/photo10.jpg", "photo-old.jpg"] {
        std::fs::write(home.path().join(name), b"x").unwrap();
    }
    let entry = |name: &str| {
        let path = home.path().join(name);
        crate::services::read_directory(path.parent().unwrap())
            .unwrap()
            .into_iter()
            .find(|entry| entry.path == path)
            .unwrap()
    };
    let root = home.path().to_path_buf();
    let (mut app, _) = crate::App::new_with_start_directory(
        crate::PersistenceRoots::disarmed(),
        false,
        Some(root.clone()),
    );
    let _ = app.update(Msg::ToggleSearch);
    let _ = app.update(Msg::SearchChanged("photo".into()));
    let first = app.model.search_generation;
    let _ = app.update(Msg::SearchResultsReady {
        generation: first,
        root: root.clone(),
        query: "photo".into(),
        hits: vec![entry("photo-old.jpg")],
        finished: true,
    });
    assert!(!app.model.search_walking);

    let _ = app.update(Msg::SearchChanged("photo1".into()));
    let second = app.model.search_generation;
    assert!(app.model.search_walking);
    // The older hits stay until the new walk replies.
    assert_eq!(names(&app.model.search_results), ["photo-old.jpg"]);
    for (hits, finished) in [
        (vec![entry("qa/photo1.jpg")], false),
        (vec![entry("qa/sub/photo10.jpg")], false),
        (Vec::new(), true),
    ] {
        let _ = app.update(Msg::SearchResultsReady {
            generation: second,
            root: root.clone(),
            query: "photo1".into(),
            hits,
            finished,
        });
    }
    assert_eq!(
        names(&app.model.search_results),
        ["photo1.jpg", "photo10.jpg"]
    );
    assert!(!app.model.search_walking);
    assert_eq!(app.model.visible_provider.rows.len(), 2);
}

#[test]
fn the_walk_finds_nested_files_and_skips_hidden_folders_unless_shown() {
    let home = tempfile::tempdir().unwrap();
    let nested = home.path().join("qa/qa-archive/folder/sub");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("b.txt"), b"b").unwrap();
    std::fs::create_dir_all(home.path().join(".cache/thumbs")).unwrap();
    std::fs::write(home.path().join(".cache/thumbs/b.txt"), b"b").unwrap();
    std::fs::write(home.path().join(".b.txt"), b"b").unwrap();

    let (hits, _) = walk(home.path(), "B.TXT", false);
    assert_eq!(
        hits.iter().map(|hit| hit.path.clone()).collect::<Vec<_>>(),
        [nested.join("b.txt")]
    );
    let (hits, _) = walk(home.path(), "b.txt", true);
    assert_eq!(names(&hits), [".b.txt", "b.txt", "b.txt"]);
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
fn an_empty_search_says_where_it_looked_and_how_to_widen_it() {
    let home = tempfile::tempdir().unwrap();
    let (mut app, _) = crate::App::new_with_start_directory(
        crate::PersistenceRoots::disarmed(),
        false,
        Some(home.path().to_path_buf()),
    );
    app.model.home = home.path().to_path_buf();
    app.model.shared.show_hidden = false;
    let _ = app.update(Msg::ToggleSearch);
    let _ = app.update(Msg::SearchChanged("nothing".into()));
    assert_eq!(search_empty(&app.model), SearchEmpty::Searching);

    let generation = app.model.search_generation;
    let _ = app.update(Msg::SearchResultsReady {
        generation,
        root: home.path().to_path_buf(),
        query: "nothing".into(),
        hits: Vec::new(),
        finished: true,
    });
    let page = |app: &crate::App| {
        english(|| match search_empty(&app.model) {
            SearchEmpty::NoMatches {
                title,
                description,
                actions,
            } => (
                crate::i18n::unisolated(&title),
                crate::i18n::unisolated(&description),
                actions,
            ),
            SearchEmpty::Searching => panic!("the walk finished"),
        })
    };
    assert_eq!(
        page(&app),
        (
            "No results for “nothing”".to_owned(),
            "Searched Home and its subfolders.".to_owned(),
            vec![WidenSearch::ShowHidden]
        )
    );

    let _ = app.update(Msg::SetFilterType(SearchFilterType::Image));
    assert_eq!(
        page(&app).2,
        [WidenSearch::ClearFilters, WidenSearch::ShowHidden]
    );
    let _ = app.update(Msg::ClearSearchFilters);
    assert_eq!(app.model.search_filter_type, SearchFilterType::Any);

    let _ = app.update(Msg::SetSearchScope(false));
    assert_eq!(
        page(&app),
        (
            "No results for “nothing”".to_owned(),
            "Only Home was searched.".to_owned(),
            vec![WidenSearch::SearchSubfolders]
        )
    );
}

#[test]
fn opening_search_keeps_listing_the_folder_until_a_query_is_typed() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["notes.txt", "photo.png"] {
        std::fs::write(dir.path().join(name), []).unwrap();
    }
    std::fs::create_dir(dir.path().join("Documents")).unwrap();
    let (mut app, _) = crate::App::new_with_start_directory(
        crate::PersistenceRoots::disarmed(),
        false,
        Some(dir.path().to_path_buf()),
    );
    app.model
        .set_entries(crate::services::read_directory(dir.path()).unwrap());
    let listed = |app: &crate::App| {
        let mut names: Vec<_> = app
            .model
            .projected_entries()
            .into_iter()
            .map(|entry| entry.name.clone())
            .collect();
        names.sort();
        names
    };
    let folder = listed(&app);
    assert_eq!(folder.len(), 3);

    let _ = app.update(Msg::ToggleSearch);
    assert_eq!(app.model.search_scope, SearchScope::Everywhere);
    assert_eq!(listed(&app), folder);

    let _ = app.update(Msg::SetFilterType(SearchFilterType::Image));
    assert_eq!(listed(&app), ["photo.png"]);
    let _ = app.update(Msg::SetFilterType(SearchFilterType::Audio));
    assert!(listed(&app).is_empty());
    let page = english(|| search_empty(&app.model));
    let SearchEmpty::NoMatches { title, actions, .. } = page else {
        panic!("a filtered listing is not a walk");
    };
    assert_eq!(
        crate::i18n::unisolated(&title),
        "No items match the filters"
    );
    assert_eq!(actions, [WidenSearch::ClearFilters]);
    let _ = app.update(Msg::ClearSearchFilters);
    assert_eq!(listed(&app), folder);

    // Clearing a query returns to the folder rather than its stale hits.
    let _ = app.update(Msg::SearchChanged("zzz".into()));
    let generation = app.model.search_generation;
    let _ = app.update(Msg::SearchResultsReady {
        generation,
        root: dir.path().to_path_buf(),
        query: "zzz".into(),
        hits: Vec::new(),
        finished: true,
    });
    assert!(listed(&app).is_empty());
    let _ = app.update(Msg::SearchChanged(String::new()));
    assert_eq!(listed(&app), folder);
}

#[test]
fn extending_a_search_preserves_stable_ties_and_filtered_rows() {
    use crate::model::{EntrySource, FileEntryProvider, ProjectionPolicy, SortKey};
    let root = tempfile::tempdir().unwrap();
    let mut model = crate::model::Model::new(root.path().to_owned());
    model.search_active = true;
    model.search_scope = SearchScope::Everywhere;
    model.search_query = "report".into();
    let entries: Vec<_> = (0..700)
        .map(|i| FileEntry {
            name: format!("report{}.txt", 700 - i),
            path: root.path().join(i.to_string()),
            kind: crate::model::EntryKind::File,
            size: i % 3,
            modified: None,
            is_hidden: i % 7 == 0,
            mime: "text/plain".into(),
        })
        .collect();
    for key in [SortKey::Size, SortKey::Name] {
        model.sort_key = key;
        let policy = ProjectionPolicy::from_model(&model);
        let first = FileEntryProvider::build(
            &entries[..350],
            EntrySource::Search,
            &policy,
            &FileEntryProvider::default(),
        );
        let merged = FileEntryProvider::build_with_prefix(
            &entries,
            EntrySource::Search,
            &policy,
            &first,
            first.search_prefix(&policy),
        );
        let full = FileEntryProvider::build(&entries, EntrySource::Search, &policy, &first);
        assert_eq!(merged.rows, full.rows);
        assert_eq!(merged.indices, full.indices);
    }
}
