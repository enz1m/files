use super::*;

impl App {
    pub(crate) fn update(&mut self, message: Msg) -> Task<Msg> {
        // Recorded first, so a message an early return refuses is still logged
        // (payload-free kind only).
        enzui_core::crash_report::observe(&message);

        // AT requests arriving between turns must not wait for another wake receipt.
        let a11y_pending =
            enzui_widgets::a11y_actions::apply_pending_accessibility_actions::<Msg>();
        let mut _acceptance_receipt = None;
        let message = match message {
            Msg::Acceptance(event) => {
                use enzui_widgets::app_shell::acceptance_probe::{Dispatch, dispatch};
                match dispatch(event) {
                    Dispatch::Toggle(receipt) => {
                        _acceptance_receipt = Some(receipt);
                        Msg::ToggleSidebar
                    }
                    Dispatch::Continue(task) => return Task::batch([a11y_pending, task]),
                    Dispatch::Finish => return Task::batch([a11y_pending, iced::exit()]),
                }
            }
            other => other,
        };
        // Closing the window over an open question answers it.
        let closing = matches!(&message, Msg::CloseRequested(_) | Msg::Window(_));
        let dialog_before = self.active_generic_dialog();
        let opening_invoker = self.generic_dialog_invoker(&message);
        let dismissal_event = match &message {
            Msg::DialogEvent(event @ ModalHostEvent::Dismissed(_)) => Some(*event),
            _ => None,
        };
        let previous_query =
            matches!(&message, Msg::SearchChanged(_)).then(|| self.model.search_query.clone());
        let search_changed = matches!(
            &message,
            Msg::SearchChanged(_)
                | Msg::SetSearchScope(_)
                | Msg::ClearSearchFilters
                | Msg::SetFilterType(_)
                | Msg::SetFilterDate(_)
        );
        let refresh_projection = matches!(
            &message,
            Msg::SortBy(_)
                | Msg::SetSortKey(_)
                | Msg::SetSortAscending(_)
                | Msg::ToggleHidden
                | Msg::ToggleFoldersFirst
                | Msg::ToggleSearch
                | Msg::CloseSearch
                | Msg::BeginPathEdit
                | Msg::NavigateTo(_)
                | Msg::NavigateScreen(_, _)
                | Msg::GoBack
                | Msg::GoForward
                | Msg::HistoryButton { .. }
                | Msg::GoUp
        );
        // Scroll offsets are app state: re-parenting by a modal or sidebar toggle
        // discards the scrollable's offset, and the virtual views re-seed from it,
        // since `operate` skips the modal's inert background. `DialogEvent` focus
        // events become traversal operations; only dismissal reaches the close
        // policy.
        let task = match message {
            Msg::StackDialog(event) => {
                let (closed, focus) = self.dialogs.update(event);
                let cleanup = if closed.is_empty() {
                    Task::none()
                } else {
                    self.tail_dialog_event(Msg::DialogEvent(ModalHostEvent::Dismissed(
                        enzui_core::modal::DismissCause::CancelAction,
                    )))
                };
                Task::batch([focus, cleanup])
            }
            Msg::DialogEvent(ModalHostEvent::Dismissed(_))
                if self.model.bulk_rename.is_some() && self.model.bulk_rename_busy =>
            {
                Task::none()
            }
            // Escape leaves the page that reviews an extension before Settings.
            Msg::DialogEvent(ModalHostEvent::Dismissed(
                enzui_core::modal::DismissCause::Escape,
            )) if dialog_before == Some(ActiveGenericDialog::ViewSettings)
                && self.model.reviews_extension() =>
            {
                self.model.shared.extensions.pending = None;
                Task::none()
            }
            Msg::DialogEvent(ModalHostEvent::Dismissed(cause)) if !self.dialogs.is_empty() => {
                let key = self.dialogs.topmost().cloned().expect("open stack");
                let (closed, focus) = self.dialogs.dismiss(&key, cause);
                let cleanup = if closed.is_empty() {
                    Task::none()
                } else {
                    self.tail_dialog_event(Msg::DialogEvent(ModalHostEvent::Dismissed(cause)))
                };
                Task::batch([focus, cleanup])
            }
            Msg::DialogEvent(
                event @ (ModalHostEvent::FocusNext | ModalHostEvent::FocusPrevious),
            ) if dialog_before == Some(ActiveGenericDialog::ViewSettings) => {
                dialog::focus_task(event)
            }
            other => self.update_inner(other),
        };
        // A transfer can encounter another conflict after its window starts
        // closing. Settle the decision through the usual cancel path.
        let mut tasks = vec![task];
        if self.show_next_conflict() {
            tasks.push(iced::widget::operation::focus(dialog::keep_both_id()));
        }
        while self.unattended() && self.model.conflicts.is_some() && !self.model.conflicts_busy {
            tasks.push(self.reduce_cancel_conflicts(Msg::CancelConflicts));
            if !closing && let Some(summary) = self.model.status_message.clone() {
                self.notice(summary);
            }
            self.show_next_conflict();
        }
        let task = Task::batch(tasks);
        // A message that ended the search (navigation, closing the field,
        // narrowing it to the folder) also stops its walk.
        if !self.model.search_walking
            && let Some(walk) = self.search_walk.take()
        {
            walk.abort();
        }
        // Runs after every message: a peer overlay opened during the settings exit
        // would otherwise stay painted behind the outgoing surface until a stale
        // `ViewSettingsExitSettled`.
        settings_surface::sync(self);
        let dialog_after = self.active_generic_dialog();
        let stacked = dialog_after
            .clone()
            .filter(|key| *key != ActiveGenericDialog::ViewSettings);
        let current = self.dialogs.topmost().cloned();
        let stack_focus = match (current, stacked.clone()) {
            (None, Some(key)) => {
                let invoker = opening_invoker
                    .clone()
                    .or_else(|| self.generic_dialog_fallback_invoker(key.clone()));
                self.dialogs.open(key, invoker)
            }
            (Some(key), None) => {
                self.dialogs
                    .dismiss(&key, enzui_core::modal::DismissCause::DefaultAction)
                    .1
            }
            (Some(from), Some(to)) if from != to => self.dialogs.hand_off(&from, to),
            _ => Task::none(),
        };
        if let Some(key) = stacked {
            let busy = (key == ActiveGenericDialog::Conflict && self.model.conflicts_busy)
                || (key == ActiveGenericDialog::BulkRename && self.model.bulk_rename_busy);
            let policy = if busy {
                enzui_widgets::modal_host::alert_dismiss_policy()
            } else {
                enzui_widgets::modal_host::modal_dismiss_policy()
            };
            self.dialogs.set_policy(&key, policy);
        }
        let opened_rename = dialog_before != Some(ActiveGenericDialog::BulkRename)
            && dialog_after == Some(ActiveGenericDialog::BulkRename);
        let opened_attach = dialog_before != Some(ActiveGenericDialog::Attach)
            && dialog_after == Some(ActiveGenericDialog::Attach);
        let opened_conflict = dialog_before != Some(ActiveGenericDialog::Conflict)
            && dialog_after == Some(ActiveGenericDialog::Conflict);
        let opened_unlock = dialog_before != Some(ActiveGenericDialog::Unlock)
            && dialog_after == Some(ActiveGenericDialog::Unlock);
        let settings_focus = match (dialog_before, dialog_after) {
            (before, Some(ActiveGenericDialog::ViewSettings))
                if before != Some(ActiveGenericDialog::ViewSettings) =>
            {
                self.settings_invoker = opening_invoker.or_else(|| {
                    self.generic_dialog_fallback_invoker(ActiveGenericDialog::ViewSettings)
                });
                dialog::settings_focus_task(self.model.settings_page)
            }
            (Some(ActiveGenericDialog::ViewSettings), None) => {
                let invoker = self.settings_invoker.take();
                dialog::restore_focus_task(
                    dismissal_event.unwrap_or(ModalHostEvent::Dismissed(
                        enzui_core::modal::DismissCause::CloseButton,
                    )),
                    invoker.as_ref(),
                )
            }
            _ => Task::none(),
        };
        // Modal entry otherwise overrides a dialog's own initial focus.
        let stack_focus = if opened_conflict {
            stack_focus.chain(iced::widget::operation::focus(crate::dialog::keep_both_id()))
        } else if opened_rename {
            stack_focus.chain(match self.model.bulk_rename.as_ref() {
                Some(state) if state.is_single() => {
                    iced::widget::operation::focus(crate::dialog::rename_one_id())
                }
                Some(state) => state.name.focus(crate::bulk_rename::NAME_FIELD),
                None => Task::none(),
            })
        } else if opened_unlock {
            stack_focus.chain(iced::widget::operation::focus(
                crate::dialog::unlock_passphrase_id(),
            ))
        } else if opened_attach
            && self.model.attach.as_ref().is_some_and(|attach| {
                attach.service_target.is_some() && !attach.username.is_empty()
            })
        {
            stack_focus.chain(iced::widget::operation::focus(
                crate::dialog::sign_in_password_id(),
            ))
        } else {
            stack_focus
        };
        let focus_task = Task::batch([stack_focus, settings_focus]);
        let projection = if search_changed {
            self.model.list_scroll_y = 0.0;
            self.model.grid_scroll_y = 0.0;
            Task::batch([
                self.project_listing(previous_query.as_deref()),
                Self::scroll_directory_to_top(),
            ])
        } else if refresh_projection {
            self.project_listing(previous_query.as_deref())
        } else {
            Task::none()
        };
        self.reconcile_open_context_menu();
        self.reconcile_folder_sizes();
        let shared = &mut *self.shared;
        shared
            .shell_activity
            .sync_downloads(&shared.activity_center);
        self.reconcile_transfer_failure_toast();
        if let Some((id, entry)) = self.trash_undo_toast
            && self
                .model
                .shared
                .journal
                .peek_undo()
                .is_none_or(|top| top.id != entry)
        {
            self.toasts.dismiss(id);
            self.trash_undo_toast = None;
        }
        // Arms only the earliest terminal expiry, so idle activity never polls.
        let now = self.activity_now_ms();
        let shared = &mut *self.shared;
        let _ = shared.activity_schedule.sync(&shared.activity_center, now);
        // An unchanged earliest deadline keeps its armed identity, so unrelated
        // messages never restart or duplicate the wake.
        self.toasts
            .sync_expiry(&mut self.toast_expiry, std::time::Instant::now());
        // Thumbnail scheduling runs as a post-pass so every turn applies the same
        // bounded visible-window policy. Listing calls waiting on this turn's
        // folder load are answered here too.
        #[cfg(feature = "center")]
        let waiting_calls = self.answer_waiting_center_calls();
        #[cfg(not(feature = "center"))]
        let waiting_calls = Task::none();
        #[cfg(feature = "center")]
        let graceful_stop = self.reconcile_graceful_stop();
        #[cfg(not(feature = "center"))]
        let graceful_stop = Task::none();
        let background_jobs = self.reconcile_background_jobs();
        Task::batch([
            a11y_pending,
            background_jobs,
            task,
            focus_task,
            projection,
            self.schedule_thumbnails(),
            self.schedule_dialog_previews(),
            self.schedule_inspector(),
            waiting_calls,
            graceful_stop,
        ])
    }

