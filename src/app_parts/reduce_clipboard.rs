use super::*;
use enzui_core::operation_activity::ActivityProgress;
use iced::futures::{SinkExt, StreamExt};

impl App {
    pub(crate) fn reduce_cut_selection(&mut self, message: Msg) -> Task<Msg> {
        let (Msg::CutSelection | Msg::CopySelection) = message else {
            unreachable!("misrouted message in reduce_cut_selection");
        };
        self.begin_file_copy(matches!(message, Msg::CopySelection))
    }

    pub(crate) fn reduce_paste_shortcut(&mut self, message: Msg) -> Task<Msg> {
        let Msg::PasteShortcut = message else {
            unreachable!("misrouted message in reduce_paste_shortcut");
        };
        if self.model.screen == Screen::Downloads
            && self
                .model
                .shared
                .features
                .enabled(features::FeatureId::Downloads)
        {
            iced::clipboard::read_text().map(Msg::DownloadLinkPasted)
        } else {
            self.update(Msg::PasteHere)
        }
    }

    pub(crate) fn reduce_download_link_pasted(&mut self, message: Msg) -> Task<Msg> {
        let Msg::DownloadLinkPasted(result) = message else {
            unreachable!("misrouted message in reduce_download_link_pasted");
        };
        let Ok(text) = result else {
            return Task::none();
        };
        let url = text.trim();
        if downloads::is_enqueueable(url)
            && self.model.shared.downloads.can_add()
            && (self.model.shared.downloads.add.is_none()
                || self.shared.download_dialog_owner == self.slot)
        {
            self.shared.download_dialog_owner = self.slot;
            let mut add = downloads::AddDownloadState::new(
                self.model.home.join("Downloads"),
                self.model.shared.downloads.default_download_limit_kib(),
            );
            url.clone_into(&mut add.url);
            self.model.shared.downloads.add = Some(add);
        }
        Task::none()
    }

    pub(crate) fn reduce_paste_here(&mut self, message: Msg) -> Task<Msg> {
        let Msg::PasteHere = message else {
            unreachable!("misrouted message in reduce_paste_here");
        };
        self.begin_file_paste(false)
    }

    pub(crate) fn reduce_file_clipboard_finished(&mut self, message: Msg) -> Task<Msg> {
        let Msg::FileClipboardFinished(receipt) = message else {
            unreachable!("misrouted message in reduce_file_clipboard_finished");
        };
        self.file_clipboard_finished(receipt)
    }

    pub(crate) fn reduce_copy_preview_selection(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CopyPreviewSelection(text) = message else {
            unreachable!("misrouted message in reduce_copy_preview_selection");
        };
        iced::clipboard::write(text).discard()
    }

    pub(crate) fn reduce_file_item_dropped(&mut self, message: Msg) -> Task<Msg> {
        let Msg::FileItemDropped(req) = message else {
            unreachable!("misrouted message in reduce_file_item_dropped");
        };
        self.route_item_drop(req)
    }

    pub(crate) fn reduce_begin_move_selection_to_folder(&mut self, message: Msg) -> Task<Msg> {
        let Msg::BeginMoveSelectionToFolder = message else {
            unreachable!("misrouted message in reduce_begin_move_selection_to_folder");
        };
        self.begin_pick_destination(false)
    }

    pub(crate) fn reduce_begin_copy_selection_to_folder(&mut self, message: Msg) -> Task<Msg> {
        let Msg::BeginCopySelectionToFolder = message else {
            unreachable!("misrouted message in reduce_begin_copy_selection_to_folder");
        };
        self.begin_pick_destination(true)
    }

    pub(crate) fn reduce_move_selection_to_folder(&mut self, message: Msg) -> Task<Msg> {
        let Msg::MoveSelectionToFolder(dest) = message else {
            unreachable!("misrouted message in reduce_move_selection_to_folder");
        };
        match drag_drop::keyboard_item_drop(&self.model, &dest, false) {
            Some(req) => self.route_item_drop(req),
            None => {
                self.post_status(
                    crate::i18n::tr("Nothing selected to move"),
                    ToastTone::Warning,
                );
                Task::none()
            }
        }
    }

