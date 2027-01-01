// Sidebar, window, preview, and close reducer arms.

use super::*;

impl App {
    pub(crate) fn reduce_toggle_sidebar(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ToggleSidebar = message else {
            unreachable!("misrouted message in reduce_toggle_sidebar");
        };
        let presentation = self.sidebar_presentation();
        self.model.nav.toggle_for_presentation(presentation);
        Task::none()
    }

    pub(crate) fn reduce_focus_next(&mut self, message: Msg) -> Task<Msg> {
        let Msg::FocusNext = message else {
            unreachable!("misrouted message in reduce_focus_next");
        };
        operate(traverse::<Msg>(Traversal::Next))
    }

    pub(crate) fn reduce_focus_previous(&mut self, message: Msg) -> Task<Msg> {
        let Msg::FocusPrevious = message else {
            unreachable!("misrouted message in reduce_focus_previous");
        };
        operate(traverse::<Msg>(Traversal::Previous))
    }

    pub(crate) fn reduce_clear_focus(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ClearFocus(_) = message else {
            unreachable!("misrouted message in reduce_clear_focus");
        };
        operate(iced::advanced::widget::operation::focusable::unfocus())
    }

    pub(crate) fn reduce_clear_focus_2(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ClearFocus(_) = message else {
            unreachable!("misrouted message in reduce_clear_focus_2");
        };
        Task::none()
    }

    pub(crate) fn reduce_window_resized(&mut self, message: Msg) -> Task<Msg> {
        let Msg::WindowResized(id, size) = message else {
            unreachable!("misrouted message in reduce_window_resized");
        };
        let width = size.width;
        let refresh_grid_after_layout = self.main_window == Some(id)
            && self.model.screen == Screen::Directory
            && self.model.view_mode == model::ViewMode::Grid;
        // `resize_events()` reports every window; a preview's width must not
        // refold the main window.
        if self.main_window == Some(id) {
            self.window_width = width;
            self.window_height = size.height;
        } else if let Some(p) = self.previews.get_mut(&id) {
            p.width = width;
        }

        // The tracker coalesces a drag's events into one eventual write.
        if let Some(role) = self.role_of(id) {
            self.shared
                .placement
                .record_resize_for(&role, (size.width, size.height));
        }

        // The collapse decision belongs to `nav_split::resolve_for_width`;
        // `effective_overlay_open` gates a stale `overlay_open` on presentation.
        // Grid defers a turn so thumbnail scheduling sees this resize's allocation.
        if refresh_grid_after_layout {
            Task::done(Msg::GridLayoutSettled)
        } else {
            Task::none()
        }
    }

    pub(crate) fn reduce_grid_layout_settled(&mut self, message: Msg) -> Task<Msg> {
        let Msg::GridLayoutSettled = message else {
            unreachable!("misrouted message in reduce_grid_layout_settled");
        };
        Task::none()
    }

    pub(crate) fn reduce_window(&mut self, message: Msg) -> Task<Msg> {
        let Msg::Window(command) = message else {
            unreachable!("misrouted message in reduce_window");
        };
        // Closing chrome must settle the same workers and pending authority as a native close.
        if command == enzui_widgets::title_bar_gesture::WindowCommand::Close
            && let Some(id) = self.main_window
        {
            return self.reduce_close_requested(Msg::CloseRequested(id));
        }
        match self.main_window {
            Some(id) => command.into_task(id),
            None => Task::none(),
        }
    }

