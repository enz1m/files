use super::*;

pub(crate) fn classify_event_with_status(
    event: &iced::Event,
    status: iced::event::Status,
    window: iced::window::Id,
) -> Option<Msg> {
    if let Some(traversal) = enzui_core::focus::traversal_from_event(event, status) {
        return Some(match traversal {
            Traversal::Next => Msg::FocusNext,
            Traversal::Previous => Msg::FocusPrevious,
        });
    }

    match event {
        // Mapped to `Noop` rather than dropped; see `subscription`.
        iced::Event::Window(iced::window::Event::Opened { .. }) => Some(Msg::Noop),
        // Carries the window id so the reducer can tell preview resizes apart.
        iced::Event::Window(iced::window::Event::Resized(size)) => {
            Some(Msg::WindowResized(window, *size))
        }
        iced::Event::Window(iced::window::Event::Rescaled(scale)) => {
            Some(Msg::WindowRescaled(window, *scale))
        }
        // Drag-to-pin: hover arms the sidebar drop state, a drop pins, and
        // leaving clears it. These are the only drop events iced exposes.
        iced::Event::Window(iced::window::Event::FileHovered(path)) => {
            Some(Msg::PinDragHover(path.clone()))
        }
        iced::Event::Window(iced::window::Event::FileDropped(path)) => {
            Some(Msg::PinDrop(path.clone()))
        }
        iced::Event::Window(iced::window::Event::FilesHoveredLeft) => Some(Msg::PinDragLeave),
        iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left))
            if status == iced::event::Status::Ignored =>
        {
            Some(Msg::ClearFocus(window))
        }
        iced::Event::Keyboard(key @ iced::keyboard::Event::KeyPressed { repeat: false, .. })
            if status == iced::event::Status::Ignored
                && enzui_core::context_menu::opens_context_menu(key) =>
        {
            Some(Msg::WindowContextMenu(window))
        }
        // No app-wide Escape arm: the context-menu host claims Escape only
        // while presenting and reports it through the same funnel as an outside
        // press, and dialogs mounted above it receive Escape untouched.
        //
        // F1 is a navigation key like Tab, so it stays out of `keybindings`.
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(key),
            modifiers,
            repeat: false,
            ..
        }) if status == iced::event::Status::Ignored
            && !modifiers.control()
            && !modifiers.alt()
            && !modifiers.logo()
            && matches!(
                key,
                iced::keyboard::key::Named::ArrowLeft
                    | iced::keyboard::key::Named::ArrowRight
                    | iced::keyboard::key::Named::ArrowUp
                    | iced::keyboard::key::Named::ArrowDown
            ) =>
        {
            let direction = match key {
                iced::keyboard::key::Named::ArrowLeft => model::SelectionDirection::Left,
                iced::keyboard::key::Named::ArrowRight => model::SelectionDirection::Right,
                iced::keyboard::key::Named::ArrowUp => model::SelectionDirection::Up,
                iced::keyboard::key::Named::ArrowDown => model::SelectionDirection::Down,
                _ => unreachable!(),
            };
            Some(Msg::MoveSelection {
                direction,
                extend: modifiers.shift(),
            })
        }
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter),
            modifiers,
            repeat: false,
            ..
        }) if status == iced::event::Status::Ignored && modifiers.is_empty() => {
            Some(Msg::OpenSelection(window))
        }
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            modifiers,
            repeat: false,
            ..
        }) if status == iced::event::Status::Ignored
            && !modifiers.control()
            && !modifiers.alt()
            && !modifiers.logo()
            && !modifiers.shift() =>
        {
            Some(Msg::CloseSearch)
        }
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::F1),
            ..
        }) => Some(Msg::OpenShortcuts),
        iced::Event::Keyboard(ke @ iced::keyboard::Event::KeyPressed { .. })
            if status == iced::event::Status::Ignored =>
        {
            keybindings::dispatch(ke)
                .map(|action| {
                    Msg::ShellShortcut(Box::new(match action {
                        keybindings::FilesAction::SelectMatching => Msg::OpenSelectMatching,
                        keybindings::FilesAction::Copy => Msg::CopySelection,
                        keybindings::FilesAction::Cut => Msg::CutSelection,
                        keybindings::FilesAction::Paste => Msg::PasteShortcut,
                        keybindings::FilesAction::MoveTo => Msg::BeginMoveSelectionToFolder,
                        keybindings::FilesAction::CopyTo => Msg::BeginCopySelectionToFolder,
                        keybindings::FilesAction::SelectAll => Msg::SelectAll,
                        keybindings::FilesAction::ToggleHidden => Msg::ToggleHidden,
                        keybindings::FilesAction::LocationBar => Msg::BeginPathEdit,
                        keybindings::FilesAction::Search => Msg::ToggleSearch,
                        keybindings::FilesAction::Rename => Msg::BeginBulkRename,
                        keybindings::FilesAction::Properties => Msg::PropertiesShortcut,
                        keybindings::FilesAction::Preview => Msg::PreviewSelection(window),
                        keybindings::FilesAction::Refresh => Msg::Refresh,
                        keybindings::FilesAction::GoBack => Msg::GoBack,
                        keybindings::FilesAction::GoForward => Msg::GoForward,
                        keybindings::FilesAction::GoUp => Msg::GoUp,
                        keybindings::FilesAction::NewFolder => Msg::NewFolder,
                        keybindings::FilesAction::NewWindow => Msg::NewWindow(None),
                        keybindings::FilesAction::NewFile => Msg::NewFile,
                        keybindings::FilesAction::MoveToTrash => Msg::TrashSelection,
                        keybindings::FilesAction::AskPermanentDelete => Msg::AskPermanentDelete,
                        keybindings::FilesAction::Undo => Msg::UndoLastOperation,
                        keybindings::FilesAction::Redo => Msg::RedoLastUndone,
                        keybindings::FilesAction::ZoomIn => {
                            Msg::Zoom(enzui_core::zoom_levels::ZoomStep::In)
                        }
                        keybindings::FilesAction::ZoomOut => {
                            Msg::Zoom(enzui_core::zoom_levels::ZoomStep::Out)
                        }
                        keybindings::FilesAction::ZoomReset => {
                            Msg::Zoom(enzui_core::zoom_levels::ZoomStep::Reset)
                        }
                        keybindings::FilesAction::NewTab => Msg::NewTab,
                        keybindings::FilesAction::CloseTab => Msg::CloseTab(None),
                        keybindings::FilesAction::NextTab => Msg::NextTab,
                        keybindings::FilesAction::PreviousTab => Msg::PreviousTab,
                    }))
                })
                .or_else(|| {
                    type_ahead_char(ke).map(|ch| Msg::ShellShortcut(Box::new(Msg::TypeAhead(ch))))
                })
        }
        _ => None,
    }
}

