// Load, scroll, and navigation reducer arms.

use super::*;

impl App {
    pub(crate) fn nav_acceptance(&mut self, message: Msg) -> Task<Msg> {
        let Msg::Acceptance(_) = message else {
            unreachable!("misrouted message in nav_acceptance");
        };
        Task::none()
    }

    pub(crate) fn nav_theme(&mut self, message: Msg) -> Task<Msg> {
        let Msg::Theme(event) = message else {
            unreachable!("misrouted message in nav_theme");
        };
        let before = self.shared.themes.theme_generation();
        let task = self.shared.themes.update(*event);
        debug_assert!(
            self.shared.themes.theme_generation() >= before,
            "theme generations must be monotonic"
        );
        task.map(|event| Msg::Theme(Box::new(event)))
    }

    pub(crate) fn nav_a11y_wake(&mut self, message: Msg) -> Task<Msg> {
        let Msg::A11yWake(receipt) = message else {
            unreachable!("misrouted message in nav_a11y_wake");
        };
        enzui_widgets::a11y_actions::apply_accessibility_wake::<Msg>(receipt)
    }

    pub(crate) fn nav_dir_prepared(&mut self, message: Msg) -> Task<Msg> {
        let Msg::DirPrepared {
            path,
            generation,
            policy,
            mtime,
            missing,
            result,
        } = message
        else {
            unreachable!("misrouted directory snapshot");
        };
        let current = model::ProjectionPolicy::from_model(&self.model);
        if policy != current
            && !current.recursive()
            && self.model.cwd == path
            && generation == self.model.load_generation
            && result
                .as_ref()
                .is_ok_and(|(entries, _)| entries.len() >= 512)
        {
            // The sort or query changed while reading. Keep the same listing
            // owner until its replacement index is ready.
            return Task::perform(
                crate::shell_work::run(move || {
                    let result = result.map(|(entries, old)| {
                        let provider = model::FileEntryProvider::build(
                            &entries,
                            model::EntrySource::Directory,
                            &current,
                            &old,
                        );
                        (entries, provider)
                    });
                    Msg::DirPrepared {
                        path,
                        generation,
                        policy: current,
                        mtime,
                        missing,
                        result,
                    }
                }),
                |msg| msg,
            );
        }
        let listed_path = path.clone();
        let generation_seen = generation;
        let (result, provider) = match result {
            Ok((entries, provider)) => (
                Ok(entries),
                (policy == model::ProjectionPolicy::from_model(&self.model) && !policy.recursive())
                    .then_some(provider),
            ),
            Err(error) => (Err(error), None),
        };
        let accepted_now = self.model.screen == Screen::Directory
            && !self.dir_watch_pending_rescan
            && self.model.cwd == listed_path
            && self
                .listings_in_flight
                .get(&listed_path)
                .map_or(generation_seen, |adopted| (*adopted).max(generation_seen))
                == self.model.load_generation;
        let task = self.apply_dir_loaded(
            Msg::DirLoaded {
                path,
                generation,
                result,
            },
            provider,
        );
        // Keep the accepted listing's modification time, and run the check
        // its watch asked for.
        if accepted_now {
            if let Some(started) = self.rescan_started.take() {
                self.rescan_took = started.elapsed();
            }
            let restored = self.restored_folder.take();
            if missing && restored.as_ref() == Some(&listed_path) {
                return Task::batch([task, self.leave_missing_folder(&listed_path)]);
            }
            self.listed_mtime = Some((listed_path, mtime));
            if std::mem::take(&mut self.verify_after_listing) {
                return Task::batch([task, self.verify_listing()]);
            }
        }
        task
    }

    fn leave_missing_folder(&mut self, folder: &Path) -> Task<Msg> {
        let home = self.model.home.clone();
        if home == folder {
            return Task::none();
        }
        let name = folder.file_name().unwrap_or(folder.as_os_str());
        self.post_status(
            crate::i18n::format(
                "files-last-folder-is-gone-showing-home",
                &[("folder", name.to_string_lossy().into_owned())],
            ),
            ToastTone::Info,
        );
        let task = self.nav_navigate_to(Msg::NavigateTo(home));
        // Back would only return to the missing folder.
        self.model.back.clear();
        task
    }