    pub(crate) fn reduce_main_window_opened(&mut self, message: Msg) -> Task<Msg> {
        let Msg::MainWindowOpened(id) = message else {
            unreachable!("misrouted message in reduce_main_window_opened");
        };
        if self.shared.close_pending.is_some() {
            return iced::window::close(id);
        }
        self.main_window = Some(id);
        // `opened_primary`: closing the main window closes its previews
        // (`PrimaryClosePolicy::CloseEverything`).
        self.ledger.opened_primary(id);
        // Reads the real first window size; a compositor may never send a resize.
        let tag_task = self
            .shared
            .shell_activity
            .pending_tag()
            .map_or_else(Task::none, |tag| {
                let tag = tag.to_owned();
                iced::window::set_toplevel_tag(id, tag.clone())
                    .map(move |queued| Msg::ActivityWindowTagged(id, tag.clone(), queued))
            });
        let size = Task::batch([
            self.pending_desktop_launches(),
            iced::window::size(id).map(move |size| Msg::WindowResized(id, size)),
            iced::window::scale_factor(id).map(move |scale| Msg::WindowRescaled(id, scale)),
            tag_task,
        ]);
        // Startup dialog fixtures bypass the open message, so focus once the native
        // window exists.
        let initial_dialog_focus =
            if self.active_generic_dialog() == Some(ActiveGenericDialog::ViewSettings) {
                dialog::settings_focus_task(self.model.settings_page)
            } else {
                Task::none()
            };

        // Capture-only seed: opens a preview at boot through the real
        // `Msg::OpenPreview` path. Unset in production.

        if let Ok(rel) = std::env::var("FILES_APP_PREVIEW")
            && !rel.is_empty()
        {
            let path = self.model.cwd.join(rel);
            return Task::batch([
                size,
                initial_dialog_focus,
                Task::done(Msg::OpenPreview(path)),
            ]);
        }
        Task::batch([size, initial_dialog_focus])
    }

    pub(crate) fn reduce_preview_selection(&mut self, message: Msg) -> Task<Msg> {
        let Msg::PreviewSelection(window) = message else {
            unreachable!("misrouted message in reduce_preview_selection");
        };
        match self.space_preview(window) {
            SpacePreview::Close => iced::window::close(window),
            SpacePreview::Open(path) => self.update(Msg::OpenPreview(path)),
            SpacePreview::Nothing => Task::none(),
        }
    }

    pub(crate) fn reduce_open_selection(&mut self, message: Msg) -> Task<Msg> {
        let Msg::OpenSelection(window) = message else {
            unreachable!("misrouted message in reduce_open_selection");
        };
        if self.main_window != Some(window)
            || self.model.screen != Screen::Directory
            || self.modal_owns_keyboard()
        {
            return Task::none();
        }
        let Some(path) = self.selected_path() else {
            return Task::none();
        };
        let kind = self
            .model
            .projected_entries()
            .into_iter()
            .find(|entry| entry.path == path)
            .map(|entry| entry.kind);
        kind.map_or_else(Task::none, |kind| self.update(Msg::OpenEntry(path, kind)))
    }

    // The row keyboard commands act on: the active one, or a lone selection.
    fn selected_path(&self) -> Option<PathBuf> {
        let selection = &self.model.selection;
        selection.active().cloned().or_else(|| {
            (selection.len() == 1)
                .then(|| selection.iter().next().cloned())
                .flatten()
        })
    }

    pub(crate) fn reduce_space_on_row(&mut self, message: Msg) -> Task<Msg> {
        let Msg::SpaceOnRow(path) = message else {
            unreachable!("misrouted message in reduce_space_on_row");
        };
        let select = self.update(Msg::SelectOnly(path));
        let Some(main) = self.main_window else {
            return select;
        };
        Task::batch([select, self.update(Msg::PreviewSelection(main))])
    }

    // What Space does in `window`: close it when it is a preview, as Quick
    // Look does; otherwise preview the selected file when the context menu's
    // Preview would.
    pub(crate) fn space_preview(&self, window: iced::window::Id) -> SpacePreview {
        if self.previews.contains_key(&window) {
            return SpacePreview::Close;
        }
        let Some(path) = self.selected_path() else {
            return SpacePreview::Nothing;
        };
        let is_dir = self
            .model
            .projected_entries()
            .into_iter()
            .any(|entry| entry.path == path && matches!(entry.kind, model::EntryKind::Dir));
        if crate::context_menu::RowKind::OpenPreview.enabled(&self.model, &path, is_dir) {
            SpacePreview::Open(path)
        } else {
            SpacePreview::Nothing
        }
    }