// The printable character a key press types, for type-ahead.
//
// Only unclaimed plain or Shift-typed presses count, so Ctrl/Alt/Super chords
// stay shortcuts.
pub(crate) fn type_ahead_char(event: &iced::keyboard::Event) -> Option<char> {
    let iced::keyboard::Event::KeyPressed {
        text: Some(text),
        modifiers,
        ..
    } = event
    else {
        return None;
    };
    if modifiers.control() || modifiers.alt() || modifiers.logo() {
        return None;
    }
    let mut chars = text.chars();
    let ch = chars.next()?;
    (chars.next().is_none() && !ch.is_control()).then_some(ch)
}

// Visual-QA boot preparation; opens the capture window only after fixture
// thumbnails resolve.
pub(crate) fn prepare_capture(
    path: PathBuf,
    cache_roots: Option<std::sync::Arc<private_data::ThumbnailNestedRoots>>,
) -> impl std::future::Future<
    Output = (
        Result<Vec<model::FileEntry>, String>,
        Vec<thumbnail::Outcome>,
    ),
> + Send
+ 'static {
    crate::shell_work::run(move || {
        crate::icon::initialize();
        let entries = match services::read_directory(&path) {
            Ok(entries) => entries,
            Err(error) => return (Err(error.to_string()), Vec::new()),
        };
        let thumbnails = entries
            .iter()
            .filter(|entry| thumbnail::eligible(&entry.path, &entry.mime, entry.size))
            .filter_map(|entry| {
                thumbnail::stamp(entry.path.clone(), entry.modified, entry.size).map(|stamp| {
                    thumbnail::Request {
                        stamp,
                        mime: entry.mime.clone(),
                        size: thumbnail::NORMAL_SIZE,
                        quick: false,
                    }
                })
            })
            .map(|request| thumbnail::load(request, cache_roots.clone(), &|| false))
            .collect();
        (Ok(entries), thumbnails)
    })
}

// Capture mtime before listing so a later check can detect concurrent entry changes.
pub(crate) async fn load_prepared_dir(
    path: PathBuf,
    policy: model::ProjectionPolicy,
    mut preview: Option<iced::futures::channel::oneshot::Sender<Vec<model::FileEntry>>>,
) -> (
    Option<std::time::SystemTime>,
    bool,
    Result<(Vec<model::FileEntry>, model::FileEntryProvider), String>,
) {
    let mut retry_delays = [200, 500, 1000, 2000].into_iter();
    // Mounts outside the home folder can return after startup.
    let mut missing_retries = if path.starts_with(services::home_dir()) {
        1
    } else {
        usize::MAX
    };
    loop {
        let path = path.clone();
        let policy = policy.clone();
        let first = preview.take();
        let (mtime, result) =
            crate::shell_work::run_cancellable(crate::shell_work::Pool::Listing, move |_| {
                crate::icon::initialize();
                let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                let result = services::read_directory_with_preview(&path, |entries| {
                    if let Some(first) = first {
                        let _ = first.send(entries.to_vec());
                    }
                })
                .map(|entries| {
                    let provider = model::FileEntryProvider::build(
                        &entries,
                        model::EntrySource::Directory,
                        &policy,
                        &model::FileEntryProvider::default(),
                    );
                    (entries, provider)
                });
                (mtime, result)
            })
            .await;
        let missing = result
            .as_ref()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        if result.as_ref().is_err_and(retryable_listing_error)
            && (!missing || missing_retries > 0)
            && let Some(milliseconds) = retry_delays.next()
        {
            if missing {
                missing_retries -= 1;
            }
            crate::shell_work::delay(std::time::Duration::from_millis(milliseconds)).await;
        } else {
            let result = result.map_err(|error| {
                if missing {
                    crate::i18n::tr("This folder no longer exists.").to_owned()
                } else {
                    services::first_line(&error)
                }
            });
            return (mtime, missing, result);
        }
    }
}