    pub(crate) fn nav_dir_loaded(&mut self, message: Msg) -> Task<Msg> {
        self.apply_dir_loaded(message, None)
    }

    fn apply_dir_loaded(
        &mut self,
        message: Msg,
        provider: Option<model::FileEntryProvider>,
    ) -> Task<Msg> {
        let Msg::DirLoaded {
            path,
            generation,
            result,
        } = message
        else {
            unreachable!("misrouted message in nav_dir_loaded");
        };
        // The latest generation owns settlement even when waiting on an older read.
        let adopted = self
            .listings_in_flight
            .remove(&path)
            .map_or(generation, |adopted| adopted.max(generation));
        let accepted = self.model.screen == Screen::Directory
            && self.model.cwd == path
            && adopted == self.model.load_generation;
        let mut retire = Task::none();
        if accepted {
            let rescan = std::mem::take(&mut self.dir_watch_pending_rescan);
            // A mount can replace the directory underneath an in-flight read.
            if rescan && (adopted != generation || result.as_ref().map_or(true, Vec::is_empty)) {
                return self.reload();
            }
            self.dir_load_in_flight = false;
            self.model.listing_pending = false;
            self.model.listing_slow = false;
            if self.model.entries.len() >= 512 {
                let old = (
                    std::mem::take(&mut self.model.entries),
                    std::mem::take(&mut self.model.visible_provider),
                );
                retire = Task::perform(crate::shell_work::run(move || drop(old)), |()| Msg::Noop);
            }
            match result {
                Ok(entries) => match provider {
                    Some(provider) => self.model.set_prepared_entries(entries, provider),
                    None => self.model.set_entries(entries),
                },
                Err(e) => {
                    self.model.entries = Default::default();
                    self.model.load_error = Some(e);
                    self.model.refresh_visible_provider();
                }
            }
            self.model.pending_copy_folders.retain(|folder| {
                folder.activity.is_some()
                    || (self.dir_watch_pending_rescan
                        && folder.path.parent() == Some(path.as_path())
                        && !self
                            .model
                            .entries
                            .iter()
                            .any(|entry| entry.path == folder.path))
            });
            if rescan {
                let reload = self.reload();
                return Task::batch([retire, reload, self.main_window_scope()]);
            }
        }

        if accepted {
            // Select and focus an entry a completed operation named.
            let focus = match self.model.focus_after_load.take() {
                Some(path) if self.model.entries.iter().any(|entry| entry.path == path) => {
                    let index = self.model.visible_provider.rows.iter().position(|row| {
                        self.model
                            .projected_entry(row)
                            .is_some_and(|entry| entry.path == path)
                    });
                    let rename = self.model.rename_after_load.take() == Some(path.clone());
                    self.model.select_only(path);
                    let reveal =
                        index.map_or_else(Task::none, |index| self.reveal_active_row(index));
                    if rename {
                        // After the reveal, whose row focus would otherwise
                        // take the keyboard from the name field.
                        reveal.chain(self.update(Msg::BeginBulkRename))
                    } else {
                        reveal
                    }
                }
                _ => {
                    self.model.rename_after_load = None;
                    Task::none()
                }
            };
            // Learn the listed folders' identities for their colour tags.
            let has_tags = !self.model.shared.folder_colors.get().records().is_empty();
            let folders: Vec<PathBuf> = if has_tags {
                self.model
                    .entries
                    .iter()
                    .filter(|entry| entry.kind == model::EntryKind::Dir)
                    .map(|entry| entry.path.clone())
                    .collect()
            } else {
                Vec::new()
            };
            let identities = if folders.is_empty() {
                Task::none()
            } else {
                let dir = self.model.cwd.clone();
                Task::perform(crate::folder_colors::identify(folders), move |identities| {
                    Msg::FolderIdentitiesScanned { dir, identities }
                })
            };
            // Read without running anything the folder configures.
            let project = self.project_probe();
            // Preview windows show pinned files and never observe the directory listing.
            return Task::batch([retire, focus, self.main_window_scope(), identities, project]);
        }
        Task::none()
    }

