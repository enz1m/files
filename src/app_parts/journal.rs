use super::*;
use crate::journal::JournalDirection;

impl App {
    pub(crate) fn begin_undo(&mut self) -> Task<Msg> {
        self.begin_journal_attempt(JournalDirection::Undo)
    }

    pub(crate) fn begin_redo(&mut self) -> Task<Msg> {
        self.begin_journal_attempt(JournalDirection::Redo)
    }

    fn begin_journal_attempt(&mut self, direction: JournalDirection) -> Task<Msg> {
        let restoring = self
            .shared
            .activity_center
            .iter()
            .find(|row| row.kind == activity::RESTORE_TRASH && row.is_active())
            .map(|row| row.label.clone());
        if let Some(restore) = restoring {
            self.post_status(restore, ToastTone::Info);
            return Task::none();
        }
        let undo = direction == JournalDirection::Undo;
        let journal = &mut self.model.shared.journal;
        if journal.in_flight_direction().is_some() {
            self.post_status(
                crate::i18n::tr("Undo or Redo is already in progress"),
                ToastTone::Info,
            );
            return Task::none();
        }
        let started = if undo {
            journal.begin_undo_attempt()
        } else {
            journal.begin_redo_attempt()
        };
        let Some((attempt, entries)) = started else {
            let text = if undo {
                crate::i18n::tr("Nothing to undo")
            } else {
                crate::i18n::tr("Nothing to redo")
            };
            self.post_status(text, ToastTone::Info);
            return Task::none();
        };
        let id = if undo {
            "files-undo-4e35bbf0"
        } else {
            "files-redo-6869ef67"
        };
        let label = crate::i18n::format(id, &[("arg0", journal::describe(&entries[0]))]);
        let activity = self.start_file_activity(ActivityKind::Move, label, entries.len());
        Task::perform(
            apply_journal_entries(direction, entries),
            move |(entries, applied, result)| Msg::JournalAttemptFinished {
                attempt,
                direction,
                entries,
                applied,
                activity,
                result,
            },
        )
    }

    pub(crate) fn finish_journal_attempt(
        &mut self,
        attempt: journal::AttemptId,
        direction: JournalDirection,
        entries: Vec<journal::JournalEntry>,
        applied: usize,
        activity: activity::FileActivity,
        result: journal::InverseResult,
    ) -> Task<Msg> {
        let undo = direction == JournalDirection::Undo;
        let blocked = entries.get(applied).map(|entry| {
            (
                entry.id,
                entry.generation,
                describe_blocked(&entry.op, undo),
            )
        });
        let spent: Vec<_> = entries[..applied]
            .iter()
            .filter(|entry| undo && !journal::is_redoable(&entry.op))
            .map(|entry| entry.id)
            .collect();
        let journal = &mut self.model.shared.journal;
        if journal.finish_attempt(attempt, direction, entries, applied)
            == journal::FinishAck::WrongAttempt
        {
            let text = if undo {
                crate::i18n::tr("Stale Undo")
            } else {
                crate::i18n::tr("Stale Redo")
            };
            self.finish_file_activity(activity, 0, TerminalOutcome::Failed, text);
            return Task::none();
        }
        for id in spent {
            journal.retire(id);
        }
        self.sweep_journal_prompts();
        let detail = match result {
            journal::InverseResult::Applied => {
                let (text, toast) = if undo {
                    (crate::i18n::tr("Undone"), crate::i18n::tr("Undo applied"))
                } else {
                    (crate::i18n::tr("Redone"), crate::i18n::tr("Redo applied"))
                };
                self.finish_file_activity(activity, applied, TerminalOutcome::Completed, text);
                self.post_status(toast, ToastTone::Info);
                return self.reload();
            }
            journal::InverseResult::Conflict(conflict) => describe_conflict(&conflict),
            journal::InverseResult::Failed(message) => message,
        };
        self.finish_file_activity(activity, applied, TerminalOutcome::Failed, detail.clone());
        if self.unattended() {
            self.notice(detail.clone());
        }
        if let Some((entry_id, entry_generation, headline)) = blocked {
            self.publish_journal_prompt(journal::JournalPrompt {
                entry_id,
                entry_generation,
                headline,
                detail,
                is_undo: undo,
            });
        }
        if applied > 0 {
            self.reload()
        } else {
            Task::none()
        }
    }

