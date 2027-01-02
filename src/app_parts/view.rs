// App view and subscriptions.

use super::*;

impl App {
    pub(crate) fn view(&self) -> Element<'_, Msg> {
        let shell = view::shell::view(
            &self.model,
            &self.shared.activity_center,
            self.shared.themes.theme(),
            self.window_height,
            self.native_drop_allowed(),
        );

        // A non-modal popover mounted below the dialog chain, so it never floats
        // over a dialog. Point-anchored at the `enz_context_target` hit, since
        // virtualised rows cannot be measured; the dismissing press is consumed.
        // Mounted every frame so opening it does not rebuild the scroller tree.
        let mut host = match &self.model.context_menu {
            Some(open) => {
                let generation = open.generation;
                open.menu
                    .host(shell, move |event| Msg::ContextMenuEvent(generation, event))
            }
            None => enzui_widgets::context_menu_host::enz_optional_point_context_menu_host(
                shell,
                None,
                |event| Msg::ContextMenuEvent(0, event),
            ),
        };
        let prefix = self.model.context_menu.as_ref().map_or_else(
            || "files-app-context-menu".to_owned(),
            |open| format!("files-app-context-menu-{}", open.generation),
        );
        host = host.id_prefix(prefix);
        if let Some(label) = context_menu::menu_label(&self.model) {
            host = host.label(label);
        }
        let shell: Element<'_, Msg> = host.into_element();
        // Every dialog gets the live viewport, so the presenter can cap only the
        // scrolling body at narrow rungs.
        let window = iced::Size::new(
            if self.window_width > 0.0 {
                self.window_width
            } else {
                1024.0
            },
            if self.window_height > 0.0 {
                self.window_height
            } else {
                900.0
            },
        );

        let shell = settings_surface::view_settings(
            self.shared.themes.theme(),
            &self.model,
            &self.shared.shortcuts,
            shell,
            window,
            self.model.view_settings_open,
            settings_surface::presentation_key(self),
        );
        let shell = self.dialogs.view_with(
            shell,
            |_| self.generic_dialog_surface(window),
            Msg::StackDialog,
            |key, host| {
                use ActiveGenericDialog as Dialog;
                let label = match key {
                    Dialog::Conflict => crate::i18n::tr("File conflict"),
                    Dialog::BulkRename => crate::i18n::tr("Rename"),
                    Dialog::Properties => crate::i18n::tr("Properties"),
                    Dialog::OpenWith => crate::i18n::tr("Open With"),
                    Dialog::Attach => match self.model.attach.as_ref() {
                        Some(state) if state.service_target.is_some() => {
                            crate::i18n::tr(crate::dialog::SIGN_IN_TITLE)
                        }
                        Some(state) if state.service => {
                            crate::i18n::tr(crate::dialog::CONNECT_TITLE)
                        }
                        _ => crate::i18n::tr("Attach network location"),
                    },
                    Dialog::AddDownload => crate::i18n::tr(crate::downloads::ADD_DOWNLOAD_LABEL),
                    Dialog::SelectMatching => {
                        crate::i18n::tr(crate::view::shell::SELECT_MATCHING_TITLE)
                    }
                    Dialog::Shortcuts => crate::i18n::tr("Keyboard Shortcuts"),
                    Dialog::AllActivity => crate::i18n::tr("All activity"),
                    Dialog::FolderColor => crate::i18n::tr("Folder Color"),
                    Dialog::DeviceConfirm => {
                        if self
                            .model
                            .pending_device_confirm
                            .as_ref()
                            .is_some_and(|(_, op)| *op == crate::devices::DeviceOp::PowerOff)
                        {
                            crate::i18n::tr("Safely Remove")
                        } else {
                            crate::i18n::tr("Eject")
                        }
                    }
                    Dialog::MountQuestion => crate::i18n::tr("Verify the server"),
                    Dialog::Unlock => crate::i18n::tr(crate::dialog::UNLOCK_TITLE),
                    Dialog::Location => self
                        .model
                        .location_dialog
                        .as_ref()
                        .map_or("", crate::dialog::location_title),
                    Dialog::Format => crate::i18n::tr(crate::dialog::FORMAT_TITLE),
                    Dialog::Cloud => crate::i18n::tr(crate::dialog::CLOUD_TITLE),
                    Dialog::History => match self.model.history {
                        Some(crate::history::Dialog::Browse(_)) => {
                            crate::i18n::tr(crate::dialog::BROWSE_TITLE)
                        }
                        _ => crate::i18n::tr(crate::dialog::VERSIONS_TITLE),
                    },
                    Dialog::ViewSettings | Dialog::ExtensionSettings => crate::i18n::tr("Settings"),
                };
                host.label(label).alert(*key == Dialog::Conflict)
            },
        );
        let shell = dialog::delete_confirm(
            self.model.pending_permanent_delete.as_ref(),
            &self.model.delete_confirm_state,
            shell,
        );
        let presentation = shell;

