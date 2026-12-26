// Ordinary desktop launches use the same application identity as the window.

use crate::{App, Msg};
use enzui_core::activation::{
    ActivationBroker, InboundActivationToken,
    dbus::{ApplicationService, ApplicationStart},
};
use enzui_core::activation::{ApplicationIntent, dbus::ApplicationCall};
use iced::Task;
use std::time::Instant;

// Keep the context with each call. SingleInstance::drain would request
// focus even for an Open without an activation token.
pub(crate) struct DesktopLaunch {
    pub(crate) service: ApplicationService,
    broker: ActivationBroker,
}

pub(crate) fn reveal_intent() -> Option<ApplicationIntent> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    crate::startup::reveal_argument(&args).map(|arg| ApplicationIntent::Open(vec![arg.to_owned()]))
}

/// The desktop entry action and launch option that open a new tab.
pub(crate) const NEW_TAB_ACTION: &str = "new-tab";
const NEW_TAB_OPTION: &str = "--new-tab";
pub(crate) const NEW_WINDOW_ACTION: &str = "new-window";
pub(crate) const NEW_WINDOW_OPTION: &str = "--new-window";

/// Convert an option-only launch to its desktop action.
pub(crate) fn launch_intent(request: enzui_core::activation::LaunchRequest) -> ApplicationIntent {
    if matches!(request.intent, ApplicationIntent::Activate) {
        for (option, name) in [
            (NEW_WINDOW_OPTION, NEW_WINDOW_ACTION),
            (NEW_TAB_OPTION, NEW_TAB_ACTION),
        ] {
            if request.options.iter().any(|argument| argument == option) {
                return ApplicationIntent::ActivateAction { name: name.into() };
            }
        }
    }
    request.intent
}

pub(crate) enum Claim {
    Owner(DesktopLaunch),
    Forwarded,
}

pub(crate) fn claim() -> Result<Claim, String> {
    let intent = reveal_intent()
        .unwrap_or_else(|| launch_intent(enzui_core::activation::launch_request_from_env()));
    let mut token = InboundActivationToken::from_env().map_err(|error| format!("{error:?}"))?;
    claim_with_result(ApplicationService::connect_or_forward_with_token(
        crate::APP_ID,
        Some(&intent),
        &mut token,
    ))
}

#[cfg(test)]
fn claim_on(address: &str, intent: &ApplicationIntent) -> Result<Claim, String> {
    claim_with_result(
        ApplicationService::connect_or_forward_with_token_to_address(
            crate::APP_ID,
            address,
            Some(intent),
            &mut None,
        ),
    )
}

fn claim_with_result(
    started: Result<ApplicationStart, enzui_core::activation::dbus::ApplicationServiceError>,
) -> Result<Claim, String> {
    match started {
        Ok(ApplicationStart::Reused) => Ok(Claim::Forwarded),
        Ok(ApplicationStart::Owner(service)) => Ok(Claim::Owner(DesktopLaunch {
            service,
            broker: ActivationBroker::default(),
        })),
        Err(error) => Err(format!(
            "{} ({error})",
            crate::i18n::tr("Files could not establish single-instance ownership.")
        )),
    }
}

impl App {
    pub(crate) fn desktop_launch_wake(&mut self) -> Task<Msg> {
        if self.main_window.is_none() && self.shared.background_jobs.window.is_none() {
            return Task::none();
        }
        let Some(owner) = self.shared.desktop_launch.as_mut() else {
            return Task::none();
        };
        let calls = owner.service.drain(
            &mut owner.broker,
            Instant::now(),
            enzui_core::activation::dbus::APPLICATION_CALL_CAPACITY,
        );
        self.route_desktop_calls(calls)
    }