    pub(crate) fn reduce_open_preview(&mut self, message: Msg) -> Task<Msg> {
        let Msg::OpenPreview(path) = message else {
            unreachable!("misrouted message in reduce_open_preview");
        };
        // Looked up in the current listing, so a deleted or filtered entry cannot
        // open.
        let Some(entry) = self
            .model
            .projected_entries()
            .into_iter()
            .find(|e| e.path == path)
            .cloned()
        else {
            return Task::none();
        };
        // Also guarded here, so a synthesised message cannot preview a folder.
        if matches!(entry.kind, model::EntryKind::Dir) {
            return Task::none();
        }

        // Focus an existing preview of this file instead of opening a second.
        if let Some((&id, _)) = self.previews.iter().find(|(_, p)| p.path == path) {
            return iced::window::gain_focus(id);
        }

        // File access, which may stall on a network mount, never runs in the
        // reducer; `PreviewPrepared` opens the window afterwards.
        Task::perform(
            crate::shell_work::run(move || preview::Preview::read(&entry)),
            |item| Msg::PreviewPrepared(Box::new(item)),
        )
    }

    // Folders and files without a preview are passed over.
    pub(crate) fn step_preview(
        &mut self,
        id: iced::window::Id,
        direction: model::SelectionDirection,
    ) -> Task<Msg> {
        if self.model.screen != Screen::Directory || self.modal_owns_keyboard() {
            return Task::none();
        }
        let Some(item) = self.previews.get_mut(&id) else {
            return Task::none();
        };
        let from = item.next.as_ref().unwrap_or(&item.path);
        let Some((index, entry)) = self.model.next_preview(from, direction) else {
            return Task::none();
        };
        let path = entry.path.clone();
        item.next = Some(path.clone());
        self.model
            .selection
            .replace([path.clone()], Some(path.clone()), Some(path));
        Task::batch([
            self.reveal_active_row(index),
            Task::perform(
                crate::shell_work::run(move || preview::Preview::read(&entry)),
                move |item| Msg::PreviewStepped(id, Box::new(item)),
            ),
        ])
    }

    pub(crate) fn preview_stepped(
        &mut self,
        id: iced::window::Id,
        mut item: preview::Preview,
    ) -> Task<Msg> {
        let Some(shown) = self
            .previews
            .get(&id)
            .filter(|shown| shown.next.as_ref() == Some(&item.path))
        else {
            return Task::none();
        };
        item.width = shown.width;
        self.release_preview(id);
        self.update(Msg::PreviewWindowOpened(id, Box::new(item)))
    }

    fn release_preview(&mut self, id: iced::window::Id) {
        if let Some(handle) = self.archive_previews.remove(&id) {
            handle.abort();
        }
        self.previews.remove(&id);
        // Drops the shown frame's allocation; a completion still in flight
        // finds no presenter and is ignored.
        self.preview_frames.remove(&id);
    }

    pub(crate) fn reduce_preview_prepared(&mut self, message: Msg) -> Task<Msg> {
        let Msg::PreviewPrepared(item) = message else {
            unreachable!("misrouted message in reduce_preview_prepared");
        };
        // Two clicks can race the read; the later result focuses the first window.
        if let Some((&id, _)) = self
            .previews
            .iter()
            .find(|(_, preview)| preview.path == item.path)
        {
            return iced::window::gain_focus(id);
        }

        // Restores stored placement, clamped so it cannot open off-screen.
        let restored = self.shared.placement.initial_for(
            &item.role(),
            enzui_core::window_placement::Placement {
                normal_size: preview::DEFAULT_PREVIEW_SIZE,
                maximized: false,
            },
            self.output_bounds(),
        );

        // The framework's secondary-window settings, not the main window's, which
        // suppress the compositor frame.
        let (_id, open) =
            iced::window::open(preview::preview_window_settings(restored.normal_size));
        open.map(move |id| Msg::PreviewWindowOpened(id, item.clone()))
    }