fn retryable_listing_error(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        error.kind(),
        NotFound
            | Interrupted
            | WouldBlock
            | TimedOut
            | NotConnected
            | ConnectionAborted
            | ConnectionReset
            | HostUnreachable
            | NetworkDown
            | NetworkUnreachable
    ) || matches!(
        error.raw_os_error(),
        Some(libc::EIO | libc::ESTALE | libc::EREMOTEIO)
    )
}

pub(crate) fn load_drives() -> impl std::future::Future<Output = Vec<model::Drive>> + Send + 'static
{
    crate::shell_work::run(services::list_drives)
}

pub(crate) fn clean_unfinished_copies() -> Task<Msg> {
    Task::perform(
        crate::shell_work::run(services::recover_copy_stages),
        |()| Msg::Noop,
    )
}

// Lists home Trash and admitted mount-local Trash directories off the render
// thread with a bounded, nofollow scan. Each entry carries the descriptor-bound
// authority that later restore and permanent delete check.
pub(crate) fn load_trash(
    home_data_dir: PathBuf,
    authority: Option<private_data::TrashRootAuthority>,
) -> impl std::future::Future<Output = crate::trash::TrashListing> + Send + 'static {
    crate::shell_work::run(move || crate::trash::list_trash_with_mounts(&home_data_dir, authority))
}

pub(crate) fn plan_trash_restore(
    entry: crate::trash::TrashEntry,
) -> impl std::future::Future<Output = Result<crate::conflict::PastePlan, String>> + Send + 'static
{
    crate::shell_work::run(move || crate::services::plan_trash_restore(&entry))
}

// Restore to a free original path without ever replacing a race-created file.
pub(crate) fn restore_trash_entry(
    entry: crate::trash::TrashEntry,
) -> impl std::future::Future<Output = Result<(), String>> + Send + 'static {
    crate::shell_work::run(move || {
        let name = entry.name.clone();
        crate::trash::restore_without_replacing(&entry).map_err(|e| {
            crate::i18n::format(
                "files-could-not-restore-name-e-9d89703e",
                &[("name", (name).clone()), ("e", (e).to_string())],
            )
        })
    })
}

// Applies the batch in order up to the first entry that is refused. Returns
// the entries with the number applied, so the reply can route each one back
// to the right stack.
pub(crate) fn apply_journal_entries(
    direction: journal::JournalDirection,
    mut entries: Vec<journal::JournalEntry>,
) -> impl std::future::Future<Output = (Vec<journal::JournalEntry>, usize, journal::InverseResult)>
+ Send
+ 'static {
    crate::shell_work::run(move || {
        let mut result = journal::InverseResult::Applied;
        let mut applied = 0;
        for entry in &mut entries {
            let op = match direction {
                journal::JournalDirection::Undo => journal::compute_inverse(entry),
                journal::JournalDirection::Redo => journal::compute_redo(entry),
            };
            result = journal::apply_inverse(&op);
            if result != journal::InverseResult::Applied {
                break;
            }
            journal::adopt_landed_identity(entry, direction);
            applied += 1;
        }
        (entries, applied, result)
    })
}

// Precedence: unavailable > iterator failed > either cap reached >
// refused metadata. `None` means the scan retained everything it saw.
pub(crate) fn classify_trash_incomplete(
    listing: &crate::trash::TrashListing,
) -> Option<model::TrashListingIncomplete> {
    if listing.unavailable {
        return Some(model::TrashListingIncomplete::Unavailable);
    }
    if listing.iterator_failed {
        return Some(model::TrashListingIncomplete::IteratorFailed);
    }
    if listing.entry_cap_reached {
        return Some(model::TrashListingIncomplete::EntryCapReached);
    }
    if listing.candidate_cap_reached {
        return Some(model::TrashListingIncomplete::CandidateCapReached);
    }
    if listing.refused_metadata > 0 {
        return Some(model::TrashListingIncomplete::RefusedMetadata(
            listing.refused_metadata,
        ));
    }
    None
}