    pub(crate) fn update_inner(&mut self, message: Msg) -> Task<Msg> {
        match message {
            Msg::Acceptance(..) => self.nav_acceptance(message),
            Msg::Theme(..) => self.nav_theme(message),
            Msg::A11yWake(..) => self.nav_a11y_wake(message),
            Msg::DirLoaded { .. } => self.nav_dir_loaded(message),
            Msg::ProjectionReady {
                source,
                policy,
                provider,
            } => {
                let current = if policy.recursive() {
                    &self.model.search_results
                } else {
                    &self.model.entries
                };
                let old = if std::sync::Arc::ptr_eq(&source, current)
                    && policy == model::ProjectionPolicy::from_model(&self.model)
                {
                    std::mem::replace(&mut self.model.visible_provider, *provider)
                } else {
                    *provider
                };
                Task::perform(crate::shell_work::run(move || drop((source, old))), |()| {
                    Msg::Noop
                })
            }
            Msg::SelectionReady {
                revision,
                rows,
                selection,
            } => {
                if self.model.selection.revision == revision
                    && self.model.visible_provider.revision == rows
                {
                    self.model.selection = selection;
                }
                Task::none()
            }
            Msg::DirPreview {
                generation,
                entries,
            } => {
                if self.model.screen == Screen::Directory
                    && self.model.listing_pending
                    && self.model.load_generation == generation
                    && self.model.entries.is_empty()
                    && !self.dir_watch_pending_rescan
                    && !self.model.search_active
                {
                    self.model.set_entries(entries);
                }
                Task::none()
            }
            Msg::DirPrepared { .. } => self.nav_dir_prepared(message),
            Msg::TypedPathChecked { .. } => self.reduce_typed_path_checked(message),
            Msg::WatchRescanDue { generation } => self.consume_watch_rescan_due(generation),
            Msg::ListingVerified(check) => self.consume_listing_verified(check),
            Msg::NetworkRefreshDue => self.verify_listing(),
            Msg::WindowFocus(focused) => {
                if self.network_refresh.focus(focused) && !self.dir_load_in_flight {
                    self.verify_listing()
                } else {
                    iced::window::invalidate(iced::window::Invalidation::none())
                }
            }
            Msg::ItemDropValidated(validated) => self.finish_item_drop(*validated),
            Msg::ListingSlow { generation } => {
                if generation == self.model.load_generation && self.model.listing_pending {
                    self.model.listing_slow = true;
                }
                Task::none()
            }
            Msg::InspectorPropertiesReady { path, info } => {
                // The selected path is the guard: a reload of the same
                // folder in between does not make these details stale.
                if self.model.inspector_pending.as_ref() == Some(&path) {
                    self.model.inspector_properties = info;
                }
                Task::none()
            }
            Msg::DrivesLoaded(..) => self.nav_drives_loaded(message),
            Msg::ListScrolled(..) => self.nav_list_scrolled(message),
            Msg::GridScrollSettled => self.settle_grid_scroll(),
            Msg::ThumbnailRetryDue => {
                self.thumbnail_retry_armed = false;
                Task::none()
            }
            Msg::GridScrolled(..) => self.nav_grid_scrolled(message),
            Msg::DownloadsScrolled(..) => self.nav_downloads_scrolled(message),
            Msg::ThumbnailLoaded(..) => self.nav_thumbnail_loaded(message),
            Msg::DialogPreviewLoaded(outcome) => {
                self.dialog_preview_loaded(outcome);
                Task::none()
            }
            Msg::CapturePrepared { .. } => self.nav_capture_prepared(message),
            Msg::NavigateTo(..) => self.nav_navigate_to(message),
            #[cfg(feature = "center")]
            Msg::Center(event) => self.center_event(event),
            #[cfg(feature = "center")]
            Msg::ApplicationWake => self.application_wake(),
            #[cfg(feature = "center")]
            Msg::BackgroundTaskRefused(error) => {
                eprintln!("enzim-files: background task refused: {error}");
                Task::none()
            }

            Msg::NavigateScreen(..) => self.nav_navigate_screen(message),
            Msg::GoBack => self.nav_history(false, false),
            Msg::GoForward => self.nav_history(true, false),
            Msg::HistoryButton { forward } => self.nav_history(forward, true),
            Msg::GoUp => self.nav_go_up(message),
            Msg::OpenEntry(..) => self.nav_open_entry(message),
            Msg::TrashSelection => self.reduce_trash_selection(message),
            Msg::TrashFinished { .. } => self.reduce_trash_finished(message),
            Msg::TrashLoaded { .. } => self.reduce_trash_loaded(message),
            Msg::PrivateTrashMigrated { moved } => {
                if moved > 0 && self.model.screen == Screen::Trash {
                    self.dispatch_trash_load()
                } else {
                    Task::none()
                }
            }
            Msg::SelectTrashEntry { .. } => self.reduce_select_trash_entry(message),
            Msg::RestoreFromTrash(..) => self.reduce_restore_from_trash(message),
            Msg::TrashRestorePlanned { .. } => self.reduce_trash_restore_planned(message),
            Msg::TrashRestoreFinished { .. } => self.reduce_trash_restore_finished(message),
            Msg::AskDeleteTrashEntry(..) => self.reduce_ask_delete_trash_entry(message),
            Msg::TrashContextRowActivated(..) => self.reduce_trash_context_row_activated(message),
            Msg::EmptyTrash => self.reduce_empty_trash(message),
            Msg::TrashEmptied { .. } => self.reduce_trash_emptied(message),
            Msg::AskPermanentDelete => self.reduce_ask_permanent_delete(message),
            Msg::CancelPermanentDelete => self.reduce_cancel_permanent_delete(message),
            Msg::ConfirmPermanentDelete => self.reduce_confirm_permanent_delete(message),
            Msg::DeleteConfirmEvent(..) => self.reduce_delete_confirm_event(message),
            Msg::PermanentDeleteFinished { .. } => self.reduce_permanent_delete_finished(message),
            Msg::NewFolder => self.reduce_new_folder(message),
            Msg::NewFile => self.reduce_new_file(message),
            Msg::CreationFinished(..) => self.reduce_creation_finished(message),
            Msg::OpenActivated(path, chosen, token) => {
                self.open_activated(path, chosen, token.and_then(std::sync::Arc::into_inner))
            }
            Msg::OpenLaunched { .. } => self.reduce_open_launched(message),
            Msg::SetViewMode(..) => {
                self.model.settings_menu = None;
                self.view_set_view_mode(message)
            }
            Msg::OpenSettingsMenu(menu) => {
                self.model.settings_menu = Some(menu);
                Task::none()
            }
            Msg::CloseSettingsMenus => {
                self.model.settings_menu = None;
                Task::none()
            }
            Msg::SortBy(..) => self.view_sort_by(message),
            Msg::SetSortKey(..) => {
                self.model.settings_menu = None;
                self.view_set_sort_key(message)
            }
            Msg::SetSortAscending(..) => {
                self.model.settings_menu = None;
                self.view_set_sort_ascending(message)
            }
            Msg::ToggleHidden => self.view_toggle_hidden(message),
            Msg::ToggleFoldersFirst => self.view_toggle_folders_first(message),
            Msg::ToggleSingleClick => self.view_toggle_single_click(message),
            Msg::ToggleAutoEmptyTrash => self.view_toggle_auto_empty_trash(message),
            Msg::ToggleColoredFileIcons => self.view_toggle_colored_file_icons(message),
            Msg::ToggleColumn(..) => self.view_toggle_column(message),
            Msg::ToggleGridInfo(..) => self.view_toggle_grid_info(message),
            Msg::ViewSettingsSaved(..) => self.view_view_settings_saved(message),
            Msg::ViewSettingsLoaded(..) => self.view_view_settings_loaded(message),
            Msg::ToggleDetails => self.view_toggle_details(message),
            Msg::ToggleViewSettings => self.view_toggle_view_settings(message),
            Msg::ViewSettingsExitSettled(..) => self.view_view_settings_exit_settled(message),
            Msg::ToggleToolbarOverflow => self.view_toggle_toolbar_overflow(message),
            Msg::CloseToolbarOverflow => self.view_close_toolbar_overflow(message),
            Msg::FilesMenu(event) => self.view_files_menu(&event),
            Msg::AboutLink(link) => {
                link.open();
                Task::none()
            }
            Msg::SelectSettingsPage(..) => self.view_select_settings_page(message),
            Msg::ShowProperties(..) => self.view_show_properties(message),
            Msg::PropertiesShortcut => {
                let path = self
                    .model
                    .selection
                    .active()
                    .filter(|path| self.model.entry_for_path(path).is_some())
                    .cloned();
                path.map_or_else(Task::none, |path| {
                    self.view_show_properties(Msg::ShowProperties(path))
                })
            }

            Msg::PropertiesDetails(open) => {
                self.model.properties_details = open;
                Task::none()
            }
            Msg::PropertiesBackup(generation, text) => {
                if generation == self.model.properties_generation && self.model.properties.is_some()
                {
                    self.model.backup_status = Some(text);
                }
                Task::none()
            }
            Msg::PropertiesAccess(index) => {
                if let Some(info) = self.model.properties.as_mut().filter(|info| info.editable) {
                    if let Some(mode) = info.preset_modes().get(index) {
                        let baseline = info.baseline_mode;
                        info.set_mode_bits(*mode);
                        info.baseline_mode = baseline;
                    }
                    self.model.properties_details = true;
                }
                Task::none()
            }
            Msg::TogglePermissionBit { .. } => self.view_toggle_permission_bit(message),
            Msg::ApplyPermissions => self.view_apply_permissions(message),
            Msg::PropertiesRecursiveSizeReady { .. } => {
                self.view_properties_recursive_size_ready(message)
            }
            Msg::BeginBulkRename => self.view_begin_bulk_rename(message),
            Msg::RemovableDevicesLoaded(..) => self.reduce_removable_devices_loaded(message),
            Msg::DeviceAction(..) => self.reduce_device_action(message),
            Msg::ConfirmDeviceAction => self.reduce_confirm_device_action(message),
            Msg::CancelDeviceAction => self.reduce_cancel_device_action(message),
            Msg::DeviceActionFinished { .. } => self.reduce_device_action_finished(message),
            Msg::StorageLoaded(..) => self.reduce_storage_loaded(message),
            Msg::ServerSharesLoaded(shares) => {
                self.model.server_shares = shares;
                Task::none()
            }
            Msg::MountDiskImage(path) => self.reduce_mount_disk_image(path),
            Msg::OpenStorage(..) | Msg::UnmountStorage(..) => {
                self.reduce_storage_operation(message)
            }
            Msg::StorageOperationFinished { .. } => self.reduce_storage_finished(message),
            Msg::MountServiceFinished { .. } => self.reduce_mount_service_finished(message),
            Msg::OpenLocationContextMenu(..)
            | Msg::ShowLocationMenu(..)
            | Msg::DeviceRowPressed { .. }
            | Msg::LocationAction(..)
            | Msg::LocationUpdated { .. }
            | Msg::LocationRenameChanged(..)
            | Msg::LocationShareChosen(..)
            | Msg::ConfirmLocationDialog
            | Msg::CloseLocationDialog => self.reduce_location(message),
            Msg::UnlockPassphraseChanged(..)
            | Msg::ToggleUnlockRevealed
            | Msg::RememberUnlock(..)
            | Msg::UseSavedUnlock
            | Msg::ConfirmUnlock
            | Msg::CloseUnlock => self.reduce_unlock(message),
            Msg::FormatLabelChanged(..)
            | Msg::FormatFileSystemChosen(..)
            | Msg::SetFormatWholeDrive(..)
            | Msg::FormatEncryption(..)
            | Msg::FormatSecret(..)
            | Msg::RevealFormatSecret(..)
            | Msg::ReviewFormat
            | Msg::ConfirmFormat
            | Msg::CloseFormat
            | Msg::FormatFinished { .. }
            | Msg::OpenFormatted => self.reduce_format(message),
            Msg::ShowAddCloud
            | Msg::CloudProviderChosen(..)
            | Msg::CloudServerChanged(..)
            | Msg::ConfirmCloudServer
            | Msg::CloudBack
            | Msg::CloudAdded { .. }
            | Msg::CancelCloudSignIn
            | Msg::OpenCloudDrive
            | Msg::CloseCloud => self.reduce_cloud(message),

            Msg::PhonesLoaded(..) => self.reduce_phones_loaded(message),
            Msg::OpenPhone(..) => self.reduce_open_phone(message),
            Msg::PhoneOpened { .. } => self.reduce_phone_opened(message),
            Msg::InlineRenameChanged(..) => self.view_inline_rename_changed(message),
            Msg::CommitInlineRename => self.view_commit_inline_rename(message),
            Msg::InlineRenameBlurred => self.view_inline_rename_blurred(message),
            Msg::CancelInlineRename => self.view_cancel_inline_rename(message),
            Msg::CancelBulkRename => self.view_cancel_bulk_rename(message),
            Msg::BulkRenameDirectChanged(..) => self.view_bulk_rename_direct_changed(message),
            Msg::BulkRenameName(event) => match self.model.bulk_rename.as_mut() {
                Some(state) => state.edit_name(event),
                None => Task::none(),
            },
            Msg::BulkRenameAdd(piece) => match self.model.bulk_rename.as_mut() {
                Some(state) => state.add(piece),
                None => Task::none(),
            },
            Msg::BulkRenameOption(option) => match self.model.bulk_rename.as_mut() {
                Some(state) => state.set(option),
                None => Task::none(),
            },
            Msg::ApplyBulkRename => self.view_apply_bulk_rename(message),
            Msg::BulkRenameFinished { .. } => self.view_bulk_rename_finished(message),

            Msg::CutSelection | Msg::CopySelection => self.reduce_cut_selection(message),
            Msg::PasteShortcut => self.reduce_paste_shortcut(message),
            Msg::DownloadLinkPasted(..) => self.reduce_download_link_pasted(message),
            Msg::PasteHere => self.reduce_paste_here(message),
            Msg::FileClipboardFinished(..) => self.reduce_file_clipboard_finished(message),
            Msg::CopyPreviewSelection(..) => self.reduce_copy_preview_selection(message),
            Msg::FileItemDropped(..) => self.reduce_file_item_dropped(message),
            Msg::BeginMoveSelectionToFolder => self.reduce_begin_move_selection_to_folder(message),
            Msg::BeginCopySelectionToFolder => self.reduce_begin_copy_selection_to_folder(message),
            Msg::MoveSelectionToFolder(..) => self.reduce_move_selection_to_folder(message),
            Msg::CopySelectionToFolder(..) => self.reduce_copy_selection_to_folder(message),
            Msg::ExtractArchive { .. } => self.reduce_extract_archive(message),
            Msg::BeginExtractArchiveTo(..) => self.reduce_begin_extract_archive_to(message),
            Msg::CompressSelection(..) => self.reduce_compress_selection(message),
            Msg::OpenArchiveExternally(path) => self.start_extract_archive(path, None, true),
            Msg::ArchiveHandlerResolved { .. } => self.nav_archive_handler_resolved(message),
            Msg::ArchiveProgress => self.update_archive_progress(),
            Msg::ArchiveSettled { .. } => self.reduce_archive_settled(message),
            Msg::MeasureFolder(..) => self.reduce_measure_folder(message),
            Msg::CancelFolderMeasure(..) => self.reduce_cancel_folder_measure(message),
            Msg::FolderMeasure { .. } => self.reduce_folder_measure(message),
            // A right click elsewhere settles an in-place rename, as a left
            // click does (a right click leaves the field focused).
            Msg::OpenContextMenu(..) => {
                let settle = self.settle_inline_rename();
                Task::batch([settle, self.reduce_open_context_menu(message)])
            }
            Msg::OpenSidebarContextMenu(..) => {
                let settle = self.settle_inline_rename();
                Task::batch([settle, self.reduce_open_sidebar_context_menu(message)])
            }
            Msg::OpenBackgroundContextMenu(..) => {
                let settle = self.settle_inline_rename();
                Task::batch([settle, self.reduce_open_background_context_menu(message)])
            }

            Msg::ContextMenuEvent(..) => self.reduce_context_menu_event(message),
            Msg::BackgroundContextRowActivated(..) => {
                self.reduce_background_context_row_activated(message)
            }
            Msg::ContextRowActivated(..) => self.reduce_context_row_activated(message),
            Msg::BeginPaste { .. } => self.reduce_begin_paste(message),
            Msg::PastePlanned { .. } => self.reduce_paste_planned(message),
            Msg::PasteProgress(activity, fraction) => {
                use enzui_core::operation_activity::{ActivityProgress, LivePhase};
                let now = self.activity_now_ms();
                let was_waiting = self.conflict_waiting_for_share();
                if let Some(wait) = self.copy_waits.get(&activity.key) {
                    wait.show(&mut self.shared.activity_center, activity.key, now);
                }
                if !was_waiting && self.conflict_waiting_for_share() {
                    self.model.all_activity_open = true;
                }
                let phase = match fraction {
                    Some(fraction) => {
                        let _ = self.shared.activity_center.progress(
                            activity.key,
                            activity.generation,
                            ActivityProgress::Fraction(fraction),
                        );
                        LivePhase::Running
                    }
                    None => LivePhase::Waiting,
                };
                let _ = self.shared.activity_center.set_live_phase(
                    activity.key,
                    activity.generation,
                    phase,
                );
                Task::none()
            }
            Msg::PasteExecuted { .. } => self.reduce_paste_executed(message),
            Msg::SetApplyToAllConflicts(..) => self.reduce_set_apply_to_all_conflicts(message),
            Msg::CancelConflicts => self.reduce_cancel_conflicts(message),
            Msg::ResolveConflict(..) => self.reduce_resolve_conflict(message),
            Msg::ConflictBatchFinished { .. } => self.reduce_conflict_batch_finished(message),

            Msg::ToggleSearch => self.reduce_toggle_search(message),
            Msg::CloseSearch => self.reduce_close_search(message),
            Msg::SearchChanged(..) => self.reduce_search_changed(message),
            Msg::SetSearchScope(..) => self.reduce_set_search_scope(message),
            Msg::SearchResultsReady { .. } => self.reduce_search_results_ready(message),
            Msg::ClearSearchFilters => self.reduce_clear_search_filters(message),
            Msg::ToggleFilters => self.reduce_toggle_filters(message),
            Msg::SearchFiltersOpenChanged(..) => self.reduce_search_filters_open_changed(message),
            Msg::SetFilterType(..) => self.reduce_set_filter_type(message),
            Msg::SetFilterDate(..) => self.reduce_set_filter_date(message),
            Msg::BeginPathEdit => self.reduce_begin_path_edit(message),
            Msg::PathDraftChanged(..) => self.reduce_path_draft_changed(message),
            Msg::PathSuggestionsReady { .. } | Msg::PathSuggestionAccepted(..) => {
                self.reduce_path_suggestion(message)
            }
            Msg::CommitPathEdit => self.reduce_commit_path_edit(message),
            Msg::CancelPathEdit => self.reduce_cancel_path_edit(message),
            Msg::DismissPathEdit => self.reduce_dismiss_path_edit(message),
            Msg::CopyCwdPath => self.reduce_copy_cwd_path(message),
            Msg::CopyRowPath(..) => self.reduce_copy_row_path(message),
            Msg::CopyImageText(path) => self.copy_image_text(path),
            Msg::ImageTextReady(generation, result) => self.image_text_ready(generation, result),

            Msg::RowClickPrimary { .. } => self.reduce_row_click_primary(message),
            Msg::SelectOnly(..) => self.reduce_select_only(message),
            Msg::SpaceOnRow(..) => self.reduce_space_on_row(message),
            Msg::ToggleSelect(..) => self.reduce_toggle_select(message),
            Msg::SelectRange(..) => self.reduce_select_range(message),
            Msg::SelectAll => self.reduce_select_all(message),
            Msg::ClearSelection => self.reduce_clear_selection(message),
            Msg::MoveSelection { .. } => self.reduce_move_selection(message),
            Msg::TypeAhead(..) => self.reduce_type_ahead(message),
            Msg::Zoom(..) => self.view_zoom(message),
            Msg::OpenInTerminal(..) => self.view_open_in_terminal(message),
            Msg::Project(message) => self.project_message(message),
            Msg::History(message) => self.history_message(message),
            Msg::TemplatesScanned(..) => self.reduce_templates_scanned(message),
            Msg::NewTab
            | Msg::CloseTab(..)
            | Msg::SwitchTab(..)
            | Msg::NextTab
            | Msg::PreviousTab
            | Msg::ToggleTabList => self.reduce_tabs(message),
            Msg::FolderIdentitiesScanned { .. }
            | Msg::ShowFolderColor(..)
            | Msg::CloseFolderColor
            | Msg::SetFolderColor(..)
            | Msg::FolderColorIdentified { .. } => self.reduce_folder_color(message),
            Msg::DuplicateSelection | Msg::LinkSelection | Msg::LinkSources { .. } => {
                self.reduce_create_batch(message)
            }
            Msg::PasteAsLink => self.begin_file_paste(true),
            Msg::CreatedBatch { .. } => self.reduce_created_batch(message),
            Msg::NewFromTemplate(..) => self.reduce_new_from_template(message),
            Msg::TerminalLaunched(..) => self.view_terminal_launched(message),
            Msg::SetTerminalCommand(..) => self.view_set_terminal_command(message),
            Msg::OpenSelectMatching => self.reduce_open_select_matching(message),
            Msg::CloseSelectMatching => self.reduce_close_select_matching(message),
            Msg::SelectMatchingDraftChanged(..) => {
                self.reduce_select_matching_draft_changed(message)
            }
            Msg::SelectMatchingSubmit => self.reduce_select_matching_submit(message),

            Msg::MarqueeResolved(..) | Msg::MarqueePreview(..) => {
                self.reduce_marquee_resolved(message)
            }
            Msg::SidebarState(state) => {
                self.model.nav = state;
                Task::none()
            }
            Msg::ToggleSidebar => self.reduce_toggle_sidebar(message),
            Msg::FocusNext => self.reduce_focus_next(message),
            Msg::FocusPrevious => self.reduce_focus_previous(message),
            Msg::ClearFocus(window) if self.main_window == Some(window) => {
                self.reduce_clear_focus(message)
            }
            Msg::ClearFocus(..) => self.reduce_clear_focus_2(message),
            Msg::WindowResized(..) => self.reduce_window_resized(message),
            Msg::WindowRescaled(window, scale) => {
                if self.main_window == Some(window) {
                    self.window_scale = scale;
                }
                Task::none()
            }
            Msg::GridLayoutSettled => self.reduce_grid_layout_settled(message),
            Msg::Window(..) => self.reduce_window(message),
            Msg::MainWindowOpened(..) => self.reduce_main_window_opened(message),
            Msg::ActivityWindowTagged(id, tag, queued) => {
                if self.main_window == Some(id) {
                    self.shared.shell_activity.confirm_tag(tag, queued);
                }
                Task::none()
            }
            Msg::OpenPreview(..) => self.reduce_open_preview(message),
            Msg::StepPreview(id, direction) => self.step_preview(id, direction),
            Msg::PreviewStepped(id, item) => self.preview_stepped(id, *item),
            Msg::PreviewSelection(..) => self.reduce_preview_selection(message),
            Msg::WindowContextMenu(window) if self.main_window == Some(window) => {
                self.keyboard_context_menu(None)
            }
            Msg::WindowContextMenu(_) => Task::none(),
            Msg::KeyboardContextMenu(row) => self.keyboard_context_menu(row),
            Msg::OpenSelection(..) => self.reduce_open_selection(message),
            Msg::PreviewPrepared(..) => self.reduce_preview_prepared(message),
            Msg::ArchivePreviewLoaded(..)
            | Msg::PreviewMediaWake(..)
            | Msg::PreviewMediaFrame(..)
            | Msg::PreviewMediaControl(..)
            | Msg::PreviewPdfPage(..)
            | Msg::PreviewPdfLoaded(..) => self.reduce_preview_content(message),
            Msg::PreviewWindowOpened(..) => self.reduce_preview_window_opened(message),
            Msg::CloseRequested(..) => self.reduce_close_requested(message),
            Msg::PreviewWindow(id, command) => {
                if command == enzui_widgets::title_bar_gesture::WindowCommand::Close {
                    self.reduce_close_requested(Msg::CloseRequested(id))
                } else {
                    command.into_task(id)
                }
            }
            Msg::CleanupDrainComplete => self.reduce_cleanup_drain_complete(message),
            Msg::ShutdownHelperDone(..) => self.reduce_shutdown_helper_done(message),
            Msg::WindowClosed(..) => self.reduce_window_closed(message),

            Msg::BeginInstallExtension
            | Msg::ReviewExtension(..)
            | Msg::ExtensionReviewed(..)
            | Msg::CancelExtensionReview
            | Msg::ConfirmInstallExtension
            | Msg::ExtensionsLoaded(..)
            | Msg::ChangeExtension(..)
            | Msg::ExtensionsChanged(..)
            | Msg::ExtensionDetails(..)
            | Msg::ShowDownloadsSettings(..)
            | Msg::ExtensionSettingEdited { .. }
            | Msg::SaveExtensionSettings(..)
            | Msg::AskRemoveExtension(..)
            | Msg::ConfirmRemoveExtension
            | Msg::RunExtension { .. }
            | Msg::ExtensionFinished(..)
            | Msg::CancelExtensionAction => self.reduce_extensions(message),
            Msg::Shortcut(..) | Msg::ShortcutsSaved(..) => self.reduce_shortcuts(message),
            Msg::ToggleFeature(..) => self.aux_toggle_feature(message),
            Msg::RetryFeatureSettings => self.aux_retry_feature_settings(message),
            Msg::ReplaceFeatureSettings => self.aux_replace_feature_settings(message),
            Msg::TorrentDownloadLimitChanged(..) => {
                self.aux_torrent_download_limit_changed(message)
            }
            Msg::TorrentUploadLimitChanged(..) => self.aux_torrent_upload_limit_changed(message),
            Msg::DownloadConcurrencyChanged(..) => self.aux_download_concurrency_changed(message),
            Msg::ApplyDownloadSettings => self.aux_apply_download_settings(message),
            Msg::RetryDownloadSettings => self.aux_retry_download_settings(message),
            Msg::RetireDownloadSettings => self.aux_retire_download_settings(message),
            Msg::Aria2Probed(..) => self.aux_aria2_probed(message),
            Msg::EditDownloadAddress(id) => {
                if self.model.shared.downloads.add.is_none()
                    && let Some(url) = self
                        .model
                        .shared
                        .downloads
                        .failed_address(id)
                        .map(str::to_owned)
                {
                    let task = self.reduce_show_add_download(Msg::ShowAddDownload);
                    if let Some(add) = &mut self.model.shared.downloads.add {
                        add.url = url;
                        add.replacing = Some(id);
                    }
                    return task;
                }
                Task::none()
            }
            Msg::ShowAddDownload => self.aux_show_add_download(message),
            Msg::CloseAddDownload => self.aux_close_add_download(message),
            Msg::AddDownloadUrlChanged(..) => self.aux_add_download_url_changed(message),
            Msg::ToggleDownloadAdvanced => self.aux_toggle_download_advanced(message),
            Msg::AddDownloadLimitChanged(..) => self.aux_add_download_limit_changed(message),
            Msg::EnqueueDownload => self.aux_enqueue_download(message),
            Msg::EnqueueTorrent(..) => self.aux_enqueue_torrent(message),
            Msg::DownloadAction(..) => self.aux_download_action(message),
            Msg::RemoveFailedDownloads(id) => self.remove_failed_downloads(id),
            Msg::TorrentTelemetry(..) => self.aux_torrent_telemetry(message),
            Msg::TransferEvent(..) => self.aux_transfer_event(message),
            Msg::TransferOutcome(..) => self.aux_transfer_outcome(message),
            Msg::PublicationReconciled(..) => self.aux_publication_reconciled(message),
            Msg::PausedDownloadCleaned(..) => self.aux_paused_download_cleaned(message),
            Msg::CleanupRetryTick => self.aux_cleanup_retry_tick(message),
            Msg::ActivityControl(..) => self.aux_activity_control(message),
            Msg::ShowActivityOverflow(..) => self.aux_show_activity_overflow(message),
            Msg::CloseAllActivity => self.aux_close_all_activity(message),
            Msg::ActivityPrune => self.aux_activity_prune(message),
            Msg::UnmountDrive(..) => self.aux_unmount_drive(message),
            Msg::DriveUnmounted { .. } => self.aux_drive_unmounted(message),
            Msg::PinDragHover(..) => self.aux_pin_drag_hover(message),
            Msg::PinDragLeave => self.aux_pin_drag_leave(message),
            Msg::PinDrop(..) => self.aux_pin_drop(message),
            Msg::ReorderSidebarPins(..) => self.aux_reorder_sidebar_pins(message),
            Msg::PinToSidebar(..) => self.aux_pin_to_sidebar(message),
            Msg::UnpinFromSidebar(..) => self.aux_unpin_from_sidebar(message),
            Msg::RetryPins => self.aux_retry_pins(message),
            Msg::RetirePins => self.aux_retire_pins(message),
            Msg::PickerParentReady(request, reply) => {
                self.picker.parent_ready(request, reply, self.main_window)
            }
            Msg::PickerFallback(event) => self.picker.handle(event),
            Msg::DownloadDestinationFallback(event) => {
                let (answered, focus) = self
                    .model
                    .shared
                    .downloads
                    .handle_destination_fallback(event);
                if answered {
                    Task::batch([focus, self.finish_download_destinations()])
                } else {
                    focus
                }
            }
            Msg::NativeFilesDropped { drop, target } => self.native_files_dropped(drop, target),
            Msg::NativeDropReceived(delivery) => self.native_drop_received(delivery),
            Msg::NativeContentDropped { drop, target } => self.native_content_dropped(drop, target),
            Msg::NativeContentSaved(delivery) => self.native_content_saved(delivery),
            Msg::StackDialog(_) => Task::none(),
            Msg::DesktopLaunchWake => self.desktop_launch_wake(),
            Msg::DesktopLaunchActivated => Task::none(),
            Msg::PortalTick => self.aux_portal_tick(message),
            Msg::DownloadPortalTick => self.finish_download_destinations(),
            Msg::PortalOutcome(..) => self.aux_portal_outcome(message),

            Msg::ScanDocument => Task::perform(
                async {
                    let bus = zbus::Connection::session().await?;
                    bus.call_method(
                        Some("dev.enzim.Scanner1"),
                        "/dev/enzim/Scanner1",
                        Some("dev.enzim.Scanner1"),
                        "Open",
                        &("",),
                    )
                    .await
                },
                |result| match result {
                    Ok(_) => Msg::Noop,
                    Err(_) => Msg::ScanUnavailable,
                },
            ),
            Msg::ScanUnavailable => {
                self.note_status("Could not open the scan dialog");
                Task::none()
            }
            Msg::PrintPdf(path) => Task::perform(
                async move {
                    use enzui_core::portal::PortalOutcome;
                    let Ok(request) = crate::shell_work::run(move || pdf_request(&path)).await
                    else {
                        return Msg::PrintFinished(false);
                    };
                    match request.send().await {
                        PortalOutcome::Completed(_) => Msg::PrintFinished(true),
                        PortalOutcome::Cancelled(_) => Msg::Noop,
                        _ => Msg::PrintFinished(false),
                    }
                },
                std::convert::identity,
            ),
            Msg::PrintFinished(success) => {
                self.note_status(if success {
                    "Sent to the printer"
                } else {
                    "Could not print the PDF"
                });
                Task::none()
            }
            Msg::ShowOpenWith(..) => self.remote_show_open_with(message),
            Msg::OpenWithQueried { .. } => self.remote_open_with_queried(message),
            Msg::CloseOpenWith => self.remote_close_open_with(message),
            Msg::OpenWithApp(..) => self.remote_open_with_app(message),
            Msg::OpenWithChooser(..) => self.remote_open_with_chooser(message),
            Msg::SetOpenWithAlways(..) | Msg::SetOpenWithCommand(..) => {
                self.remote_open_with_edited(message)
            }
            Msg::ConfirmOpenWith => self.remote_confirm_open_with(message),
            Msg::OpenWithLaunched { .. } => self.remote_open_with_launched(message),
            Msg::MimeDefaultPersisted { .. } => self.remote_mime_default_persisted(message),
            Msg::ShowAttach => self.remote_show_attach(message),
            Msg::CloseAttach => self.remote_close_attach(message),
            Msg::SetAttachProtocol(..) => self.remote_set_attach_protocol(message),
            Msg::AttachServerChanged(..) => self.remote_attach_server_changed(message),
            Msg::AttachShareChanged(..) => self.remote_attach_share_changed(message),
            Msg::AttachDomainChanged(..) => self.remote_attach_domain_changed(message),
            Msg::AttachUsernameChanged(..) => self.remote_attach_username_changed(message),
            Msg::AttachPasswordChanged(..) => self.remote_attach_password_changed(message),
            Msg::ToggleAttachPasswordRevealed => {
                self.remote_toggle_attach_password_revealed(message)
            }
            Msg::SetAttachRememberPassword(remember) => {
                if let Some(attach) = &mut self.model.attach {
                    attach.remember_password = remember;
                }
                Task::none()
            }
            Msg::DiscoverSmb => self.remote_discover_smb(message),
            Msg::AttachDiscovered(..) => self.remote_attach_discovered(message),
            Msg::AdoptDiscovered(..) => self.remote_adopt_discovered(message),
            Msg::ConfirmAttach => self.remote_confirm_attach(message),
            Msg::AttachMounted(..) => self.remote_attach_mounted(message),
            Msg::MountQuestionAsked(..) | Msg::MountQuestionAnswered(..) => {
                self.remote_mount_question(message)
            }
            Msg::DiscoverNetwork => self.remote_discover_network(message),
            Msg::NetworkDiscovered(..) => self.remote_network_discovered(message),
            Msg::OpenNetworkSettings => self.remote_open_network_settings(message),
            Msg::NetworkSettingsOpened(..) => self.remote_network_settings_opened(message),
            Msg::MountDiscovered(..) => self.remote_mount_discovered(message),
            Msg::CancelNetworkOperation => self.remote_cancel_network_operation(message),

            Msg::DialogEvent(ModalHostEvent::Dismissed(_)) => self.tail_dialog_event(message),
            Msg::DialogEvent(ModalHostEvent::FocusNext | ModalHostEvent::FocusPrevious) => {
                self.tail_dialog_event_2(message)
            }
            Msg::OpenShortcuts => self.tail_open_shortcuts(message),
            Msg::CloseShortcuts => self.tail_close_shortcuts(message),
            Msg::Toast(..) => self.tail_toast(message),
            Msg::Refresh => self.tail_refresh(message),
            Msg::TreeWatch(..) => self.tail_tree_watch(message),
            Msg::WatchArmed { .. } => self.tail_watch_armed(message),
            Msg::ShellShortcut(..) => self.tail_shell_shortcut(message),
            Msg::UndoLastOperation => self.tail_undo_last_operation(message),
            Msg::RedoLastUndone => self.tail_redo_last_undone(message),
            Msg::JournalAttemptFinished { .. } => self.tail_journal_attempt_finished(message),
            Msg::ResolveJournalConflict { .. } => self.tail_resolve_journal_conflict(message),

            Msg::NoticeSent => {
                self.notice_sent();
                Task::none()
            }
            Msg::NewWindow(_) | Msg::Noop => Task::none(),
        }
    }

    // The daemon's window ID selects the preview or browser view.
    pub(crate) fn view_window(&self, id: iced::window::Id) -> Element<'_, Msg> {
        match self.previews.get(&id) {
            Some(p) => view::preview::view(
                p,
                self.preview_frames
                    .get(&id)
                    .and_then(enzui_widgets::video::LatestFramePresenter::handle),
                self.shared.themes.theme(),
                id,
            ),
            None => self.view(),
        }
    }
}

fn pdf_request(path: &std::path::Path) -> std::io::Result<enzui_core::portal::print::PrintRequest> {
    use enzui_core::portal::print::{PrintFormat, PrintRequest};
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(
            rustix::fs::OFlags::NONBLOCK.bits() as i32 | rustix::fs::OFlags::NOFOLLOW.bits() as i32,
        )
        .open(path)?;
    let mut magic = [0; 5];
    if !file.metadata()?.is_file()
        || file.read_exact_at(&mut magic, 0).is_err()
        || &magic != b"%PDF-"
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(PrintRequest::with_dialog(file.into(), PrintFormat::Pdf)
        .title(path.file_name().unwrap_or_default().to_string_lossy()))
}