        // The toast layer floats over the whole presentation, dialogs included: a
        // modal makes its background inert, which would withdraw an in-shell toast
        // from the accessibility tree. Both layers are always mounted, so a toast
        // arriving does not re-parent the browser.
        let presentation: Element<'_, Msg> = iced::widget::Stack::with_children(
            std::iter::once(presentation).chain(view::journal_prompt::overlay_if_any(&self.model)),
        )
        .into();
        enz_toast_layer(
            self.model.shared.downloads.destination_view(
                self.picker.view(presentation),
                Msg::DownloadDestinationFallback,
            ),
            (!self.toasts.is_empty()).then(|| self.toasts.view().map(Msg::Toast)),
            ToastOverlayPlacement::default(),
        )
    }
    fn generic_dialog_surface(&self, window: iced::Size) -> Element<'_, Msg> {
        if let Some(queue) = &self.model.conflicts
            && !self.conflict_waiting_for_share()
        {
            // First: a paused paste hidden behind another dialog could not finish.
            dialog::conflicts(&self.model, queue, self.model.conflicts_busy)
        } else if let Some(asked) = &self.model.mount_question {
            dialog::mount_question(self.shared.themes.theme(), &asked.question, window)
        } else if let Some(state) = &self.model.unlock {
            let detail = self
                .model
                .storage_locations
                .iter()
                .find(|location| location.id == state.id)
                .and_then(|location| location.service.as_ref()?.detail.clone());
            dialog::unlock(self.shared.themes.theme(), state, detail, window)
        } else if let Some(state) = &self.model.location_dialog {
            dialog::location(self.shared.themes.theme(), state, &self.model, window)
        } else if let Some(state) = &self.model.format {
            dialog::format(self.shared.themes.theme(), state, window)
        } else if let Some(state) = &self.model.cloud {
            dialog::cloud(
                self.shared.themes.theme(),
                state,
                &self.model.cloud_providers,
                window,
            )
        } else if let Some(state) = &self.model.bulk_rename {
            dialog::bulk_rename(state, self.model.bulk_rename_busy, window)
        } else if let Some((id, op)) = &self.model.pending_device_confirm {
            let label = self
                .model
                .removable_devices
                .iter()
                .find(|device| &device.id == id)
                .map_or_else(
                    || crate::i18n::tr("this drive"),
                    |device| device.label.as_str(),
                );
            dialog::device_confirm(self.shared.themes.theme(), label, *op, window)
        } else if let Some(info) = &self.model.properties {
            // Viewport-sized so the metadata can reflow to one column at 375.
            dialog::properties(
                &self.model,
                info,
                // `Apply Permissions` stays inert until a bit is edited.
                self.model.permissions_dirty(),
                (self.model.history_available
                    && info.local
                    && crate::history::covers(&self.model.home, &info.path))
                .then(|| crate::dialog::BackupInfo {
                    path: info.path.clone(),
                    dir: info.icon == "folder",
                    status: self.model.backup_status.clone(),
                    exclusion: crate::history::exclusion(&self.model.history_excluded, &info.path),
                }),
                crate::server_link::for_path(
                    &self.model.server_shares,
                    &self.model.storage_locations,
                    &info.path,
                ),
                window,
            )
        } else if let Some(ow) = &self.model.open_with {
            dialog::open_with(&self.model, ow, window)
        } else if let Some(attach) = &self.model.attach {
            dialog::attach(self.shared.themes.theme(), attach, window)
        } else if self.shared.download_dialog_owner == self.slot
            && let Some(add) = &self.model.shared.downloads.add
        {
            dialog::add_download(
                self.shared.themes.theme(),
                add,
                self.model.shared.downloads.backend,
                window,
            )
        } else if self.model.view_settings_open && self.model.downloads_settings_open {
            dialog::downloads_settings(&self.model)
        } else if self.model.view_settings_open
            && let Some(id) = &self.model.extension_expanded
        {
            dialog::extension_settings(&self.model, id)
        } else if self.model.select_matching_open {
            dialog::select_matching(self.shared.themes.theme(), &self.model, window)
        } else if self.model.shortcuts_open {
            dialog::shortcuts()
        } else if let Some(history) = &self.model.history {
            match history {
                crate::history::Dialog::Versions(d) => {
                    dialog::previous_versions(self.shared.themes.theme(), d, window)
                }
                crate::history::Dialog::Browse(d) => {
                    dialog::browse_history(self.shared.themes.theme(), d, window)
                }
            }
        } else if let Some(path) = &self.model.folder_color_dialog {
            dialog::folder_color(self.shared.themes.theme(), &self.model, path, window)
        } else if self.model.all_activity_open {
            // Fed the same centre as the surface, so it lists exactly its rows.
            dialog::all_activity(
                self.shared.themes.theme(),
                &self.shared.activity_center,
                window,
            )
        } else {
            iced::widget::Space::new().into()
        }
    }
    pub(crate) fn shared_subscriptions(&self) -> Subscription<Msg> {
        let retirement_retry = self.shared.close_pending.is_some()
            && self
                .shared
                .close_deadline
                .is_some_and(|deadline| std::time::Instant::now() < deadline);
        let cleanup_debt = self.model.shared.downloads.has_cleanup_debt()
            && !self.model.shared.downloads.is_owner_uncertain()
            && (self.shared.close_pending.is_none() || retirement_retry);
        let cleanup_tick =
            if cleanup_debt || self.shared.shutdown_helper.is_some() || retirement_retry {
                let interval = if self.shared.shutdown_helper.is_some() {
                    std::time::Duration::from_millis(100)
                } else {
                    std::time::Duration::from_secs(2)
                };
                iced::time::every(interval).map(|_| Msg::CleanupRetryTick)
            } else {
                Subscription::none()
            };

        let mut subscriptions = vec![
            cleanup_tick,
            self.shared
                .themes
                .subscription()
                .map(|event| Msg::Theme(Box::new(event))),
        ];
        if let Some(owner) = &self.shared.desktop_launch {
            subscriptions.push(
                owner
                    .service
                    .wake_subscription(1)
                    .map(|_| Msg::DesktopLaunchWake),
            );
        }
        let save_wake = self
            .model
            .shared
            .downloads
            .destination_completion_subscription();
        subscriptions.push(save_wake.map(|_| Msg::DownloadPortalTick));
        if let Some(deadline) = self.shared.activity_schedule.armed_deadline() {
            let remaining = deadline.saturating_sub(self.activity_now_ms()).max(1);
            subscriptions.push(
                iced::time::every(std::time::Duration::from_millis(remaining))
                    .map(|_| Msg::ActivityPrune),
            );
        }
        subscriptions.push(enzui_core::app_runtime::accessibility_wake_subscription(
            Msg::A11yWake,
        ));
        #[cfg(feature = "center")]
        subscriptions.push(self.center_subscription());
        #[cfg(feature = "center")]
        subscriptions.push(self.agent_subscription());
        Subscription::batch(subscriptions)
    }

    pub(crate) fn window_subscriptions(&self) -> Subscription<Msg> {
        let mut subscriptions = Vec::new();
        for (&id, preview) in &self.previews {
            if let crate::preview::PreviewContent::Media { player, .. } = &preview.content {
                subscriptions.push(
                    player
                        .service
                        .subscription()
                        .with(id)
                        .map(|(id, _)| Msg::PreviewMediaWake(id)),
                );
            }
        }
        let folder_wake = self.picker.completion_subscription();
        let open_wake = self.file_opener.completion_subscription();
        subscriptions.push(folder_wake.map(|_| Msg::PortalTick));
        subscriptions.push(open_wake.map(|_| Msg::PortalTick));
        subscriptions.push(self.dir_watch.delivery_subscription().map(Msg::TreeWatch));
        subscriptions.push(self.dir_watch.arm_subscription());
        if !self.model.storage_capture {
            subscriptions.push(crate::storage::subscription().map(Msg::StorageLoaded));
            subscriptions.push(crate::server_link::subscription().map(Msg::ServerSharesLoaded));
        }
        if self.archive_work.has_active() {
            subscriptions.push(
                iced::time::every(std::time::Duration::from_millis(150))
                    .map(|_| Msg::ArchiveProgress),
            );
        }
        if self.model.screen == Screen::Directory
            && !self.dir_load_in_flight
            && let Some(wait) = self.network_refresh.next_check()
        {
            subscriptions.push(iced::time::every(wait).map(|_| Msg::NetworkRefreshDue));
        }
        // One deadline-keyed wake while a toast can expire; nothing when idle.
        if let Some((deadline, wait)) = self.toast_expiry.armed() {
            subscriptions.push(
                iced::time::every(wait)
                    .with(deadline)
                    .map(|(_deadline, now)| Msg::Toast(ToastEvent::Tick(now))),
            );
        }
        use enzui_widgets::app_shell::acceptance_probe::{self, Arm};
        let rows = self.model.visible_provider.len() as usize;
        let ready = match acceptance_probe::selected_arm("files") {
            Some(Arm::Busy) => rows >= 1000,
            Some(Arm::Cheap) => rows <= 1,
            None => false,
        };
        subscriptions
            .push(acceptance_probe::subscription("files", ready, rows).map(Msg::Acceptance));
        Subscription::batch(subscriptions)
    }
}