    pub(crate) fn reduce_copy_selection_to_folder(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CopySelectionToFolder(dest) = message else {
            unreachable!("misrouted message in reduce_copy_selection_to_folder");
        };
        match drag_drop::keyboard_item_drop(&self.model, &dest, true) {
            Some(req) => self.route_item_drop(req),
            None => {
                self.post_status(
                    crate::i18n::tr("Nothing selected to copy"),
                    ToastTone::Warning,
                );
                Task::none()
            }
        }
    }

    pub(crate) fn reduce_open_context_menu(&mut self, message: Msg) -> Task<Msg> {
        let Msg::OpenContextMenu(path, at) = message else {
            unreachable!("misrouted message in reduce_open_context_menu");
        };
        let target = self.model.entry_for_path(&path).map(|entry| {
            (
                entry.path.clone(),
                matches!(entry.kind, model::EntryKind::Dir),
            )
        });
        let mut apps = Task::none();
        self.model.context_menu = if let Some((target_path, is_dir)) = target {
            if !is_dir {
                apps = self.query_open_with(&target_path);
            }
            // A press inside a multi-selection keeps it; a press on an outsider
            // selects just that row, as `effective_selection_count` assumes.
            if !self.model.is_selected(&target_path) {
                self.model.select_only(target_path.clone());
            }
            let rows = context_menu::menu_model(&self.model, &target_path, is_dir);
            let invoker = Some(match self.model.view_mode {
                model::ViewMode::List => context_menu::list_row_id(&target_path),
                model::ViewMode::Grid => context_menu::grid_tile_id(&target_path),
            });
            context_menu::OpenContextMenu::new_with_restore(path, at, rows, invoker)
        } else if self
            .model
            .trash_entries
            .iter()
            .any(|entry| entry.trashed_path == path)
        {
            context_menu::OpenContextMenu::new_with_restore(
                path.clone(),
                at,
                context_menu::trash_menu_model(),
                Some(context_menu::trash_row_id(&path)),
            )
        } else {
            None
        };
        let history = Task::perform(crate::history::refresh(), |r| {
            Msg::History(crate::history::HistoryMsg::Refreshed(r))
        });
        Task::batch([apps, history])
    }

    pub(crate) fn reduce_open_sidebar_context_menu(&mut self, message: Msg) -> Task<Msg> {
        let Msg::OpenSidebarContextMenu(path, at) = message else {
            unreachable!("misrouted message in reduce_open_sidebar_context_menu");
        };
        self.model.context_menu = self
            .model
            .is_pinned(&path)
            .then(|| {
                context_menu::OpenContextMenu::sidebar(path, at, context_menu::sidebar_menu_model())
            })
            .flatten();
        Task::none()
    }

    pub(crate) fn reduce_open_background_context_menu(&mut self, message: Msg) -> Task<Msg> {
        let Msg::OpenBackgroundContextMenu(at) = message else {
            unreachable!("misrouted message in reduce_open_background_context_menu");
        };
        let rows = context_menu::background_menu_model(&self.model);
        self.model.context_menu =
            context_menu::OpenContextMenu::background(self.model.cwd.clone(), at, rows);
        // Rescan the Templates folder; the open menu picks it up.
        Task::batch([
            Task::perform(
                crate::templates::scan_task(self.model.home.clone()),
                Msg::TemplatesScanned,
            ),
            Task::perform(crate::history::refresh(), |r| {
                Msg::History(crate::history::HistoryMsg::Refreshed(r))
            }),
        ])
    }

