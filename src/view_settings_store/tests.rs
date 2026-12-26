use super::*;
use enzui_core::atomic_state::StateRefusal;
use enzui_core::persist::{InMemoryBackend, LoadOutcome, PersistBackend};

fn sample() -> ViewSettings {
    let mut sort_overrides = BTreeMap::new();
    sort_overrides.insert(PathBuf::from("/home/u/proj"), (SortKey::Size, false));
    sort_overrides.insert(PathBuf::from("/tmp/with\ttab"), (SortKey::Modified, true));
    ViewSettings {
        view_mode: ViewMode::Grid,
        default_sort_key: SortKey::Kind,
        default_sort_ascending: false,
        sort_folders_first: false,
        show_hidden: true,
        colored_file_icons: false,
        list_zoom: 3,
        grid_zoom: 0,
        terminal_command: "foot --app-id=term".into(),
        folder_colors: crate::folder_colors::FolderColors::from_records(vec![
            crate::folder_colors::FolderColor {
                path: PathBuf::from("/home/u/with\ttab"),
                identity: crate::folder_colors::FolderIdentity {
                    dev: 2049,
                    ino: 77,
                    birth: Some((1_700_000_000, 5)),
                },
                color: enzui_theme::WorkspaceAccentKey::Rose,
            },
            crate::folder_colors::FolderColor {
                path: PathBuf::from("/home/u/old"),
                identity: crate::folder_colors::FolderIdentity {
                    dev: 2049,
                    ino: 78,
                    birth: None,
                },
                color: enzui_theme::WorkspaceAccentKey::Teal,
            },
        ]),
        tabs: vec![
            PathBuf::from("/home/u/proj"),
            PathBuf::from("/tmp/with\ttab"),
        ],
        active_tab: 1,
        single_click_open: true,
        auto_empty_trash: true,
        visible_columns: [false, true, false],
        grid_info: [true, false, true],
        sort_overrides,
    }
}

#[test]
fn future_version_is_a_write_blocking_header_refusal() {
    let backend = InMemoryBackend::new();
    backend
        .save_raw(
            FORMAT_ID,
            VERSION + 1,
            &sample().persist_serialize().unwrap(),
        )
        .unwrap();
    let store = store_over(backend);

    let outcome = store.load();

    assert!(matches!(
        outcome,
        LoadOutcome::Refused {
            fallback,
            reason: StateRefusal::UnexpectedHeader,
            ..
        } if fallback == ViewSettings::default()
    ));
    assert!(store.is_write_blocked());
}

fn store_over(backend: InMemoryBackend) -> Store<ViewSettings> {
    Store::new(backend, FORMAT_ID, VERSION)
}