    pub(crate) fn reduce_preview_window_opened(&mut self, message: Msg) -> Task<Msg> {
        let Msg::PreviewWindowOpened(id, item) = message else {
            unreachable!("misrouted message in reduce_preview_window_opened");
        };
        if self.shared.close_pending.is_some() {
            return iced::window::close(id);
        }
        if let preview::PreviewContent::Media { player, .. } = &item.content {
            self.preview_frames.insert(
                id,
                enzui_widgets::video::LatestFramePresenter::for_window(id),
            );
            player.service.play();
        }
        let task = if matches!(item.content, preview::PreviewContent::Archive(None)) {
            let path = item.path.clone();
            let (task, handle) = Task::perform(
                crate::shell_work::run_cancellable(
                    crate::shell_work::Pool::Background,
                    move |cancelled| {
                        use enzui_services::archive::{self, ArchiveError};
                        archive::list(&path, preview::ARCHIVE_PREVIEW_LIMIT + 1, cancelled).map_err(
                            |error| {
                                let key = if matches!(error, ArchiveError::PasswordRequired) {
                                    "files-archive-preview-password"
                                } else {
                                    "files-archive-preview-error"
                                };
                                crate::i18n::format(key, &[])
                            },
                        )
                    },
                ),
                move |result| Msg::ArchivePreviewLoaded(id, result),
            )
            .abortable();
            self.archive_previews.insert(id, handle);
            task
        } else {
            Task::none()
        };
        self.previews.insert(id, *item);
        self.ledger.opened(id);
        task
    }

    pub(crate) fn reduce_close_requested(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CloseRequested(id) = message else {
            unreachable!("misrouted message in reduce_close_requested");
        };
        if self.main_window == Some(id) {
            self.model.unlock = None;
            self.picker.cancel();
            self.pending_extract = None;
            self.native_drop.cancel();
            self.cancel_window_clipboard();
            if let Some(cancel) = &self.extension_cancel {
                cancel.cancel(enzui_core::cancellation::CancelCause::Shutdown);
            }
            if self.detaching_window {
                if self.shared.download_dialog_owner == self.slot {
                    let _close_dialog = self.reduce_close_add_download(Msg::CloseAddDownload);
                }
                if let Some(cancel) = self.network_cancel.take() {
                    cancel.cancel();
                }
                return iced::window::close(id);
            }
        }
        if self.main_window == Some(id)
            && self.shared.close_pending.is_none()
            && self.shared.background_jobs.window.is_none()
        {
            // An answered question's item is still being copied; let it finish.
            let conflict = if self.model.conflicts.is_some() && !self.model.conflicts_busy {
                self.reduce_cancel_conflicts(Msg::CancelConflicts)
            } else {
                Task::none()
            };
            if self.has_file_jobs() {
                self.shared.background_jobs.window = Some(id);
                return Task::batch([conflict, iced::window::close(id)]);
            }
            return Task::batch([conflict, self.begin_shutdown(id), iced::window::close(id)]);
        }
        if self.main_window != Some(id) {
            return iced::window::close(id);
        }
        Task::none()
    }

