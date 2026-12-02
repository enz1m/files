// Saving bookmarks and view settings, and holding edits while the view
// settings are still loading.

use super::*;

impl App {
    pub(crate) fn save_bookmarks(&mut self) -> SaveOutcome {
        use enzui_core::state_authority::PublishCustody;

        #[cfg(test)]
        if self.shared.pin_mode == PinPersistenceMode::TestDisarmed
            && self.shared.pin_authority.is_none()
        {
            return SaveOutcome::Disarmed;
        }
        let Some(ref mut authority) = self.shared.pin_authority else {
            return SaveOutcome::Blocked;
        };
        if self.model.shared.pins_refused.is_some() {
            return SaveOutcome::Blocked;
        }
        match services::publish_bookmarks(authority, &self.model.shared.bookmarks) {
            Ok(()) => {
                self.model.shared.pin_durability_debt = false;
                SaveOutcome::Published
            }
            Err(e) => match e.custody() {
                None | Some(PublishCustody::Unchanged) => SaveOutcome::Unchanged,
                Some(PublishCustody::Rotated) => {
                    self.model.shared.pin_durability_debt = true;
                    SaveOutcome::Rotated
                }
                Some(_) => {
                    self.model.shared.pins_refused = Some(services::PinRefusal::CustodyLost);
                    SaveOutcome::Lost
                }
            },
        }
    }

    // Coalesced, off-thread save of the durable view settings.
    //
    // A cheap token is compared first, so an unchanged model costs nothing. The
    // snapshot is serialised on the UI thread and written by `Task::perform`.
    pub(crate) fn persist_view_settings(&mut self) -> Task<Msg> {
        match self.prepare_view_settings_save() {
            Ok(Some(op)) => Task::perform(
                crate::shell_work::run(move || op.execute()),
                Msg::ViewSettingsSaved,
            ),
            Ok(None) => Task::none(),
            Err(error) => {
                self.shared.view_settings_save_error = Some(error.to_string());
                Task::none()
            }
        }
    }

    // Reject edits while loading so defaults cannot overwrite durable view settings.
    pub(crate) fn view_settings_load_pending(&self) -> bool {
        self.shared
            .view_settings_controller
            .as_ref()
            .is_some_and(enzui_core::persist::LoadController::is_loading)
    }

    // Refuses a view-settings mutation while the load is pending.
    //
    // Returns `Some(Task::none())` after posting a path-free toast, for the caller
    // to return before touching the model; `None` once the load has settled.
    pub(crate) fn guard_view_settings_mutation(&mut self) -> Option<Task<Msg>> {
        if self.view_settings_load_pending() {
            self.post_status(
                crate::i18n::tr("View settings are still loading; please retry in a moment"),
                ToastTone::Warning,
            );
            Some(Task::none())
        } else {
            None
        }
    }

    // Writes the view settings synchronously before exit, since a task batched
    // after `iced::exit()` may never run. No-op when unchanged.
    pub(crate) fn flush_view_settings_blocking(&mut self) {
        match self.prepare_view_settings_save() {
            Ok(Some(op)) => {
                if let Err(error) = op.execute() {
                    self.shared.view_settings_save_error = Some(error.to_string());
                }
            }
            Ok(None) => {}
            Err(error) => self.shared.view_settings_save_error = Some(error.to_string()),
        }
    }

    fn prepare_view_settings_save(
        &mut self,
    ) -> Result<
        Option<enzui_core::persist::GatedSaveOp<view_settings_store::ViewSettingsToken>>,
        enzui_core::persist::PersistError,
    > {
        let model = &self.model;
        let shared = &mut *self.shared;
        let session = if self.slot == shared.primary_slot {
            None
        } else {
            shared.primary_session.as_ref()
        };
        let mut token = view_settings_store::ViewSettings::token(model);
        if let Some(session) = session {
            token.10.3 = view_settings_store::session_hash(session);
        }
        let snapshot = || {
            let mut snapshot = view_settings_store::ViewSettings::snapshot(model);
            if let Some((tabs, active_tab)) = session {
                snapshot.tabs.clone_from(tabs);
                snapshot.active_tab = *active_tab;
            }
            snapshot
        };
        shared
            .view_settings_gate
            .prepare_save_if_changed(token, snapshot)
    }
}