    pub(crate) fn reduce_context_menu_event(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ContextMenuEvent(generation, event) = message else {
            unreachable!("misrouted message in reduce_context_menu_event");
        };
        let Some(open) = self.model.context_menu.as_mut() else {
            return Task::none();
        };
        if open.generation != generation {
            return Task::none();
        }
        let origin = open.origin;
        let (chosen, focus) = open.menu.update::<Msg>(&event);
        if !open.menu.is_open() {
            self.model.context_menu = None;
        }
        let Some((path, command)) = chosen else {
            return focus;
        };
        let Some(items) = context_menu::items_for_target(&self.model, &path, origin) else {
            return focus;
        };
        if !context_menu::command_allowed(&items, &command) {
            return focus;
        }
        use context_menu::{Command, ContextMenuOrigin};
        let message = match command {
            Command::Backup(action) => {
                use crate::history::HistoryMsg;
                use context_menu::BackupAction;
                Some(Msg::History(match action {
                    BackupAction::Versions => HistoryMsg::ShowVersions(path),
                    BackupAction::Browse => HistoryMsg::Browse(path),
                    BackupAction::Exclude => HistoryMsg::Exclude(path, true),
                    BackupAction::Include => HistoryMsg::Exclude(path, false),
                    BackupAction::BackUpNow => HistoryMsg::BackUpNow,
                }))
            }
            Command::Background(row) => Some(Msg::BackgroundContextRowActivated(row)),
            Command::Template(template) => Some(Msg::NewFromTemplate(template)),
            Command::Extension { extension, action } => Some(Msg::RunExtension {
                extension,
                action,
                path,
                background: origin == ContextMenuOrigin::Background,
            }),
            Command::Location(action) => path
                .to_str()
                .map(|id| Msg::LocationAction(id.to_owned(), action)),
            Command::OpenWith(app) => Some(Msg::OpenWithApp(path, app)),
            Command::Row(_) if origin == ContextMenuOrigin::Sidebar => {
                Some(Msg::UnpinFromSidebar(path))
            }
            Command::Row(row) => self
                .model
                .entry_for_path(&path)
                .map(|entry| Msg::ContextRowActivated(path.clone(), entry.kind, row))
                .or_else(|| {
                    self.model
                        .trash_entries
                        .iter()
                        .any(|entry| entry.trashed_path == path)
                        .then(|| Msg::TrashContextRowActivated(path.clone(), row))
                }),
        };
        match message {
            Some(message) => Task::batch([focus, self.update(message)]),
            None => focus,
        }
    }

    pub(crate) fn reduce_background_context_row_activated(&mut self, message: Msg) -> Task<Msg> {
        let Msg::BackgroundContextRowActivated(row) = message else {
            unreachable!("misrouted message in reduce_background_context_row_activated");
        };
        self.model.context_menu = None;
        self.update(row.message())
    }

    pub(crate) fn reduce_context_row_activated(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ContextRowActivated(path, kind, row) = message else {
            unreachable!("misrouted message in reduce_context_row_activated");
        };
        // Closed first, so the popup does not cover the action's result.
        self.model.context_menu = None;

        // Clipboard verbs read `model.selection`, so an unselected right-clicked
        // row becomes the selection; a row inside the selection keeps the group.
        if !self.model.is_selected(&path) {
            self.model.select_only(path.clone());
        }

        self.update(context_menu::message_for(row, &path, kind))
    }

    pub(crate) fn reduce_begin_paste(&mut self, message: Msg) -> Task<Msg> {
        let Msg::BeginPaste {
            sources,
            dest_dir,
            copy,
        } = message
        else {
            unreachable!("misrouted message in reduce_begin_paste");
        };
        let count = sources.len();
        let kind = if copy {
            ActivityKind::Copy
        } else {
            ActivityKind::Move
        };
        let activity = self.start_file_activity(
            kind,
            crate::i18n::count(
                if copy {
                    "files-copying-items"
                } else {
                    "files-moving-items"
                },
                count as u64,
            ),
            count,
        );
        if self.native_drop.lease.is_some() && self.native_drop.activity.is_none() {
            self.native_drop.activity = Some((activity, count));
        }
        let cancel = CancelToken::new();
        self.copy_cancellations.insert(activity.key, cancel.share());
        let now = self.activity_now_ms();
        crate::activity::offer_cancel(&mut self.shared.activity_center, activity, now);
        let _ = self.shared.activity_center.progress(
            activity.key,
            activity.generation,
            ActivityProgress::Indeterminate,
        );
        self.shared.shell_activity.start(activity, kind, count);
        Task::perform(
            plan_paste(sources, dest_dir.clone(), copy, Some(cancel)),
            move |plan| Msg::PastePlanned {
                activity,
                dest_dir: dest_dir.clone(),
                copy,
                plan: Box::new(plan),
            },
        )
    }