    // Cut-mode Moved items, every Replaced item, and what a cancelled copy left
    // behind. A finished copy to a free name leaves the source in place, and
    // Merged/Skipped/Failed have no clean inverse.
    pub(crate) fn admit_moves_from_queue(&mut self, queue: &conflict::ConflictQueue) {
        let now_ms = journal::now_ms();
        let copied = queue.clip_mode == conflict::ClipMode::Copy;
        let mut tally = JournalAdmissionTally::default();
        self.model.shared.journal.start_batch();
        for item in &queue.resolved {
            let op = match &item.outcome {
                conflict::ItemOutcome::Moved if !copied => {
                    let Some(dst_inode) = item.moved_identity else {
                        tally.note_capture_unavailable();
                        continue;
                    };
                    journal::OpRecord::Move {
                        src: item.src.clone(),
                        dst: item.dst.clone(),
                        dst_inode,
                    }
                }
                conflict::ItemOutcome::Copied if queue.cancelled => {
                    let Some(dst_inode) = item.moved_identity else {
                        tally.note_capture_unavailable();
                        continue;
                    };
                    journal::OpRecord::Copy {
                        dst: item.dst.clone(),
                        dst_inode,
                    }
                }
                conflict::ItemOutcome::Replaced(record) => {
                    let Some(record) = record else {
                        tally.note_capture_unavailable();
                        continue;
                    };
                    journal::OpRecord::Replace {
                        src: item.src.clone(),
                        dst: item.dst.clone(),
                        copied,
                        incoming: record.incoming,
                        displaced: record.displaced.clone(),
                    }
                }
                _ => continue,
            };
            tally.observe(self.model.shared.journal.record(op, now_ms));
        }
        if let Some(msg) = tally.warning_for(crate::i18n::tr("Move")) {
            self.post_status(msg, ToastTone::Warning);
        }
        if tally.touched() {
            self.sweep_journal_prompts();
        }
    }

    // Replaces an existing prompt for `entry_id`, so the banner shows the newest
    // generation, then bounds by `MAX_JOURNAL_PROMPTS`.
    pub(crate) fn publish_journal_prompt(&mut self, prompt: journal::JournalPrompt) {
        self.model
            .journal_prompts
            .retain(|p| p.entry_id != prompt.entry_id);
        while self.model.journal_prompts.len() >= journal::MAX_JOURNAL_PROMPTS {
            self.model.journal_prompts.remove(0);
        }
        self.model.journal_prompts.push(prompt);
    }

    // Called after every journal mutation so a banner never outlives
    // its entry (cap eviction, retire, or a redo-tail clear).
    pub(crate) fn sweep_journal_prompts(&mut self) {
        let journal = &self.model.shared.journal;
        self.model
            .journal_prompts
            .retain(|p| journal.generation_of(p.entry_id) == Some(p.entry_generation));
    }

    pub(crate) fn resolve_journal_conflict(
        &mut self,
        entry_id: journal::JournalId,
        entry_generation: u64,
        choice: journal::JournalConflictChoice,
    ) -> Task<Msg> {
        // A stale generation cannot route to a later entry reusing the id.
        if self.model.shared.journal.generation_of(entry_id) != Some(entry_generation) {
            self.model
                .journal_prompts
                .retain(|p| p.entry_id != entry_id);
            return Task::none();
        }
        match choice {
            journal::JournalConflictChoice::Retry => {
                self.model
                    .journal_prompts
                    .retain(|p| p.entry_id != entry_id);
                if let Some(top) = self.model.shared.journal.peek_undo()
                    && top.id == entry_id
                {
                    return self.begin_undo();
                }
                if let Some(top) = self.model.shared.journal.peek_redo()
                    && top.id == entry_id
                {
                    return self.begin_redo();
                }
                Task::none()
            }
            journal::JournalConflictChoice::Skip => {
                self.model
                    .journal_prompts
                    .retain(|p| p.entry_id != entry_id);
                Task::none()
            }
            journal::JournalConflictChoice::Retire => {
                self.model.shared.journal.retire(entry_id);
                self.model
                    .journal_prompts
                    .retain(|p| p.entry_id != entry_id);
                Task::none()
            }
        }
    }

    // Whether a dialog is up, so window keys must not act on the file list
    // behind it. Built on [`Self::active_generic_dialog`], so a new dialog is
    // covered the moment it is presented; the rest are the presentations that
    // list leaves out.
    pub(crate) fn modal_owns_keyboard(&self) -> bool {
        self.active_generic_dialog().is_some()
            || self.picker.is_pending()
            || self.model.shared.downloads.destination_fallback_open()
            || self.model.pending_permanent_delete.is_some()
            || settings_surface::is_closing(self)
    }
}
