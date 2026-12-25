// File operations outlive the window that started them: the process ends once
// the last one has finished.

use super::*;
use enzui_core::activation::ApplicationIntent;

const NOTICE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

// Progress of the operations a closed window left behind.
#[derive(Default)]
pub(crate) struct BackgroundJobs {
    // The closed window, until its operations are done or a new one opens.
    pub(crate) window: Option<iced::window::Id>,
    // Failures nobody could see in a window.
    notices: Vec<String>,
    sending: usize,
    // Duplicates and links being made, which have no activity row.
    pub(crate) creating: usize,
}

impl App {
    pub(crate) fn has_file_jobs(&self) -> bool {
        self.shared.background_jobs.creating > 0
            || self.shared.activity_center.iter().any(|row| {
                row.is_active()
                    && matches!(
                        row.kind,
                        ActivityKind::Copy
                            | ActivityKind::Move
                            | ActivityKind::Delete
                            | ActivityKind::Trash
                            | ActivityKind::Rename
                            | ActivityKind::Unmount
                            | ActivityKind::Other("Compress" | "Extract" | "Restoring" | "Format")
                    )
            })
    }

    // Whether this window's toasts and questions reach nobody.
    pub(crate) fn unattended(&self) -> bool {
        self.detaching_window || self.shared.background_jobs.window.is_some()
    }

    pub(crate) fn notice(&mut self, text: String) {
        self.shared.background_jobs.notices.push(text);
    }

    // After every turn: tell the desktop what went wrong, and end the process
    // once nothing is left.
    pub(crate) fn reconcile_background_jobs(&mut self) -> Task<Msg> {
        let notices = std::mem::take(&mut self.shared.background_jobs.notices);
        self.shared.background_jobs.sending += notices.len();
        let mut tasks: Vec<_> = notices
            .into_iter()
            .map(|text| Task::perform(send_notice(text), |()| Msg::NoticeSent))
            .collect();
        if self.shared.background_jobs.window.is_some()
            && self.main_window.is_none()
            && !self.detaching_window
            && !self.shared.pending_launches.is_empty()
        {
            tasks.push(self.reopen());
        }
        if self.shared.background_jobs.sending == 0
            && !self.has_file_jobs()
            && let Some(window) = self.shared.background_jobs.window.take()
        {
            tasks.push(self.begin_shutdown(window));
        }
        Task::batch(tasks)
    }

    pub(crate) fn notice_sent(&mut self) {
        let sending = &mut self.shared.background_jobs.sending;
        *sending = sending.saturating_sub(1);
    }

    // Files was started again while a closed window's operations still run.
    fn reopen(&mut self) -> Task<Msg> {
        self.shared.background_jobs.window = None;
        for call in &mut self.shared.pending_launches {
            // The window about to open is the new window.
            if matches!(&call.intent, ApplicationIntent::ActivateAction { name }
                if name == crate::desktop_launch::NEW_WINDOW_ACTION)
            {
                call.intent = ApplicationIntent::Activate;
            }
        }
        Task::batch([self.open_main_window(), self.reload()])
    }

    pub(crate) fn open_main_window(&self) -> Task<Msg> {
        let mut settings = desktop_identity().window_settings(MAIN_LAYOUT);
        settings.exit_on_close_request = false;
        if let Some(placement) = self.shared.placement.get_for(&WindowRole::Main) {
            settings.size = placement.to_iced_size();
        }
        let (_id, open) = iced::window::open(settings);
        open.map(Msg::MainWindowOpened)
    }
}

async fn send_notice(text: String) {
    let send = async {
        let connection = zbus::Connection::session().await?;
        let hints = std::collections::HashMap::from([(
            "desktop-entry",
            zbus::zvariant::Value::from(crate::APP_ID),
        )]);
        connection
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    crate::i18n::tr("Files"),
                    0_u32,
                    crate::APP_ID,
                    crate::i18n::tr("Files"),
                    // The body is markup, and file names may hold any character.
                    text.replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;"),
                    Vec::<&str>::new(),
                    hints,
                    -1_i32,
                ),
            )
            .await
            .map(|_| ())
    };
    if let Ok(Err(error)) = tokio::time::timeout(NOTICE_TIMEOUT, send).await {
        eprintln!("enzim-files: a notification could not be shown: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_window_ends_the_process_only_after_its_copy() {
        let (mut app, _) = App::new();
        let window = iced::window::Id::unique();
        app.main_window = Some(window);
        app.ledger.opened_primary(window);
        let copy = app.start_file_activity(ActivityKind::Copy, "Copying files", 1);

        let _ = app.update(Msg::CloseRequested(window));
        let _ = app.update(Msg::WindowClosed(window));
        assert!(app.shared.close_pending.is_none());

        app.finish_file_activity(copy, 0, TerminalOutcome::Failed, "The drive is full");
        app.post_outcome("The drive is full", TerminalOutcome::Failed);
        let _ = app.update(Msg::Noop);
        assert_eq!(app.shared.background_jobs.sending, 1);
        assert!(app.shared.close_pending.is_none());

        let _ = app.update(Msg::NoticeSent);
        assert_eq!(app.shared.close_pending, Some(window));
    }
}