    pub(crate) fn reduce_paste_planned(&mut self, message: Msg) -> Task<Msg> {
        let Msg::PastePlanned {
            activity,
            dest_dir,
            copy,
            plan,
        } = message
        else {
            unreachable!("misrouted message in reduce_paste_planned");
        };
        let mode = if copy {
            conflict::ClipMode::Copy
        } else {
            conflict::ClipMode::Cut
        };
        let cancel = self.copy_cancellations.get(&activity.key).cloned();
        if cancel.as_ref().is_some_and(CancelToken::is_terminal) {
            let detail = conflict::stopped(mode, 0, 0);
            self.finish_file_activity(activity, 0, TerminalOutcome::Cancelled, detail.clone());
            self.post_outcome(detail, TerminalOutcome::Cancelled);
            return Task::none();
        }
        if plan.is_empty() {
            self.finish_file_activity(
                activity,
                0,
                TerminalOutcome::Completed,
                crate::i18n::tr("Nothing to paste"),
            );
            self.post_status(crate::i18n::tr("Nothing to paste"), ToastTone::Warning);
            return Task::none();
        }
        let single = plan.copy_folders.is_empty() && plan.clear.len() <= 1;
        if single {
            let total = (plan.clear.len() + plan.conflicts.len() + plan.refused.len()) as u64;
            let _ = self.shared.activity_center.progress(
                activity.key,
                activity.generation,
                ActivityProgress::Items {
                    done: 0,
                    total: Some(total),
                },
            );
        }

        if copy {
            self.model
                .pending_copy_folders
                .extend(
                    plan.copy_folders
                        .iter()
                        .map(|path| model::PendingCopyFolder {
                            path: path.clone(),
                            activity: Some(activity),
                        }),
                );
        }
        let transfer = self.shared.shell_activity.transfer(activity);
        let wait = std::sync::Arc::new(crate::activity::ShareWait {
            folder: dest_dir
                .file_name()
                .unwrap_or(dest_dir.as_os_str())
                .to_string_lossy()
                .into_owned(),
            ..Default::default()
        });
        self.copy_waits
            .insert(activity.key, std::sync::Arc::clone(&wait));
        Self::paste_task(
            activity,
            move |progress| {
                open_paste_queue(
                    dest_dir,
                    mode,
                    *plan,
                    transfer,
                    move |fraction| {
                        // One item has no steps in between to show.
                        if !single || fraction != Some(1.0) {
                            let _ = progress.unbounded_send(fraction);
                        }
                    },
                    cancel.map(|c| (c, wait)),
                )
            },
            move |queue| Msg::PasteExecuted { activity, queue },
        )
    }