    pub(crate) fn route_desktop_calls(&mut self, calls: Vec<ApplicationCall>) -> Task<Msg> {
        if self.shared.close_pending.is_some() {
            return Task::none();
        }
        if self.main_window.is_none() || self.shared.background_jobs.window.is_some() {
            let available = enzui_core::activation::dbus::APPLICATION_CALL_CAPACITY
                .saturating_sub(self.shared.pending_launches.len());
            self.shared
                .pending_launches
                .extend(calls.into_iter().take(available));
            return Task::none();
        }
        let mut tasks = Vec::new();
        for call in calls {
            if matches!(&call.intent, ApplicationIntent::ActivateAction { name } if name == NEW_WINDOW_ACTION)
            {
                tasks.push(Task::done(Msg::NewWindow(
                    call.context.map(crate::windows::Activation::new),
                )));
                continue;
            }
            tasks.push(self.apply_forwarded(call.intent));
            if let (Some(window), Some(context)) = (self.main_window, call.context) {
                tasks.push(
                    context
                        .activate(window, Instant::now())
                        .map(|_| Msg::DesktopLaunchActivated),
                );
            }
        }
        Task::batch(tasks)
    }

    fn apply_forwarded(&mut self, intent: ApplicationIntent) -> Task<Msg> {
        match intent {
            ApplicationIntent::Open(uris) => self.open_forwarded(&uris),
            ApplicationIntent::ActivateAction { name } if name == NEW_TAB_ACTION => {
                self.update(Msg::NewTab)
            }
            ApplicationIntent::ActivateAction { name } if name == NEW_WINDOW_ACTION => {
                Task::done(Msg::NewWindow(None))
            }
            ApplicationIntent::Activate | ApplicationIntent::ActivateAction { .. } => Task::none(),
        }
    }

    pub(crate) fn pending_desktop_launches(&mut self) -> Task<Msg> {
        let calls = std::mem::take(&mut self.shared.pending_launches);
        Task::batch([self.route_desktop_calls(calls), self.desktop_launch_wake()])
    }

    pub(crate) fn open_forwarded(&mut self, uris: &[String]) -> Task<Msg> {
        let arguments: Vec<_> = uris.iter().map(std::ffi::OsString::from).collect();
        if let Some(argument) = crate::startup::reveal_argument(&arguments) {
            let Some((folder, item)) = crate::startup::shown_item(argument) else {
                return Task::none();
            };
            let task = self.update(Msg::NavigateTo(folder));
            self.model.focus_after_load = Some(item);
            return task;
        }
        if let Some(package) = crate::startup::first_extension_package(&arguments) {
            return self.update(Msg::ReviewExtension(package));
        }
        if let Some(archive) = crate::startup::first_archive(&arguments) {
            return self.update(Msg::OpenArchiveExternally(archive));
        }
        let file = crate::startup::first_file(&arguments);
        match crate::startup::first_local_directory(arguments) {
            Some(path) => {
                let task = self.update(Msg::NavigateTo(path));
                self.model.focus_after_load = file;
                task
            }
            None => Task::none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(intent: ApplicationIntent) -> ApplicationCall {
        ApplicationCall {
            intent,
            parameters: Vec::new(),
            context: None,
            context_error: None,
        }
    }

    #[test]
    fn forwarded_remote_uris_never_become_local_paths() {
        let (mut app, _) = App::new();
        app.main_window = Some(iced::window::Id::unique());
        let before = app.model.cwd.clone();
        let task = app.route_desktop_calls(vec![call(ApplicationIntent::Open(vec![
            "smb://host/share".into(),
            "file://elsewhere/private".into(),
            "file:///tmp/a?query".into(),
        ]))]);
        crate::file_clipboard_tests::drive(&mut app, task);
        assert_eq!(app.model.cwd, before);
        assert!(app.shared.pending_launches.is_empty());
    }

    #[test]
    fn claim_on_unreachable_bus_refuses_second_writer() {
        let result = claim_on(
            "unix:path=/nonexistent/enzim-files-single-writer-test.sock",
            &ApplicationIntent::Activate,
        );
        assert!(result.is_err());
    }
}
