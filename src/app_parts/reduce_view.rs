// View, sort, dialogs, properties, and bulk-rename reducer arms.

use super::*;

// How the current view stacks rows, for keeping a row in place
// across a zoom: row `i` starts `lead + (i / columns) * pitch` down.
struct ZoomGeometry {
    columns: usize,
    pitch: f32,
    lead: f32,
}

impl ZoomGeometry {
    fn top(&self, index: usize) -> f32 {
        self.lead + (index / self.columns.max(1)) as f32 * self.pitch
    }
}

impl App {
    pub(crate) fn project_listing(&mut self, previous: Option<&str>) -> Task<Msg> {
        if let Some(work) = self.projection_work.take() {
            work.abort();
        }
        let policy = model::ProjectionPolicy::from_model(&self.model);
        let (source, kind) = if policy.recursive() {
            (&self.model.search_results, model::EntrySource::Search)
        } else {
            (&self.model.entries, model::EntrySource::Directory)
        };
        if kind == model::EntrySource::Directory
            && self
                .model
                .visible_provider
                .reuse_unfiltered(&policy, source.len())
        {
            return Task::none();
        }
        let retire = if self
            .model
            .visible_provider
            .rows
            .first()
            .is_some_and(|row| row.source != kind)
        {
            let old = std::mem::take(&mut self.model.visible_provider);
            Task::perform(crate::shell_work::run(move || drop(old)), |()| Msg::Noop)
        } else {
            Task::none()
        };
        if source.len() < 512 {
            if !previous.is_some_and(|query| self.model.refine_folder_query(query)) {
                self.model.refresh_visible_provider();
            }
            return retire;
        }
        let source = std::sync::Arc::clone(source);
        let cached = self.model.visible_provider.widths_only();
        let prefix = self.model.visible_provider.search_prefix(&policy);
        let (task, handle) = Task::perform(
            crate::shell_work::run_cancellable(crate::shell_work::Pool::Listing, move |_| {
                let provider = model::FileEntryProvider::build_with_prefix(
                    &source, kind, &policy, &cached, prefix,
                );
                Msg::ProjectionReady {
                    source,
                    policy,
                    provider: Box::new(provider),
                }
            }),
            |message| message,
        )
        .abortable();
        self.projection_work = Some(handle);
        Task::batch([task, retire])
    }

    // Steps the current view's zoom level, persists it, and keeps the anchor row
    // (the active row when visible, else the top row) at the same viewport height.
    pub(crate) fn view_zoom(&mut self, message: Msg) -> Task<Msg> {
        let Msg::Zoom(step) = message else {
            unreachable!("misrouted message in view_zoom");
        };
        if self.model.screen != Screen::Directory {
            return Task::none();
        }
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        let before = self.zoom_geometry();
        let scroll = match self.model.view_mode {
            model::ViewMode::List => self.model.list_scroll_y,
            model::ViewMode::Grid => self.model.grid_scroll_y,
        };
        let viewport =
            (self.window_height - enzui_widgets::title_bar::titlebar_height()).max(120.0);
        let active = self.model.selection.active().and_then(|path| {
            self.model
                .projected_entries()
                .iter()
                .position(|entry| &entry.path == path)
        });
        let first_visible = (((scroll - before.lead).max(0.0) / before.pitch.max(1.0)) as usize)
            * before.columns.max(1);
        let anchor = active
            .filter(|&index| {
                let top = before.top(index);
                top + before.pitch > scroll && top < scroll + viewport
            })
            .unwrap_or(first_visible);
        let offset = before.top(anchor) - scroll;

        if !self.model.zoom(step) {
            return Task::none();
        }
        let after = self.zoom_geometry();
        let restored = (after.top(anchor) - offset).max(0.0);
        match self.model.view_mode {
            model::ViewMode::List => self.model.list_scroll_y = restored,
            model::ViewMode::Grid => self.model.grid_scroll_y = restored,
        }
        self.persist_view_settings()
    }