    pub(crate) fn nav_drives_loaded(&mut self, message: Msg) -> Task<Msg> {
        let Msg::DrivesLoaded(drives) = message else {
            unreachable!("misrouted message in nav_drives_loaded");
        };
        self.model.drives = drives;
        // Removable media refresh with the mounted drives.
        self.enumerate_devices()
    }

    pub(crate) fn nav_list_scrolled(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ListScrolled(offset) = message else {
            unreachable!("misrouted message in nav_list_scrolled");
        };
        self.model.list_scroll_y = offset.max(0.0);
        Task::none()
    }

    pub(crate) fn nav_grid_scrolled(&mut self, message: Msg) -> Task<Msg> {
        let Msg::GridScrolled(offset) = message else {
            unreachable!("misrouted message in nav_grid_scrolled");
        };
        let offset = offset.max(0.0);
        if self.model.grid_scroll_y == offset {
            return Task::none();
        }
        self.model.grid_scroll_y = offset;
        let now = std::time::Instant::now();
        if let Some(last) = &self.grid_scroll_at {
            *last
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = now;
            return Task::none();
        }
        self.grid_scroll_at = Some(std::sync::Arc::new(std::sync::Mutex::new(now)));
        self.settle_grid_scroll()
    }

    pub(crate) fn nav_downloads_scrolled(&mut self, message: Msg) -> Task<Msg> {
        let Msg::DownloadsScrolled(offset) = message else {
            unreachable!("misrouted message in nav_downloads_scrolled");
        };
        self.model.downloads_scroll_y = offset.max(0.0);
        Task::none()
    }

    pub(crate) fn nav_thumbnail_loaded(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ThumbnailLoaded(outcome) = message else {
            unreachable!("misrouted message in nav_thumbnail_loaded");
        };
        self.thumbnail_operations.remove(&outcome.stamp.path);
        // Ignore an edited/reloaded file's stale reply.
        let current = self
            .model
            .entry_for_path(&outcome.stamp.path)
            .and_then(|entry| thumbnail::stamp(entry.path.clone(), entry.modified, entry.size));
        if current.as_ref() == Some(&outcome.stamp) {
            let (path, version) = (&outcome.stamp.path, outcome.stamp.version);
            if outcome.result.is_ok() {
                self.thumbnail_retries.remove(path);
            } else if let Some(model::ThumbnailState::Ready {
                version: shown,
                size,
                ..
            }) = self.model.thumbnails.get_mut(path)
                && *shown == version
            {
                if !outcome.broken {
                    let failures = self.thumbnail_retries.get(path).map_or(0, |retry| retry.1);
                    let wait = std::time::Duration::from_secs(2 << failures.min(5));
                    let due = std::time::Instant::now() + wait;
                    self.thumbnail_retries
                        .insert(path.clone(), (due, failures + 1));
                    return Task::none();
                }
                if *size != thumbnail::SMALL_PICTURE {
                    *size = outcome.size;
                    return Task::none();
                }
                // The picture inside may show something else than the photo.
                let small = (path.clone(), version, thumbnail::SMALL_PICTURE);
                self.preview_cache.remove(&small);
            }
            let state = match outcome.result {
                Ok(handle) => {
                    self.preview_cache.insert(
                        (outcome.stamp.path.clone(), version, outcome.size),
                        handle.clone(),
                    );
                    model::ThumbnailState::Ready {
                        version,
                        size: outcome.size,
                        handle,
                    }
                }
                Err(_) => model::ThumbnailState::Failed(version),
            };
            self.model.thumbnails.insert(outcome.stamp.path, state);
        }
        Task::none()
    }