pub(crate) fn trash_listing_warning(
    state: Option<&model::TrashListingIncomplete>,
) -> Option<String> {
    match state {
        None => None,
        Some(model::TrashListingIncomplete::Unavailable) => {
            Some(crate::i18n::tr("Trash listing is unavailable").to_owned())
        }
        Some(model::TrashListingIncomplete::IteratorFailed) => Some(
            crate::i18n::tr("Trash listing skipped entries the directory iterator refused")
                .to_owned(),
        ),
        Some(model::TrashListingIncomplete::EntryCapReached) => Some(crate::i18n::format(
            "files-trash-listing-was-truncated-at-entries-309ef37f",
            &[(
                "arg0",
                (crate::trash::MAX_RETAINED_TRASH_ENTRIES).to_string(),
            )],
        )),
        Some(model::TrashListingIncomplete::CandidateCapReached) => Some(crate::i18n::format(
            "files-trash-listing-stopped-after-directory-candidates-ee286e34",
            &[("arg0", (crate::trash::MAX_CANDIDATES_SCANNED).to_string())],
        )),
        Some(model::TrashListingIncomplete::RefusedMetadata(n)) if *n == 1 => {
            Some(crate::i18n::tr("Trash listing: 1 entry has refused metadata").to_owned())
        }
        Some(model::TrashListingIncomplete::RefusedMetadata(n)) => Some(crate::i18n::format(
            "files-trash-listing-n-entries-have-refused-52d31b7a",
            &[("n", (n).to_string())],
        )),
    }
}

// freedesktop trash layout: `<trash>/files/NAME` <->
// `<trash>/info/NAME.trashinfo`.
pub(crate) fn trashinfo_path_of(trashed_path: &std::path::Path) -> std::path::PathBuf {
    let name = trashed_path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    let files_dir = trashed_path.parent();
    let trash_root = files_dir.and_then(|d| d.parent());
    match trash_root {
        Some(root) => {
            let mut info_name = std::ffi::OsString::from(&name);
            info_name.push(".trashinfo");
            root.join("info").join(info_name)
        }
        None => {
            let mut p = trashed_path.to_path_buf();
            let mut n = std::ffi::OsString::from(&name);
            n.push(".trashinfo");
            p.set_file_name(n);
            p
        }
    }
}

// One bounded, path-free warning per batch with per-reason counts, including
// batches whose forward op landed but whose Undo entry could not be built.
#[derive(Default, Debug)]
pub(crate) struct JournalAdmissionTally {
    admitted: usize,
    too_large: usize,
    identity_exhausted: usize,
    undo_in_flight: usize,
    capture_unavailable: usize,
}

impl JournalAdmissionTally {
    pub(crate) fn observe(&mut self, outcome: Result<journal::JournalId, journal::AdmissionError>) {
        match outcome {
            Ok(_) => self.admitted = self.admitted.saturating_add(1),
            Err(journal::AdmissionError::MetadataTooLarge { .. }) => {
                self.too_large = self.too_large.saturating_add(1);
            }
            Err(journal::AdmissionError::IdentityExhausted) => {
                self.identity_exhausted = self.identity_exhausted.saturating_add(1);
            }
            Err(journal::AdmissionError::UndoInFlight) => {
                self.undo_in_flight = self.undo_in_flight.saturating_add(1);
            }
        }
    }

    // Pre-record custody capture failed; forward op still landed.
    pub(crate) fn note_capture_unavailable(&mut self) {
        self.capture_unavailable = self.capture_unavailable.saturating_add(1);
    }

    pub(crate) fn touched(&self) -> bool {
        self.admitted
            + self.too_large
            + self.identity_exhausted
            + self.undo_in_flight
            + self.capture_unavailable
            > 0
    }

    // Precedence: Undo-in-flight > identity-exhausted > per-item causes.
    pub(crate) fn warning_for(&self, kind: &'static str) -> Option<String> {
        if self.undo_in_flight > 0 {
            return Some(crate::i18n::format(
                "files-kind-completed-but-undo-history-was-157e838d",
                &[("kind", (kind).to_owned())],
            ));
        }
        if self.identity_exhausted > 0 {
            let per_item = self.too_large.saturating_add(self.capture_unavailable);
            return Some(match per_item {
                0 => crate::i18n::format(
                    "files-kind-completed-undo-history-is-unavailable-a6fe218a",
                    &[("kind", (kind).to_owned())],
                ),
                n => crate::i18n::format(
                    "files-kind-completed-for-n-items-the-a0b233ad",
                    &[("kind", (kind).to_owned()), ("n", (n).to_string())],
                ),
            });
        }
        match (self.too_large, self.capture_unavailable) {
            (0, 0) => None,
            (1, 0) => Some(crate::i18n::format(
                "files-kind-completed-too-large-to-add-c8cb490c",
                &[("kind", (kind).to_owned())],
            )),
            (n, 0) => Some(crate::i18n::format(
                "files-kind-completed-for-n-items-some-344778ec",
                &[("kind", (kind).to_owned()), ("n", (n).to_string())],
            )),
            (0, 1) => Some(crate::i18n::format(
                "files-kind-completed-undo-is-unavailable-for-67f493bc",
                &[("kind", (kind).to_owned())],
            )),
            (0, n) => Some(crate::i18n::format(
                "files-kind-completed-undo-is-unavailable-for-688b23ad",
                &[("kind", (kind).to_owned()), ("n", (n).to_string())],
            )),
            (t, u) => {
                let total = t.saturating_add(u);
                Some(crate::i18n::format(
                    "files-kind-completed-undo-is-unavailable-for-895cad78",
                    &[("kind", (kind).to_owned()), ("total", (total).to_string())],
                ))
            }
        }
    }
}