    fn paste_task<
        F: std::future::Future<Output = Box<conflict::ConflictQueue>> + Send + 'static,
    >(
        activity: activity::FileActivity,
        start: impl FnOnce(activity::PasteUpdates) -> F + Send + 'static,
        finish: impl FnOnce(Box<conflict::ConflictQueue>) -> Msg + Send + 'static,
    ) -> Task<Msg> {
        Task::run(
            iced::stream::channel(2, async move |mut output| {
                let (progress, mut snapshots) = iced::futures::channel::mpsc::unbounded();
                let work = start(progress);
                let publish = async {
                    while let Some(fraction) = snapshots.next().await {
                        if output
                            .send(Msg::PasteProgress(activity, fraction))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                };
                let (queue, ()) = iced::futures::future::join(work, publish).await;
                let _ = output.send(finish(queue)).await;
            }),
            |message| message,
        )
    }

    pub(crate) fn reduce_paste_executed(&mut self, message: Msg) -> Task<Msg> {
        let Msg::PasteExecuted {
            activity,
            mut queue,
        } = message
        else {
            unreachable!("misrouted message in reduce_paste_executed");
        };
        let mut refresh_published_folders = false;
        self.model.pending_copy_folders.retain_mut(|folder| {
            if folder.activity != Some(activity) {
                return true;
            }
            let published = self.model.cwd.as_path() == queue.dest_dir
                && queue
                    .resolved
                    .iter()
                    .any(|item| item.dst == folder.path && item.outcome.changed_destination());
            if published {
                folder.activity = None;
                refresh_published_folders = true;
            }
            published
        });
        if queue.is_open()
            && self
                .copy_cancellations
                .get(&activity.key)
                .is_some_and(CancelToken::is_terminal)
        {
            queue.cancel();
        }
        self.publish_file_activity_items(activity, &queue);
        if queue.is_open() {
            self.ask_conflicts(conflict::WaitingConflict {
                activity,
                queue: *queue,
                restore: None,
            });
            return if refresh_published_folders {
                self.reload()
            } else {
                Task::none()
            };
        }
        let summary = queue.summary();
        let terminal = if queue.cancelled && queue.published_failure.is_none() {
            TerminalOutcome::Cancelled
        } else if queue
            .resolved
            .iter()
            .any(|item| matches!(item.outcome, conflict::ItemOutcome::Failed(_)))
        {
            TerminalOutcome::Failed
        } else {
            TerminalOutcome::Completed
        };
        self.finish_file_activity(activity, queue.completed_items(), terminal, summary.clone());
        // Summary first, admission last so any warning trails.
        self.post_outcome(summary, terminal);
        self.admit_moves_from_queue(&queue);
        if queue.changed_anything() {
            self.focus_pasted_item(&queue);
            self.reload()
        } else {
            // A declined Copy wrote nothing, so nothing is reloaded.
            Task::none()
        }
    }

    fn focus_pasted_item(&mut self, queue: &conflict::ConflictQueue) {
        self.model.focus_after_load = queue
            .resolved
            .iter()
            .find(|item| {
                item.outcome.changed_destination()
                    && item.dst.parent() == Some(self.model.cwd.as_path())
            })
            .map(|item| item.dst.clone());
    }

    pub(crate) fn reduce_set_apply_to_all_conflicts(&mut self, message: Msg) -> Task<Msg> {
        let Msg::SetApplyToAllConflicts(on) = message else {
            unreachable!("misrouted message in reduce_set_apply_to_all_conflicts");
        };
        if let Some(q) = self.model.conflicts.as_mut() {
            q.set_apply_to_all(on);
        }
        Task::none()
    }

    pub(crate) fn reduce_cancel_conflicts(&mut self, message: Msg) -> Task<Msg> {
        let Msg::CancelConflicts = message else {
            unreachable!("misrouted message in reduce_cancel_conflicts");
        };
        if let Some(activity) = self.conflict_activity
            && let Some(cancel) = self.copy_cancellations.get(&activity.key)
        {
            cancel.cancel(CancelCause::Cancelled);
        }
        if self.model.conflicts_busy {
            return Task::none();
        }
        let restore = self.model.pending_trash_restore.take();
        let activity = self.conflict_activity.take();
        match (activity, self.model.conflicts.take()) {
            (Some(activity), Some(queue)) => self.cancel_conflict(conflict::WaitingConflict {
                activity,
                queue,
                restore,
            }),
            _ => Task::none(),
        }
    }

    // Opens the conflict dialog, or lines up behind the question it shows.
    pub(crate) fn ask_conflicts(&mut self, waiting: conflict::WaitingConflict) {
        self.set_file_activity_phase(waiting.activity, LivePhase::Waiting);
        self.waiting_conflicts.push_back(waiting);
        let _first = self.show_next_conflict();
    }

    // Moves the next waiting question into a free dialog.
    pub(crate) fn show_next_conflict(&mut self) -> bool {
        if self.model.conflicts.is_some() {
            return false;
        }
        let Some(next) = self.waiting_conflicts.pop_front() else {
            return false;
        };
        self.conflict_activity = Some(next.activity);
        self.model.conflicts = Some(next.queue);
        self.model.pending_trash_restore = next.restore;
        true
    }

    // Stops an operation at its unanswered question.
    pub(crate) fn cancel_conflict(&mut self, waiting: conflict::WaitingConflict) -> Task<Msg> {
        let conflict::WaitingConflict {
            activity,
            mut queue,
            restore,
        } = waiting;
        queue.cancel();
        let summary = if restore.is_some() {
            crate::i18n::tr("Restore cancelled").to_owned()
        } else {
            queue.summary()
        };
        let terminal = if queue.published_failure.is_some() {
            TerminalOutcome::Failed
        } else {
            TerminalOutcome::Cancelled
        };
        self.finish_file_activity(activity, queue.completed_items(), terminal, summary.clone());
        self.post_outcome(summary, terminal);
        if restore.is_none() {
            self.admit_moves_from_queue(&queue);
            if queue.changed_anything() {
                return self.reload();
            }
        }
        Task::none()
    }

    pub(crate) fn reduce_resolve_conflict(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ResolveConflict(choice) = message else {
            unreachable!("misrouted message in reduce_resolve_conflict");
        };
        let Some(queue) = self.model.conflicts.clone() else {
            return Task::none();
        };
        if self.model.conflicts_busy {
            return Task::none();
        }
        let Some(activity) = self.conflict_activity else {
            return Task::none();
        };
        self.model.conflicts_busy = true;
        self.set_file_activity_phase(activity, LivePhase::Running);
        // A `Merge` walks a tree, so the decision is applied off-thread.
        let status = self.shared.shell_activity.transfer(activity);
        let cancel = self.copy_cancellations.get(&activity.key).cloned();
        let share = self
            .copy_waits
            .get(&activity.key)
            .cloned()
            .unwrap_or_default();
        Self::paste_task(
            activity,
            move |updates| {
                resolve_conflict(queue, choice, status, cancel.map(|c| (c, share, updates)))
            },
            move |queue| Msg::ConflictBatchFinished { activity, queue },
        )
    }

    pub(crate) fn reduce_conflict_batch_finished(&mut self, message: Msg) -> Task<Msg> {
        let Msg::ConflictBatchFinished {
            activity,
            mut queue,
        } = message
        else {
            unreachable!("misrouted message in reduce_conflict_batch_finished");
        };
        self.model.conflicts_busy = false;
        if queue.is_open()
            && self
                .copy_cancellations
                .get(&activity.key)
                .is_some_and(CancelToken::is_terminal)
        {
            queue.cancel();
        }
        self.publish_file_activity_items(activity, &queue);
        if queue.is_open() {
            self.set_file_activity_phase(activity, LivePhase::Waiting);
            self.conflict_activity = Some(activity);
            self.model.conflicts = Some(*queue);
            iced::widget::operation::focus(crate::dialog::keep_both_id())
        } else if let Some(restore) = self.model.pending_trash_restore.take() {
            let changed = queue.changed_anything();
            self.model.conflicts = None;
            self.conflict_activity = None;
            if changed {
                Task::perform(
                    finalize_conflict_restore(restore.entry.clone()),
                    move |result| Msg::TrashRestoreFinished {
                        activity,
                        restore,
                        result,
                    },
                )
            } else {
                let (terminal, summary) = if queue
                    .resolved
                    .iter()
                    .any(|item| matches!(item.outcome, conflict::ItemOutcome::Failed(_)))
                {
                    (
                        TerminalOutcome::Failed,
                        crate::i18n::format(
                            "files-could-not-restore-c161af19",
                            &[("arg0", restore.entry.name)],
                        ),
                    )
                } else {
                    (
                        TerminalOutcome::Cancelled,
                        crate::i18n::tr("Restore cancelled").to_owned(),
                    )
                };
                self.finish_file_activity(
                    activity,
                    queue.completed_items(),
                    terminal,
                    summary.clone(),
                );
                self.post_outcome(summary, terminal);
                Task::none()
            }
        } else {
            let summary = queue.summary();
            let terminal = if queue.cancelled && queue.published_failure.is_none() {
                TerminalOutcome::Cancelled
            } else if queue
                .resolved
                .iter()
                .any(|item| matches!(item.outcome, conflict::ItemOutcome::Failed(_)))
            {
                TerminalOutcome::Failed
            } else {
                TerminalOutcome::Completed
            };
            self.finish_file_activity(activity, queue.completed_items(), terminal, summary.clone());
            self.conflict_activity = None;
            self.post_outcome(summary, terminal);
            self.admit_moves_from_queue(&queue);
            let changed = queue.changed_anything();
            self.model.conflicts = None;
            if changed {
                self.focus_pasted_item(&queue);
                self.reload()
            } else {
                Task::none()
            }
        }
    }
}