    pub(crate) fn nav_capture_prepared(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CapturePrepared {
            entries,
            thumbnails,
        } = message
        else {
            unreachable!("misrouted message in nav_capture_prepared");
        };
        self.dir_load_in_flight = false;
        self.listings_in_flight.remove(&self.model.cwd);
        self.model.listing_pending = false;
        self.model.listing_slow = false;
        match entries {
            Ok(entries) => self.model.set_entries(entries),
            Err(error) => self.model.load_error = Some(error),
        }
        for outcome in thumbnails {
            if let Ok(handle) = outcome.result {
                self.model.thumbnails.insert(
                    outcome.stamp.path,
                    model::ThumbnailState::Ready {
                        version: outcome.stamp.version,
                        size: outcome.size,
                        handle,
                    },
                );
            }
        }
        let mut settings = desktop_identity().window_settings(MAIN_LAYOUT);
        if let Some(p) = self.shared.placement.get_for(&WindowRole::Main) {
            settings.size = p.to_iced_size();
        }
        let (_id, open) = iced::window::open(settings);
        open.map(Msg::MainWindowOpened)
    }

    pub(crate) fn nav_navigate_to(&mut self, message: Msg) -> Task<Msg> {
        let Msg::NavigateTo(path) = message else {
            unreachable!("misrouted message in nav_navigate_to");
        };
        // Closes an overlay drawer in the same gesture; an inline sidebar is
        // unaffected.
        self.model.nav.dismiss_overlay();
        if path == Path::new(services::NETWORK_VIEW_ROOT) || network::is_server_path(&path) {
            return self.nav_navigate_screen(Msg::NavigateScreen(Screen::Network, path));
        }
        self.model.navigate_to(path);
        self.arm_dir_watch();
        Task::batch([self.reload(), self.main_window_scope()])
    }

    pub(crate) fn nav_navigate_screen(&mut self, message: Msg) -> Task<Msg> {
        let Msg::NavigateScreen(screen, sentinel) = message else {
            unreachable!("misrouted message in nav_navigate_screen");
        };
        // Same drawer contract for virtual destinations.
        self.model.nav.dismiss_overlay();
        self.model.navigate_screen(screen.clone(), sentinel);
        self.after_screen_change(screen)
    }

    pub(crate) fn nav_history(&mut self, forward: bool, toolbar: bool) -> Task<Msg> {
        use crate::view::shell::{HISTORY_BACK_ID, HISTORY_FORWARD_ID};

        let destination = if forward {
            self.model.go_forward()
        } else {
            self.model.go_back()
        };
        let Some((_, screen)) = destination else {
            return Task::none();
        };
        let task = self.after_screen_change(screen);
        if !toolbar {
            return task;
        }
        let partner = match forward {
            true if !self.model.can_go_forward() => HISTORY_BACK_ID,
            false if !self.model.can_go_back() => HISTORY_FORWARD_ID,
            _ => return task,
        };
        Task::batch([iced::widget::operation::focus(partner), task])
    }

    pub(crate) fn nav_go_up(&mut self, message: Msg) -> Task<Msg> {
        let Msg::GoUp = message else {
            unreachable!("misrouted message in nav_go_up");
        };
        if network::is_server_path(&self.model.cwd) {
            return self.nav_navigate_screen(Msg::NavigateScreen(
                Screen::Network,
                PathBuf::from(services::NETWORK_VIEW_ROOT),
            ));
        }
        if self.model.go_up().is_some() {
            self.arm_dir_watch();
            Task::batch([self.reload(), self.main_window_scope()])
        } else {
            Task::none()
        }
    }