fn shown_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

// What the blocked Undo or Redo of `op` could not do.
pub(crate) fn describe_blocked(op: &journal::OpRecord, undo: bool) -> String {
    let (id, name, to) = match (op, undo) {
        (journal::OpRecord::Rename { src, dst, .. }, true) => {
            ("files-blocked-rename-back", dst, Some(src))
        }
        (journal::OpRecord::Rename { src, dst, .. }, false) => {
            ("files-blocked-rename-again", src, Some(dst))
        }
        (journal::OpRecord::Trash { origin, .. }, true) => {
            ("files-blocked-bring-back", origin, None)
        }
        (journal::OpRecord::Trash { origin, .. }, false) => {
            ("files-blocked-trash-again", origin, None)
        }
        (journal::OpRecord::Move { dst, .. }, true) => ("files-blocked-move-back", dst, None),
        (journal::OpRecord::Move { src, .. }, false) => ("files-blocked-move-again", src, None),
        (journal::OpRecord::Copy { dst, .. }, _) => ("files-blocked-remove-copy", dst, None),
        (journal::OpRecord::Replace { dst, .. }, true) => ("files-blocked-unreplace", dst, None),
        (journal::OpRecord::Replace { dst, .. }, false) => {
            ("files-blocked-replace-again", dst, None)
        }
    };
    let mut values = vec![("name", shown_name(name))];
    values.extend(to.map(|to| ("to", shown_name(to))));
    crate::i18n::format(id, &values)
}

// Names files and folders but never file bytes.
pub(crate) fn describe_conflict(conflict: &journal::InverseConflict) -> String {
    let in_folder = |id, path: &Path| {
        let folder = path.parent().map(shown_name).unwrap_or_default();
        crate::i18n::format(id, &[("name", shown_name(path)), ("folder", folder)])
    };
    match conflict {
        journal::InverseConflict::IdentityChanged {
            path, actual: None, ..
        } => in_folder("files-conflict-gone", path),
        journal::InverseConflict::IdentityChanged { path, .. } => {
            in_folder("files-conflict-other-file", path)
        }
        journal::InverseConflict::DestinationOccupied { to } => {
            in_folder("files-conflict-name-taken", to)
        }
        journal::InverseConflict::RollbackUncertain { at, .. } => {
            in_folder("files-conflict-changed-meanwhile", at)
        }
        journal::InverseConflict::TrashMetadataRetireFailed { .. } => {
            crate::i18n::format("files-conflict-trash-record-stuck", &[])
        }
        journal::InverseConflict::TrashMetadataTwinChanged { .. } => {
            crate::i18n::format("files-conflict-trash-record-changed", &[])
        }
        journal::InverseConflict::TrashUndoSettlementUncertain { .. } => {
            crate::i18n::format("files-conflict-trash-still-listed", &[])
        }
        journal::InverseConflict::TrashMetadataPublishOccupied { .. } => {
            crate::i18n::format("files-conflict-trash-record-taken", &[])
        }
        journal::InverseConflict::TrashMetadataPublishFailed { .. }
        | journal::InverseConflict::TrashRefused { .. } => {
            crate::i18n::format("files-conflict-trash-not-writable", &[])
        }
        journal::InverseConflict::TrashPublishSettlementUncertain { .. } => {
            crate::i18n::format("files-conflict-trash-not-listed", &[])
        }
        journal::InverseConflict::ParentUnavailable { parent } => crate::i18n::format(
            "files-conflict-folder-gone",
            &[("folder", shown_name(parent))],
        ),
        journal::InverseConflict::TrashItemUnavailable { .. } => {
            crate::i18n::format("files-conflict-not-in-trash", &[])
        }
    }
}

// Removes the orphaned `.trashinfo` twin after the conflict executor moved
// the payload.
pub(crate) fn finalize_conflict_restore(
    entry: crate::trash::TrashEntry,
) -> impl std::future::Future<Output = Result<(), String>> + Send + 'static {
    crate::shell_work::run(move || {
        if entry.trashed_path.exists() {
            return Err(crate::i18n::format(
                "files-could-not-restore-c161af19",
                &[("arg0", (entry.name))],
            ));
        }
        let _ = std::fs::remove_file(&entry.info_path);
        Ok(())
    })
}