    // The current view's row geometry at the model's zoom level. For the grid it
    // also publishes the next tile stretch, so keyboard columns agree before the
    // next frame.
    fn zoom_geometry(&self) -> ZoomGeometry {
        let theme = self.shared.themes.theme();
        let shell_width =
            view::shell_geometry(&self.model, self.shared.themes.theme(), self.window_width)
                .content_width;
        let content_width = view::shell::directory_view_width(&self.model, shell_width);
        match self.model.view_mode {
            model::ViewMode::List => ZoomGeometry {
                columns: 1,
                pitch: view::list::row_height_for(&self.model, theme, content_width),
                lead: 0.0,
            },
            model::ViewMode::Grid => {
                let gap = view::widgets::GRID_GAP;
                let tile_width = view::grid::grid_tile_width(&self.model, theme);
                let tile_height = view::grid::grid_tile_height(&self.model, theme);
                let resolved = enzui_core::virtual_grid::TileGrid::new(tile_width, tile_height)
                    .with_spacing(gap, gap)
                    .stretch_for_width((content_width - 2.0 * gap).max(tile_width));
                self.model.grid_layout.set(resolved);
                ZoomGeometry {
                    columns: resolved.columns.max(1),
                    pitch: tile_height + gap,
                    lead: gap,
                }
            }
        }
    }

    // Opens a terminal in `folder` or the current folder; virtual locations and
    // launch failures are reported.
    pub(crate) fn view_open_in_terminal(&mut self, message: Msg) -> Task<Msg> {
        let Msg::OpenInTerminal(folder) = message else {
            unreachable!("misrouted message in view_open_in_terminal");
        };
        let folder = folder.unwrap_or_else(|| self.model.cwd.clone());
        // A missing folder is refused by the launch itself, off this thread.
        if crate::services::is_virtual(&folder) {
            self.post_status(
                crate::i18n::tr("Open in Terminal needs a folder on this computer"),
                ToastTone::Warning,
            );
            return Task::none();
        }
        match crate::terminal::plan(&self.model.shared.terminal_command) {
            Ok(plan) => Task::perform(
                crate::shell_work::run(move || crate::terminal::launch(&plan, &folder)),
                Msg::TerminalLaunched,
            ),
            Err(reason) => {
                self.post_status(reason, ToastTone::Error);
                Task::none()
            }
        }
    }

    pub(crate) fn view_terminal_launched(&mut self, message: Msg) -> Task<Msg> {
        let Msg::TerminalLaunched(result) = message else {
            unreachable!("misrouted message in view_terminal_launched");
        };
        // Success is the terminal window itself; only a failure needs words.
        if let Err(reason) = result {
            self.post_status(reason, ToastTone::Error);
        }
        Task::none()
    }

    // The Settings field, kept within one persisted field line.
    pub(crate) fn view_set_terminal_command(&mut self, message: Msg) -> Task<Msg> {
        let Msg::SetTerminalCommand(command) = message else {
            unreachable!("misrouted message in view_set_terminal_command");
        };
        if !crate::view_settings_store::is_terminal_command(&command) {
            return Task::none();
        }
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.shared.terminal_command = command;
        self.persist_view_settings()
    }