    // Retires the process behind `window`, which is closing or closed.
    pub(crate) fn begin_shutdown(&mut self, window: iced::window::Id) -> Task<Msg> {
        #[cfg(feature = "center")]
        {
            self.shutdown_center();
            self.shared.agent.release_application();
        }
        self.shared.desktop_launch = None;
        self.shared.pending_launches.clear();
        self.model.shared.downloads.cancel_all();
        self.model.shared.downloads.close_cleanup_admission();
        self.shared.close_pending = Some(window);
        self.shared.close_deadline =
            Some(std::time::Instant::now() + std::time::Duration::from_secs(8));
        let mut debt_tasks = self.model.shared.downloads.retry_publication_debts();
        debt_tasks.extend(self.model.shared.downloads.retry_cleanup_debts());
        if self.extension_cancel.is_none()
            && !self.model.shared.downloads.has_cleanup_debt()
            && self.model.shared.downloads.cleanup_idle()
        {
            debt_tasks.push(self.update(Msg::CleanupDrainComplete));
        }
        Task::batch(debt_tasks)
    }

    pub(crate) fn reduce_cleanup_drain_complete(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CleanupDrainComplete = message else {
            unreachable!("misrouted message in reduce_cleanup_drain_complete");
        };
        if self.shared.close_pending.is_some()
            && self.shared.shutdown_helper.is_none()
            && self.extension_cancel.is_none()
            && self.model.shared.downloads.cleanup_owner_state
                == downloads::CleanupOwnerState::Ready
        {
            self.shared.close_deadline = None;
            match self.model.shared.downloads.spawn_shutdown_helper() {
                Ok(handle) => {
                    self.shared.shutdown_helper = Some(handle);
                }
                Err(()) => {
                    self.model.shared.downloads.cleanup_error =
                        Some(crate::i18n::tr("shutdown helper could not be started").into());
                    self.shared.close_deadline =
                        Some(std::time::Instant::now() + std::time::Duration::from_secs(4));
                }
            }
        }
        Task::none()
    }

    pub(crate) fn reduce_shutdown_helper_done(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ShutdownHelperDone(outcome) = message else {
            unreachable!("misrouted message in reduce_shutdown_helper_done");
        };
        self.shared.shutdown_helper = None;
        self.model.shared.downloads.record_helper_outcome(&outcome);
        match outcome {
            downloads::ShutdownOutcome::Clean => {
                if let Some(id) = self.shared.close_pending.take() {
                    self.shared.close_deadline = None;
                    return if self.main_window == Some(id) {
                        iced::window::close(id)
                    } else if self.ledger.open_count() == 0 {
                        iced::exit()
                    } else {
                        Task::none()
                    };
                }
            }
            downloads::ShutdownOutcome::Panicked { count } => {
                self.shared.close_deadline =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(4));
                self.model.shared.downloads.cleanup_error = Some(crate::i18n::format(
                    "files-count-cleanup-worker-panicked-during-shutdown-a7c56373",
                    &[("count", (count).to_string())],
                ));
            }
            downloads::ShutdownOutcome::HelperPanicked => {
                // Worker custody unknown; permanently degraded.
                self.shared.close_deadline = None;
                self.model.shared.downloads.cleanup_error = Some(
                    crate::i18n::tr("cleanup shutdown helper panicked; worker state unknown")
                        .into(),
                );
            }
            downloads::ShutdownOutcome::Unconfirmed => {
                self.shared.close_deadline = None;
                self.model.shared.downloads.cleanup_error = Some(
                    crate::i18n::tr("cleanup shutdown did not confirm worker termination").into(),
                );
            }
        }
        Task::none()
    }

    pub(crate) fn reduce_window_closed(&mut self, message: Msg) -> Task<Msg> {
        let Msg::WindowClosed(id) = message else {
            unreachable!("misrouted message in reduce_window_closed");
        };
        if self.main_window == Some(id) && !self.detaching_window {
            self.model.shared.downloads.cancel_all();
        }
        self.release_preview(id);
        if self.main_window == Some(id) {
            self.cancel_window_clipboard();
            self.main_window = None;
        }

        let action = self.ledger.closed(id);

        // Flushed synchronously before `iced::exit()`, which tears down the runtime
        // and would drop a batched write.
        self.flush_placement();
        // Same for view settings changed in the closing frame; a no-op when
        // unchanged.
        if action.exits() && !self.detaching_window {
            self.flush_view_settings_blocking();
        }

        if self.unattended() || self.shared.close_pending.is_some() {
            // Keep the runtime alive for owned retirement after the native windows close.
            return match action {
                enzui_core::window_lifecycle::LifecycleAction::CloseThenExit(ids) => {
                    Task::batch(ids.into_iter().map(iced::window::close))
                }
                _ => Task::none(),
            };
        }
        lifecycle_task(action)
    }
}