// Permanently delete captured Trash entries and their metadata twins off the
// render thread. Used by both delete-one and Empty Trash after confirmation.
pub(crate) fn delete_trash_selection(
    entries: Vec<crate::trash::TrashEntry>,
) -> impl std::future::Future<Output = crate::trash::PermanentDeleteOutcome> + Send + 'static {
    crate::shell_work::run(move || crate::trash::delete_trash_entries(&entries))
}

pub(crate) fn unmount_drive(
    service: services::UnmountService,
    mount: PathBuf,
    cancel: CancelToken,
) -> impl std::future::Future<Output = Result<PathBuf, String>> + Send + 'static {
    crate::shell_work::run(move || service.unmount(&mount, &cancel))
}

pub(crate) fn new_folder(
    dir: PathBuf,
) -> impl std::future::Future<Output = Result<PathBuf, String>> + Send + 'static {
    crate::shell_work::run(move || services::create_folder(&dir))
}

pub(crate) fn new_file(
    dir: PathBuf,
) -> impl std::future::Future<Output = Result<PathBuf, String>> + Send + 'static {
    crate::shell_work::run(move || services::create_file(&dir))
}

pub(crate) fn trash_selection(
    sources: Vec<PathBuf>,
    home_data_dir: PathBuf,
) -> impl std::future::Future<Output = crate::trash::TrashOutcome> + Send + 'static {
    crate::shell_work::run(move || crate::trash::trash_batch_with(&sources, &home_data_dir))
}

pub(crate) fn permanent_delete_selection(
    sources: Vec<PathBuf>,
) -> impl std::future::Future<Output = crate::trash::PermanentDeleteOutcome> + Send + 'static {
    crate::shell_work::run(move || crate::trash::permanent_delete_batch(&sources))
}

// Walks a directory tree off the render thread for the Properties Total Size.
pub(crate) fn recursive_size(
    path: PathBuf,
) -> impl std::future::Future<Output = (u64, usize)> + Send + 'static {
    crate::shell_work::run(move || services::recursive_folder_size(&path))
}

// Walks a subtree on the background pool for `SearchScope::Everywhere` after
// `settle`, streaming batches of hits and then `None` once the walk ends.
// Dropping the stream (an aborted task, a superseded search) cancels the walk.
pub(crate) fn recursive_search(
    root: PathBuf,
    needle: String,
    include_hidden: bool,
    settle: std::time::Duration,
) -> impl iced::futures::Stream<Item = Option<Vec<model::FileEntry>>> + Send + 'static {
    use iced::futures::{SinkExt, StreamExt};
    iced::stream::channel(
        2,
        move |mut output: iced::futures::channel::mpsc::Sender<Option<Vec<model::FileEntry>>>| async move {
            crate::shell_work::delay(settle).await;
            let (hits, mut received) = iced::futures::channel::mpsc::unbounded();
            let walk = crate::shell_work::run_cancellable(
                crate::shell_work::Pool::Background,
                move |cancelled| {
                    services::recursive_search(
                        &root,
                        &needle,
                        include_hidden,
                        cancelled,
                        &mut |batch| hits.unbounded_send(batch).is_ok(),
                    )
                },
            );
            let mut forwarded = output.clone();
            let forward = async move {
                while let Some(batch) = received.next().await {
                    if forwarded.send(Some(batch)).await.is_err() {
                        break;
                    }
                }
            };
            iced::futures::future::join(walk, forward).await;
            let _ = output.send(None).await;
        },
    )
}

pub(crate) fn apply_renames(
    operations: Vec<(PathBuf, PathBuf)>,
) -> impl std::future::Future<Output = services::BulkRenameOutcome> + Send + 'static {
    crate::shell_work::run(move || services::apply_bulk_rename(&operations))
}

// Queries the default application and all installed handlers off-thread;
// both results are kept independently.
pub(crate) fn query_mime_applications(
    query: mime_query::MimeQueryHandle,
    mime: String,
    generation: u64,
    process_cancel: CancelToken,
    scan_cancel: network::OperationCancel,
) -> Task<Msg> {
    let result_mime = mime.clone();
    Task::perform(
        crate::shell_work::run(move || {
            mime_query::query(query.as_ref(), &mime, &process_cancel, &scan_cancel)
        }),
        move |outcome| Msg::OpenWithQueried {
            generation,
            mime: result_mime,
            outcome,
        },
    )
}

pub(crate) fn plan_paste(
    sources: Vec<PathBuf>,
    dest_dir: PathBuf,
    copy: bool,
    cancel: Option<CancelToken>,
) -> impl std::future::Future<Output = conflict::PastePlan> + Send + 'static {
    crate::shell_work::run(move || {
        let mode = if copy {
            conflict::ClipMode::Copy
        } else {
            conflict::ClipMode::Cut
        };
        services::plan_paste(&sources, &dest_dir, mode, cancel.as_ref())
    })
}