    pub(crate) fn nav_open_entry(&mut self, message: Msg) -> Task<Msg> {
        let Msg::OpenEntry(path, kind) = message else {
            unreachable!("misrouted message in nav_open_entry");
        };
        if matches!(kind, model::EntryKind::Dir) {
            self.model.navigate_to(path);
            self.arm_dir_watch();
            Task::batch([self.reload(), self.main_window_scope()])
        } else if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("enzfiles"))
        {
            self.reduce_extensions(Msg::ReviewExtension(path))
        } else if crate::archive::ArchiveFormat::detect(&path).is_some() {
            // A sandbox's application database cannot establish the host's default.
            if self.open_route == portal_open::OpenRoute::Portal {
                return self.nav_open_file(path, true);
            }
            let mime = enzui_icons::file_type::FileTypeTable::host()
                .classify(&path.file_name().unwrap_or_default().to_string_lossy())
                .mime;
            if self
                .model
                .shared
                .mime_defaults
                .get(&mime)
                .is_some_and(|spec| spec.program() != "gio")
            {
                return self.nav_open_file(path, true);
            }
            let query = std::sync::Arc::clone(&self.mime_query);
            let (generation, cancel) = self.begin_launch();
            let target = path;
            let task = Task::perform(
                crate::shell_work::run(move || {
                    query.default_application_cancellable(&mime, &cancel)
                }),
                move |result| Msg::ArchiveHandlerResolved {
                    generation,
                    path: target,
                    result,
                },
            );
            self.own_launch(generation, task)
        } else {
            self.nav_open_file(path, true)
        }
    }

    pub(crate) fn nav_archive_handler_resolved(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ArchiveHandlerResolved {
            generation,
            path,
            result,
        } = message
        else {
            unreachable!("misrouted archive handler result");
        };
        if !self.finish_launch(generation) || self.shared.close_pending.is_some() {
            return Task::none();
        }
        match result {
            Ok(None) => self.reduce_extract_archive(Msg::ExtractArchive {
                archive: path,
                dest_dir: None,
            }),
            Ok(Some(id)) if id == format!("{}.desktop", crate::APP_ID) => self
                .reduce_extract_archive(Msg::ExtractArchive {
                    archive: path,
                    dest_dir: None,
                }),
            Ok(Some(_)) => self.nav_open_file(path, false),
            Err(error) => {
                self.post_status(
                    crate::i18n::format(
                        "files-could-not-find-the-archive-application-ce631b24",
                        &[("error", (error))],
                    ),
                    ToastTone::Error,
                );
                Task::none()
            }
        }
    }

    pub(crate) fn nav_open_file(&mut self, path: PathBuf, use_cached: bool) -> Task<Msg> {
        // A persisted Open With choice launches its structured command; the
        // default path uses the portal's OpenURI without a toast.
        let chosen = use_cached
            .then(|| {
                self.model
                    .entries
                    .iter()
                    .find(|e| e.path == path)
                    // A link may have a different extension from the file it opens.
                    .filter(|e| e.kind != model::EntryKind::Symlink)
                    .and_then(|e| self.model.shared.mime_defaults.get(&e.mime).cloned())
            })
            .flatten();
        if let Some(window) = self.main_window {
            return iced::window::request_activation_token(window).map(move |result| {
                Msg::OpenActivated(
                    path.clone(),
                    chosen.clone(),
                    result.ok().map(std::sync::Arc::new),
                )
            });
        }
        self.open_activated(path, chosen, None)
    }

    pub(crate) fn open_activated(
        &mut self,
        path: PathBuf,
        chosen: Option<launch::LaunchSpec>,
        token: Option<iced::window::ActivationToken>,
    ) -> Task<Msg> {
        let opened = path.clone();
        let remember = Task::future(crate::shell_work::run(move || {
            crate::recent_files::remember(&opened);
        }))
        .discard();
        Task::batch([self.start_opening(path, chosen, token), remember])
    }

    fn start_opening(
        &mut self,
        path: PathBuf,
        chosen: Option<launch::LaunchSpec>,
        token: Option<iced::window::ActivationToken>,
    ) -> Task<Msg> {
        if let Some(spec) = chosen {
            self.launch_activated(path, spec, token)
        } else if self.open_route == portal_open::OpenRoute::DesktopLauncher {
            self.launch_activated(path, launch::LaunchSpec::default_handler(), token)
        } else {
            match self.file_opener.start(path.clone(), token.as_ref()) {
                Ok(_) => Task::none(),
                Err(error) if portal_open::should_fallback(&error) => {
                    self.launch_activated(path, launch::LaunchSpec::default_handler(), token)
                }
                Err(error) => {
                    if let Some(text) = portal_open::failure_text(&path, &Err(error)) {
                        self.post_status(text, ToastTone::Error);
                    }
                    Task::none()
                }
            }
        }
    }
}