// What Space does; see [`App::space_preview`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SpacePreview {
    Close,
    Open(std::path::PathBuf),
    Nothing,
}

impl App {
    pub(crate) fn reduce_preview_content(&mut self, message: Msg) -> Task<Msg> {
        use crate::preview::PreviewContent;
        use enzui_services::media::{PlaybackState, SeekMode};
        use enzui_widgets::media_controls::MediaControlsMessage as Control;
        match message {
            Msg::ArchivePreviewLoaded(id, result) => {
                self.archive_previews.remove(&id);
                if let Some(item) = self.previews.get_mut(&id) {
                    item.content = PreviewContent::Archive(Some(result));
                }
            }
            Msg::PreviewMediaWake(id) => {
                if let Some(item) = self.previews.get_mut(&id)
                    && let PreviewContent::Media { player, status } = &mut item.content
                {
                    let update = player.service.poll();
                    if let Some(next) = update.status {
                        **status = next;
                    }
                    if let Some(next) = update.frame
                        && next.generation() == status.generation
                        && let Some(frames) = self.preview_frames.get_mut(&id)
                        && let Some(upload) = frames.offer(next)
                    {
                        return upload
                            .map(move |ready| Msg::PreviewMediaFrame(id, Box::new(ready)));
                    }
                }
            }
            Msg::PreviewMediaFrame(id, ready) => {
                if let Some(frames) = self.preview_frames.get_mut(&id)
                    && let Some(upload) = frames.ready(*ready).next_upload
                {
                    return upload.map(move |ready| Msg::PreviewMediaFrame(id, Box::new(ready)));
                }
            }
            Msg::PreviewMediaControl(id, control) => {
                if let Some(item) = self.previews.get(&id)
                    && let PreviewContent::Media { player, status, .. } = &item.content
                {
                    match control {
                        Control::PlayPause if status.playback == PlaybackState::Playing => {
                            player.service.pause();
                        }
                        Control::PlayPause => player.service.play(),
                        Control::Seek(at) => player.service.seek(at, SeekMode::Accurate),
                        Control::SetVolume(volume) => player.service.set_volume(volume),
                        Control::ToggleMute => player.service.set_mute(!status.muted),
                        _ => {}
                    }
                }
            }
            Msg::PreviewPdfPage(id, index) => {
                if let Some(item) = self.previews.get_mut(&id)
                    && let PreviewContent::Pdf {
                        page,
                        pending,
                        error,
                    } = &mut item.content
                    && pending.is_none()
                    && index < page.count
                    && index != page.index
                {
                    *pending = Some(index);
                    *error = None;
                    let path = item.path.clone();
                    return Task::perform(
                        crate::shell_work::run(move || crate::preview_pdf::render(&path, index)),
                        move |result| Msg::PreviewPdfLoaded(id, index, result),
                    );
                }
            }
            Msg::PreviewPdfLoaded(id, index, result) => {
                if let Some(item) = self.previews.get_mut(&id)
                    && let PreviewContent::Pdf {
                        page,
                        pending,
                        error,
                    } = &mut item.content
                    && *pending == Some(index)
                {
                    *pending = None;
                    match result {
                        Ok(next) => *page = next,
                        Err(reason) => *error = Some(reason),
                    }
                }
            }
            _ => unreachable!("misrouted preview content message"),
        }
        Task::none()
    }
}