fn transfer_scope() -> enzui_services::process_transport::BackgroundScope {
    enzui_services::process_transport::BackgroundScope::worker("files-copy")
}

fn transfer_entry_count(
    path: &Path,
    progress: &services::CopyProgress<'_>,
) -> std::io::Result<u64> {
    let mut count = 1u64;
    for entry in std::fs::read_dir(path)? {
        progress.check()?;
        let entry = entry?;
        let entries = if entry.file_type()?.is_dir() {
            transfer_entry_count(&entry.path(), progress)?
        } else {
            1
        };
        count = count.saturating_add(entries);
    }
    Ok(count)
}

fn perform_transfer(
    src: &Path,
    dst: &Path,
    choice: conflict::ConflictChoice,
    mode: conflict::ClipMode,
    progress: &mut services::CopyProgress<'_>,
) -> conflict::ItemOutcome {
    #[cfg(test)]
    transfer_priority::record(dst);
    services::perform_conflict_choice_with_progress(src, dst, choice, mode, progress)
}

// Builds the complete paste queue on Files' bounded shell worker pool.
//
// Free destinations are copied or moved before conflicts are returned, on a
// thread at the background nice level. Shell publication settles on the
// worker before the UI receives the queue.
pub(crate) fn open_paste_queue(
    dest_dir: PathBuf,
    mode: conflict::ClipMode,
    mut plan: conflict::PastePlan,
    mut status: Option<shell_activity::Transfer>,
    report: impl FnMut(Option<f32>) + Send + 'static,
    control: Option<(CancelToken, std::sync::Arc<crate::activity::ShareWait>)>,
) -> impl std::future::Future<Output = Box<conflict::ConflictQueue>> + Send + 'static {
    crate::shell_work::run(move || {
        let (cancel, share) = control.map(|(c, s)| (Some(c), s)).unwrap_or_default();
        let is_cancelled = || cancel.as_ref().is_some_and(CancelToken::is_terminal);
        let mut queue =
            enzui_services::process_transport::run_on_lowered_thread(&transfer_scope(), || {
                let cancelled = cancel.as_ref().map(|_| &is_cancelled as &dyn Fn() -> bool);
                // Ask before the first write. Even statfs can fail during an outage.
                share.network.store(
                    cancel.is_some() && enzui_core::background_io::is_network_filesystem(&dest_dir),
                    std::sync::atomic::Ordering::Relaxed,
                );
                let folders = std::mem::take(&mut plan.copy_folders);
                let total = (plan.clear.len() + plan.conflicts.len() + plan.refused.len()) as f32;
                let mut completed = 0.0;
                let mut last_report = None::<std::time::Instant>;
                let report = std::cell::RefCell::new(report);
                let waited = std::cell::Cell::new(false);
                let mut copies = (plan.clear.len() > 1)
                    .then(|| services::SmallCopies::new(&dest_dir, mode).ok())
                    .flatten();
                if let Some(batch) = &mut copies {
                    batch.set_share(std::sync::Arc::clone(&share));
                }
                let mut queue = conflict::ConflictQueue::from_plan_with_following(
                    dest_dir,
                    mode,
                    plan,
                    &mut |src, dst, choice, mode, following| {
                        let count = folders
                            .contains(dst)
                            .then(|| {
                                transfer_entry_count(
                                    src,
                                    &services::CopyProgress::new(cancelled, &mut || {}),
                                )
                                .ok()
                            })
                            .flatten();
                        let last = std::cell::Cell::new(None);
                        let waiting = |now: bool| {
                            if !now {
                                if waited.take() {
                                    (report.borrow_mut())(Some(completed / total));
                                }
                                return;
                            }
                            let state = Some((
                                share.writing.load(std::sync::atomic::Ordering::Relaxed),
                                share.paused(),
                            ));
                            if !waited.replace(true) || last.get() != state {
                                last.set(state);
                                (report.borrow_mut())(None);
                            }
                        };
                        let mut staged = 0u64;
                        let mut on_entry = || {
                            if let Some(count) = count {
                                staged += 1;
                                if last_report.is_none_or(|at| {
                                    at.elapsed() >= std::time::Duration::from_millis(125)
                                }) {
                                    // Keep progress below completion until the staged folder is published.
                                    let item = (staged as f32 / count as f32).min(0.99);
                                    let progress = (completed + item) / total;
                                    (report.borrow_mut())(Some(progress));
                                    waited.set(false);
                                    if let Some(status) = &status {
                                        status.copy_progress(progress);
                                    }
                                    last_report = Some(std::time::Instant::now());
                                }
                            }
                        };
                        let mut progress = services::CopyProgress::new(cancelled, &mut on_entry);
                        progress.waiting = Some(&waiting);
                        progress.share = std::sync::Arc::clone(&share);
                        let prepared = copies
                            .as_mut()
                            .and_then(|batch| batch.place(src, dst, following, &progress));
                        let outcome = prepared.unwrap_or_else(|| {
                            perform_transfer(src, dst, choice, mode, &mut progress)
                        });
                        if outcome.changed_destination() {
                            completed += 1.0;
                        }
                        let resumed = waited.take();
                        if resumed
                            || outcome.changed_destination()
                                && completed < total
                                && last_report.is_none_or(|at| {
                                    at.elapsed() >= std::time::Duration::from_millis(125)
                                })
                        {
                            (report.borrow_mut())(Some(completed / total));
                            last_report = Some(std::time::Instant::now());
                        }
                        if let Some(status) = &mut status {
                            status.performed(&outcome);
                        }
                        outcome
                    },
                );
                if let Some(batch) = copies {
                    batch.finish(&mut queue);
                }
                queue
            });
        if queue.is_open() && is_cancelled() {
            queue.cancel();
        }
        if let Some(status) = &status {
            status.settle(&queue);
        }
        Box::new(queue)
    })
}