    pub(crate) fn view_set_view_mode(&mut self, message: Msg) -> Task<Msg> {
        let Msg::SetViewMode(mode) = message else {
            unreachable!("misrouted message in view_set_view_mode");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.view_mode = mode;
        self.model.shared.default_view_mode = mode;
        if mode == model::ViewMode::Grid {
            // The update schedules thumbnails before the grid's first layout.
            self.zoom_geometry();
        }
        self.persist_view_settings()
    }

    pub(crate) fn view_sort_by(&mut self, message: Msg) -> Task<Msg> {
        let Msg::SortBy(key) = message else {
            unreachable!("misrouted message in view_sort_by");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.sort_by(key);
        // Sort state is visible in the controls; no toast.
        self.persist_view_settings()
    }

    pub(crate) fn view_set_sort_key(&mut self, message: Msg) -> Task<Msg> {
        let Msg::SetSortKey(key) = message else {
            unreachable!("misrouted message in view_set_sort_key");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.set_sort_key(key);
        self.persist_view_settings()
    }

    pub(crate) fn view_set_sort_ascending(&mut self, message: Msg) -> Task<Msg> {
        let Msg::SetSortAscending(ascending) = message else {
            unreachable!("misrouted message in view_set_sort_ascending");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.set_sort_ascending(ascending);
        // Preview windows show pinned files, so sorting invalidates only the browser.
        Task::batch([self.persist_view_settings(), self.main_window_scope()])
    }

    pub(crate) fn view_toggle_hidden(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleHidden = message else {
            unreachable!("misrouted message in view_toggle_hidden");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.shared.show_hidden = !self.model.shared.show_hidden;
        // The walk skips hidden folders unless they are shown, so a running
        // subfolder search starts again with the new choice.
        Task::batch([
            self.persist_view_settings(),
            self.restart_active_recursive_search(),
        ])
    }

    pub(crate) fn view_toggle_folders_first(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleFoldersFirst = message else {
            unreachable!("misrouted message in view_toggle_folders_first");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.shared.sort_folders_first = !self.model.shared.sort_folders_first;
        self.persist_view_settings()
    }

    pub(crate) fn view_toggle_single_click(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleSingleClick = message else {
            unreachable!("misrouted message in view_toggle_single_click");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.shared.single_click_open = !self.model.shared.single_click_open;
        self.persist_view_settings()
    }

    pub(crate) fn view_toggle_auto_empty_trash(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleAutoEmptyTrash = message else {
            unreachable!("misrouted message in view_toggle_auto_empty_trash");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.shared.auto_empty_trash = !self.model.shared.auto_empty_trash;
        self.empty_expired_trash();
        self.persist_view_settings()
    }

    // Runs once the saved settings are known and whenever the setting turns on.
    pub(crate) fn empty_expired_trash(&self) {
        if !self.model.shared.auto_empty_trash || self.shared.home_data_dir.as_os_str().is_empty() {
            return;
        }
        let home = self.shared.home_data_dir.clone();
        let _ = std::thread::Builder::new()
            .name("files-trash-expiry".into())
            .spawn(move || crate::trash::empty_expired(&home));
    }

    pub(crate) fn view_toggle_colored_file_icons(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleColoredFileIcons = message else {
            unreachable!("misrouted message in view_toggle_colored_file_icons");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        self.model.shared.colored_file_icons = !self.model.shared.colored_file_icons;
        self.persist_view_settings()
    }

    pub(crate) fn view_toggle_column(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleColumn(column) = message else {
            unreachable!("misrouted message in view_toggle_column");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        let i = column.index();
        self.model.shared.visible_columns[i] = !self.model.shared.visible_columns[i];
        self.persist_view_settings()
    }

    pub(crate) fn view_toggle_grid_info(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleGridInfo(column) = message else {
            unreachable!("misrouted message in view_toggle_grid_info");
        };
        if let Some(task) = self.guard_view_settings_mutation() {
            return task;
        }
        let i = column.index();
        self.model.shared.grid_info[i] = !self.model.shared.grid_info[i];
        self.persist_view_settings()
    }

    pub(crate) fn view_view_settings_saved(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ViewSettingsSaved(result) = message else {
            unreachable!("misrouted message in view_view_settings_saved");
        };
        self.shared.view_settings_save_error = result.err().map(|error| error.to_string());
        self.main_window_scope()
    }

    pub(crate) fn view_view_settings_loaded(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ViewSettingsLoaded(handoff) = message else {
            unreachable!("misrouted message in view_view_settings_loaded");
        };
        use enzui_core::persist::LoadSettlement;
        // Take-once: clones share this slot, so only the first observer settles.
        let Some(completion) = handoff.take() else {
            return Task::none();
        };
        let Some(controller) = self.shared.view_settings_controller.as_mut() else {
            // No controller armed, or a prior completion retired it.
            return Task::none();
        };
        match controller.settle(completion) {
            LoadSettlement::Applied(outcome) => {
                let summary = outcome.user_summary();
                // A changed model token means the user edited during the load;
                // keep their state and rebaseline instead of applying.
                let current_token = view_settings_store::ViewSettings::baseline_token(&self.model);
                let mut moved = false;
                let applied_loaded = match &self.shared.view_settings_load_baseline {
                    Some(baseline) if *baseline == current_token => {
                        self.model.apply_view_settings(outcome.value());
                        // Saved tabs restore only into the untouched boot tab, and
                        // not when this launch names its own folder.
                        if !self.startup_directory_requested
                            && self.model.tabs.len() == 1
                            && self.model.back.is_empty()
                            && self.model.forward.is_empty()
                        {
                            let before = self.model.cwd.clone();
                            self.model
                                .restore_session(&outcome.value().tabs, outcome.value().active_tab);
                            moved = self.model.cwd != before;
                        }
                        true
                    }
                    Some(_) => {
                        // Edited during the load: the loaded record with the
                        // edits kept on top. Tabs are left as the user has them.
                        if let Some(boot) = &self.shared.view_settings_boot_snapshot {
                            let current = view_settings_store::ViewSettings::snapshot(&self.model);
                            let merged = view_settings_store::ViewSettings::keep_edits(
                                outcome.value(),
                                boot,
                                &current,
                            );
                            self.model.apply_view_settings(&merged);
                        }
                        false
                    }
                    None => {
                        // No baseline captured; fail closed.
                        false
                    }
                };
                self.empty_expired_trash();
                // Rebaseline against whichever state now holds.
                let new_token = view_settings_store::ViewSettings::token(&self.model);
                self.shared.view_settings_gate.rebaseline(new_token);
                // Production issues no second boot load.
                self.shared.view_settings_controller = None;
                self.shared.view_settings_load_baseline = None;
                self.shared.view_settings_boot_snapshot = None;
                if applied_loaded && let Some(text) = summary {
                    self.post_status(text, ToastTone::Error);
                }
                // Superseded by user edits, not refused, so no toast.
                if moved {
                    self.restored_folder = Some(self.model.cwd.clone());
                    let screen = self.model.screen.clone();
                    return self.after_screen_change(screen);
                }
            }
            LoadSettlement::WorkerFailed(err) => {
                self.shared.view_settings_controller = None;
                self.shared.view_settings_load_baseline = None;
                self.post_status(
                    crate::i18n::format(
                        "files-view-settings-load-worker-stopped-err-e3b40485",
                        &[("err", (err).to_string())],
                    ),
                    ToastTone::Error,
                );
            }
            LoadSettlement::DiscardedStale { .. } => {
                // A superseded worker returned; the current one keeps its slot.
            }
        }
        Task::none()
    }

    pub(crate) fn view_toggle_details(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleDetails = message else {
            unreachable!("misrouted message in view_toggle_details");
        };
        self.model.details_open = !self.model.details_open;
        Task::none()
    }

    pub(crate) fn view_toggle_view_settings(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleViewSettings = message else {
            unreachable!("misrouted message in view_toggle_view_settings");
        };
        let was_open = self.model.view_settings_open;
        self.model.view_settings_open = !was_open;
        self.close_settings_subpages();
        if was_open {
            // Closing without Apply discards plugin-setting edits.
            self.model.shared.downloads.reset_settings_draft();
        }
        // The dialog stays hosted for the exit motion while
        // `presentation_open(false)` withdraws input, focus and AT.
        settings_surface::sync(self);
        // The dialog lifecycle post-pass moves focus in and restores the invoker.
        Task::none()
    }

    pub(crate) fn view_view_settings_exit_settled(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ViewSettingsExitSettled(key) = message else {
            unreachable!("misrouted message in view_view_settings_exit_settled");
        };
        settings_surface::finish_exit(self, key);
        if !self.model.view_settings_open {
            self.model.shared.extensions.pending = None;
        }
        Task::none()
    }

    pub(crate) fn view_toggle_toolbar_overflow(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleToolbarOverflow = message else {
            unreachable!("misrouted message in view_toggle_toolbar_overflow");
        };
        self.model.toolbar_overflow_open = !self.model.toolbar_overflow_open;
        Task::none()
    }

    pub(crate) fn view_files_menu(
        &mut self,
        event: &enzui_widgets::menu_button::MenuButtonEvent,
    ) -> Task<Msg> {
        let activated = enzui_widgets::menu_button::apply_event(
            &mut self.model.files_menu_model,
            &mut self.model.files_menu,
            event,
        );
        match activated
            .as_ref()
            .map(enzui_core::menu_model::EntryId::as_str)
        {
            Some(crate::view::FILES_MENU_NEW_TAB) => self.update(Msg::NewTab),
            Some(crate::view::FILES_MENU_NEW_WINDOW) => Task::done(Msg::NewWindow(None)),
            _ => Task::none(),
        }
    }

    pub(crate) fn view_close_toolbar_overflow(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CloseToolbarOverflow = message else {
            unreachable!("misrouted message in view_close_toolbar_overflow");
        };
        // Idempotent close: the framework batches this with a folded row's command
        // and Escape/outside presses, so it sets rather than toggles.
        self.model.toolbar_overflow_open = false;
        Task::none()
    }

    // Closes the extension or Downloads settings and drops what was not saved.
    pub(crate) fn close_extension_settings(&mut self) {
        if std::mem::take(&mut self.model.downloads_settings_open) {
            self.model.shared.downloads.reset_settings_draft();
        }
        if let Some(id) = self.model.extension_expanded.take() {
            self.model.shared.extensions.drafts.remove(&id);
        }
    }

    // Leaves any extension or Downloads settings and any shortcut
    // recording.
    fn close_settings_subpages(&mut self) {
        self.close_extension_settings();
        self.model.shared.extensions.pending = None;
        self.model.shortcut_capture = None;
        self.model.shortcut_feedback = None;
    }

    pub(crate) fn view_select_settings_page(&mut self, message: Msg) -> Task<Msg> {
        let Msg::SelectSettingsPage(id) = message else {
            unreachable!("misrouted message in view_select_settings_page");
        };
        // Unknown page ids are ignored.
        if let Some(section) = model::SettingsSection::from_id(&id) {
            self.model.settings_page = section;
            // A page opens at its top level, not inside a subpage left open.
            self.close_settings_subpages();
        }
        Task::none()
    }

    pub(crate) fn view_show_properties(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ShowProperties(path) = message else {
            unreachable!("misrouted message in view_show_properties");
        };
        // The snapshot is cheap; a directory's recursive size is computed off-thread
        // and arrives as `PropertiesRecursiveSizeReady`.
        match services::build_properties(&path) {
            Ok(info) => {
                let needs_recursive = info.recursive_size_pending();
                self.model.properties_page = 0;
                self.model.open_properties(info);
                if needs_recursive {
                    let walk_path = path.clone();
                    Task::perform(recursive_size(walk_path.clone()), move |(total, count)| {
                        Msg::PropertiesRecursiveSizeReady {
                            path: walk_path,
                            total,
                            count,
                        }
                    })
                } else {
                    Task::none()
                }
            }
            Err(_) => Task::none(),
        }
    }

    pub(crate) fn view_toggle_permission_bit(&mut self, message: Msg) -> Task<Msg> {
        let Msg::TogglePermissionBit { row, col } = message else {
            unreachable!("misrouted message in view_toggle_permission_bit");
        };
        self.model.toggle_permission_bit(row, col);
        Task::none()
    }

    pub(crate) fn view_apply_permissions(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ApplyPermissions = message else {
            unreachable!("misrouted message in view_apply_permissions");
        };
        // Re-read after writing, since a chmod can be refused or clamped.
        if let Some(info) = self.model.properties.clone() {
            let _ = services::apply_permissions(&info);
            if let Ok(reread) = services::build_properties(&info.path) {
                // Keep a computed recursive size so the re-read does not restart it.
                let prior = info.recursive_size_text.clone();
                self.model.open_properties(reread);
                if !prior.is_empty() {
                    self.model.set_recursive_size(&info.path, prior);
                }
            }
        }
        Task::none()
    }

    pub(crate) fn view_properties_recursive_size_ready(&mut self, message: Msg) -> Task<Msg> {
        let Msg::PropertiesRecursiveSizeReady { path, total, count } = message else {
            unreachable!("misrouted message in view_properties_recursive_size_ready");
        };
        let text = crate::i18n::format(
            "files-items-417b3c8f",
            &[
                ("arg0", (services::format_bytes(total))),
                ("arg1", (count).to_string()),
            ],
        );
        self.model.set_recursive_size(&path, text);
        Task::none()
    }

    pub(crate) fn view_begin_bulk_rename(&mut self, message: Msg) -> Task<Msg> {
        let Msg::BeginBulkRename = message else {
            unreachable!("misrouted message in view_begin_bulk_rename");
        };
        let paths = self.model.bulk_rename_targets();
        if paths.is_empty() {
            // Nothing selected: never rename the whole folder by accident.
            return Task::none();
        }
        let occupied = services::occupied_siblings(&paths);
        let targets = self.model.rename_targets();
        let state = bulk_rename::BulkRename::new(targets, occupied);
        // One row renames in place; several keep the rule dialog.
        if state.is_single() && !crate::services::is_virtual(&self.model.cwd) {
            // The name is selected up to its extension, so typing replaces
            // the name and keeps the type.
            let is_dir = state.plan().rows.first().is_some_and(|row| row.is_dir);
            let end = name_stem_end(&state.direct, is_dir);
            self.model.inline_rename = Some(state);
            self.model.inline_rename_blurred = false;
            let id = crate::view::widgets::inline_rename_id();
            let focus = iced::widget::operation::focus(id.clone()).chain(
                iced::widget::operation::select_range(
                    id,
                    iced::advanced::text::Position { line: 0, index: 0 },
                    iced::advanced::text::Position {
                        line: 0,
                        index: end,
                    },
                ),
            );
            let view_h = self.inline_rename_viewport_height(self.window_height);
            return Task::batch([focus, self.scroll_inline_rename_into_view(view_h)]);
        }
        self.model.bulk_rename = Some(state);
        Task::none()
    }

    pub(crate) fn inline_rename_viewport_height(&self, new_window_height: f32) -> f32 {
        let laid_out = self.model.directory_view_bounds.get().map_or(0.0, |r| r.height);
        if laid_out > 0.0 && self.window_height > 0.0 {
            let chrome = (self.window_height - laid_out).max(0.0);
            (new_window_height - chrome).max(80.0)
        } else {
            (new_window_height - 140.0).max(80.0)
        }
    }

    pub(crate) fn scroll_inline_rename_into_view(&self, viewport_height: f32) -> Task<Msg> {
        let Some(state) = self.model.inline_rename.as_ref() else {
            return Task::none();
        };
        if self.model.screen != Screen::Directory || self.model.view_mode != model::ViewMode::List {
            return Task::none();
        }
        let Some(index) = self.model.visible_provider.rows.iter().position(|row| {
            self.model
                .projected_entry(row)
                .is_some_and(|entry| state.edits(&entry.path))
        }) else {
            return Task::none();
        };
        let row_height = crate::view::list::row_height_for(
            &self.model,
            self.shared.themes.theme(),
            self.window_width,
        );
        let Some(target) = inline_rename_scroll_target(
            index,
            row_height,
            self.model.list_scroll_y,
            viewport_height,
        ) else {
            return Task::none();
        };
        iced::widget::operation::scroll_to(
            iced::widget::Id::new(crate::view::list::LIST_SCROLLER_ID),
            iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: target },
            iced::advanced::widget::operation::Animation::Instant,
        )
    }

    pub(crate) fn view_inline_rename_changed(&mut self, message: Msg) -> Task<Msg> {
        let Msg::InlineRenameChanged(name) = message else {
            unreachable!("misrouted message in view_inline_rename_changed");
        };
        if let Some(state) = self.model.inline_rename.as_mut() {
            state.set_direct(name);
        }
        Task::none()
    }

    pub(crate) fn view_commit_inline_rename(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CommitInlineRename = message else {
            unreachable!("misrouted message in view_commit_inline_rename");
        };
        let Some(state) = self.model.inline_rename.as_ref() else {
            return Task::none();
        };
        if self.model.bulk_rename_busy {
            return Task::none();
        }
        let plan = state.plan();
        if plan.rename_count() == 0 && !plan.is_blocked() {
            // Enter on an unchanged name ends the edit like Escape.
            return self.update(Msg::CancelInlineRename);
        }
        if !state.can_apply() {
            // Blocked: the field stays open for a fix. Its row has no room for
            // the reason, so a toast gives it.
            let reason = match plan.rows.first().map(|row| row.status) {
                Some(bulk_rename::RenameStatus::Illegal) => {
                    Some(crate::i18n::format("files-name-has-slash", &[]))
                }
                status => status
                    .and_then(bulk_rename::RenameStatus::notice)
                    .map(str::to_owned),
            };
            if let Some(reason) = reason {
                self.post_status(reason, ToastTone::Warning);
            }
            return Task::none();
        }
        let operations = plan.operations();
        self.model.bulk_rename_busy = true;
        let activity =
            self.start_file_activity(ActivityKind::Rename, crate::i18n::tr("Renaming 1 item"), 1);
        Task::perform(apply_renames(operations), move |outcome| {
            Msg::BulkRenameFinished { activity, outcome }
        })
    }

    // A click elsewhere settles the edit with the typed name, as Enter does,
    // without taking focus back from what was clicked. A blocked name keeps
    // the field open with its reason.
    pub(crate) fn view_inline_rename_blurred(&mut self, message: Msg) -> Task<Msg> {
        let Msg::InlineRenameBlurred = message else {
            unreachable!("misrouted message in view_inline_rename_blurred");
        };
        let Some(state) = self.model.inline_rename.as_ref() else {
            return Task::none();
        };
        if self.model.bulk_rename_busy {
            return Task::none();
        }
        let plan = state.plan();
        if plan.rename_count() == 0 && !plan.is_blocked() {
            self.model.inline_rename = None;
            return Task::none();
        }
        self.model.inline_rename_blurred = true;
        self.update(Msg::CommitInlineRename)
    }

    pub(crate) fn settle_inline_rename(&mut self) -> Task<Msg> {
        if self.model.inline_rename.is_none() {
            return Task::none();
        }
        self.view_inline_rename_blurred(Msg::InlineRenameBlurred)
    }

    pub(crate) fn view_cancel_inline_rename(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CancelInlineRename = message else {
            unreachable!("misrouted message in view_cancel_inline_rename");
        };
        if self.model.bulk_rename_busy {
            return Task::none();
        }
        let Some(state) = self.model.inline_rename.take() else {
            return Task::none();
        };
        // Return focus to the row the edit replaced.
        match state.targets.first() {
            Some(target) => iced::widget::operation::focus(match self.model.view_mode {
                model::ViewMode::List => context_menu::list_row_id(&target.path),
                model::ViewMode::Grid => context_menu::grid_tile_id(&target.path),
            }),
            None => Task::none(),
        }
    }

    pub(crate) fn view_cancel_bulk_rename(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CancelBulkRename = message else {
            unreachable!("misrouted message in view_cancel_bulk_rename");
        };
        self.model.close_bulk_rename();
        Task::none()
    }

    pub(crate) fn view_bulk_rename_direct_changed(&mut self, message: Msg) -> Task<Msg> {
        let Msg::BulkRenameDirectChanged(v) = message else {
            unreachable!("misrouted message in view_bulk_rename_direct_changed");
        };
        if let Some(b) = self.model.bulk_rename.as_mut() {
            // Stored verbatim; planning trims, so whitespace is blocked, not edited away.
            b.set_direct(v);
        }
        Task::none()
    }

    pub(crate) fn view_apply_bulk_rename(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ApplyBulkRename = message else {
            unreachable!("misrouted message in view_apply_bulk_rename");
        };
        match self.planned_rename_operations() {
            None => Task::none(),
            Some(operations) => {
                self.model.bulk_rename_busy = true;
                // Published to the shared activity center with a key threaded
                // through the reply. Renames report no bytes, so the row stays
                // indeterminate and has no controls.
                let count = operations.len();
                let activity = self.start_file_activity(
                    ActivityKind::Rename,
                    crate::i18n::format(
                        "files-renaming-count-774bf76c",
                        &[("count", (count).to_string())],
                    ),
                    count,
                );
                // Off the update thread: a batch walks the filesystem.
                Task::perform(apply_renames(operations), move |outcome| {
                    Msg::BulkRenameFinished { activity, outcome }
                })
            }
        }
    }

    pub(crate) fn view_bulk_rename_finished(&mut self, message: Msg) -> Task<Msg> {
        let Msg::BulkRenameFinished { activity, outcome } = message else {
            unreachable!("misrouted message in view_bulk_rename_finished");
        };
        self.model.bulk_rename_busy = false;
        let summary = outcome.summary();
        // Any failed pair fails the row, keeping the landed count; `finish`
        // refuses replies for retired attempts.
        let terminal = if outcome.failed.is_empty() {
            TerminalOutcome::Completed
        } else {
            TerminalOutcome::Failed
        };
        self.finish_file_activity(activity, outcome.renamed.len(), terminal, summary.clone());
        // `dst_inode` captured after the rename, so Undo rejects a replaced
        // destination.
        let now_ms = journal::now_ms();
        let mut tally = JournalAdmissionTally::default();
        self.model.shared.journal.start_batch();
        for (src, dst) in &outcome.renamed {
            match journal::InodeIdent::of(dst) {
                Ok(dst_inode) => {
                    tally.observe(self.model.shared.journal.record(
                        journal::OpRecord::Rename {
                            src: src.clone(),
                            dst: dst.clone(),
                            dst_inode,
                        },
                        now_ms,
                    ));
                }
                Err(_) => tally.note_capture_unavailable(),
            }
        }
        self.sweep_journal_prompts();
        self.post_outcome(summary, terminal);
        if let Some(msg) = tally.warning_for(crate::i18n::tr("Rename")) {
            self.post_status(msg, ToastTone::Warning);
        }
        self.model.close_bulk_rename();
        let blurred = std::mem::take(&mut self.model.inline_rename_blurred);
        if blurred {
            // The click that settled the edit chose the next selection.
            for (src, _) in &outcome.renamed {
                self.model.selection.remove(src);
            }
        } else {
            self.model.clear_selection();
        }
        // A successful inline rename focuses the renamed row after reload.
        if self.model.inline_rename.take().is_some() && !blurred {
            self.model.focus_after_load = match outcome.renamed.as_slice() {
                [(_, renamed)] => Some(renamed.clone()),
                _ => outcome.failed.first().map(|(src, _)| src.clone()),
            };
        }
        self.reload()
    }
}

// The byte length of the part of `name` a rename selects: a folder's whole
// name, a file's name before its extension. A leading dot (`.bashrc`) starts
// the name, not an extension.
fn name_stem_end(name: &str, is_dir: bool) -> usize {
    if is_dir {
        return name.len();
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => dot,
        _ => name.len(),
    }
}

/// Target vertical scroll offset to keep an inline-renamed row visible with
/// 12 dp bottom clearance inside a resized viewport (e.g. when the OSK opens).
pub(crate) fn inline_rename_scroll_target(
    row_index: usize,
    row_height: f32,
    current_scroll_y: f32,
    viewport_height: f32,
) -> Option<f32> {
    if row_height <= 0.0 || viewport_height <= 0.0 {
        return None;
    }
    let row_top = row_index as f32 * row_height;
    let row_bottom = row_top + row_height;
    let clearance = 12.0;
    let view_h = viewport_height.max(row_height + clearance);
    if row_bottom + clearance > current_scroll_y + view_h {
        Some((row_bottom + clearance - view_h).max(0.0))
    } else if row_top < current_scroll_y {
        Some(row_top.max(0.0))
    } else {
        None
    }
}

#[cfg(test)]
mod inline_rename_scroll_tests {
    use super::inline_rename_scroll_target;

    #[test]
    fn scrolls_bottom_row_above_keyboard_with_clearance() {
        // Row 10 at y=600..660, viewport shrunk to 300 by OSK.
        let target = inline_rename_scroll_target(10, 60.0, 0.0, 300.0);
        assert_eq!(target, Some(372.0));
    }

    #[test]
    fn leaves_already_visible_row_alone() {
        assert_eq!(inline_rename_scroll_target(1, 60.0, 0.0, 300.0), None);
    }

    #[test]
    fn scrolls_up_when_row_is_above_viewport() {
        assert_eq!(inline_rename_scroll_target(1, 60.0, 200.0, 300.0), Some(60.0));
    }
}