pub(crate) fn resolve_conflict(
    mut queue: conflict::ConflictQueue,
    choice: conflict::ConflictChoice,
    mut status: Option<shell_activity::Transfer>,
    control: Option<(
        CancelToken,
        std::sync::Arc<crate::activity::ShareWait>,
        activity::PasteUpdates,
    )>,
) -> impl std::future::Future<Output = Box<conflict::ConflictQueue>> + Send + 'static {
    crate::shell_work::run(move || {
        if let Some(status) = &mut status {
            status.resume_from(&queue);
        }
        let (cancel, share, updates) = control
            .map(|(c, s, u)| (Some(c), s, Some(u)))
            .unwrap_or_default();
        let is_cancelled = || cancel.as_ref().is_some_and(CancelToken::is_terminal);
        enzui_services::process_transport::run_on_lowered_thread(&transfer_scope(), || {
            let cancelled = cancel.as_ref().map(|_| &is_cancelled as &dyn Fn() -> bool);
            let previous = std::cell::Cell::new((false, false));
            let fraction = queue.completed_items() as f32 / queue.planned.max(1) as f32;
            let waiting = |now: bool| {
                let state = (now, now && share.paused());
                if previous.replace(state) != state
                    && let Some(updates) = &updates
                {
                    let _ = updates.unbounded_send((!now).then_some(fraction));
                }
            };
            let mut steps = 0usize;
            let mut last = std::time::Instant::now();
            let completed = queue.completed_items();
            let mut report = || {
                steps += 1;
                if let Some(status) = &status
                    && last.elapsed() >= std::time::Duration::from_millis(125)
                {
                    // Staging and publication each contribute half. Only the final flush finishes the group.
                    let fraction =
                        (completed as f32 + steps as f32 * 0.5) / queue.planned.max(1) as f32;
                    status.copy_progress(fraction.min(0.999));
                    last = std::time::Instant::now();
                }
            };
            let mut progress = services::CopyProgress::new(cancelled, &mut report);
            progress.share = std::sync::Arc::clone(&share);
            progress.waiting = Some(&waiting);
            let mut batch = services::replace_batch(&queue, choice, &mut progress);
            if let Some(status) = &mut status {
                status.performed_many(batch.iter());
            }
            queue.resolve(choice, &mut |src, dst, choice, mode| {
                if let Some(outcome) = batch.pop_front() {
                    return outcome;
                }
                let mut on_entry = || {};
                let mut progress = services::CopyProgress::new(cancelled, &mut on_entry);
                progress.share = std::sync::Arc::clone(&share);
                progress.waiting = Some(&waiting);
                let outcome = perform_transfer(src, dst, choice, mode, &mut progress);
                if let Some(status) = &mut status {
                    status.performed(&outcome);
                }
                outcome
            });
            services::remove_emptied_merge_sources(&mut queue.merged_sources);
        });
        if queue.is_open() && is_cancelled() {
            queue.cancel();
        }
        if let Some(status) = &status {
            status.settle(&queue);
        }
        Box::new(queue)
    })
}

// What each transfer item's thread ran at, for the scheduling tests.
#[cfg(test)]
pub(crate) mod transfer_priority {
    use std::path::{Path, PathBuf};

    static OBSERVED: std::sync::Mutex<Vec<(PathBuf, i64)>> = std::sync::Mutex::new(Vec::new());

    pub(super) fn record(dst: &Path) {
        let nice = std::fs::read_to_string("/proc/thread-self/stat")
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(") ")?
                    .1
                    .split_whitespace()
                    .nth(16)?
                    .parse()
                    .ok()
            })
            .unwrap_or(i64::MIN);
        OBSERVED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((dst.to_path_buf(), nice));
    }
}
