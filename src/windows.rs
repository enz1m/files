use crate::{
    App, MAIN_LAYOUT, Model, Msg, WindowRole, classify_event_with_status, desktop_identity,
};
use enzui_core::activation::ActivationContext;
use iced::window::{self, Id};
use iced::{Element, Subscription, Task};
use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Views read the same process state. Desktop drops the other windows'
/// references before a reducer mutates it, then restores them before rendering.
/// Tasks carry only messages and owned worker handles across that boundary.
#[derive(Debug)]
pub(crate) struct SharedSlot<T>(Option<Rc<T>>);

impl<T> SharedSlot<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Some(Rc::new(value)))
    }

    fn share(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Deref for SharedSlot<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_deref().expect("process state attached")
    }
}

impl<T> DerefMut for SharedSlot<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0
            .as_mut()
            .and_then(Rc::get_mut)
            .expect("exclusive reducer")
    }
}

/// A desktop activation token can be passed through a cloneable message but
/// is consumed exactly once, by the new window.
#[derive(Clone, Debug)]
pub(crate) struct Activation(Arc<Mutex<Option<ActivationContext>>>);

impl Activation {
    pub(crate) fn new(context: ActivationContext) -> Self {
        Self(Arc::new(Mutex::new(Some(context))))
    }

    fn take(self) -> Option<ActivationContext> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Message {
    Active(Msg),
    Window(Id, Msg),
    Focused(Id),
    Work(u64, Option<Id>, Msg),
    WorkDone(u64),
}

struct WindowState {
    app: App,
    tasks: usize,
}

impl WindowState {
    fn live(&self) -> bool {
        !self.app.detaching_window
    }
}

pub(crate) struct Desktop {
    windows: BTreeMap<u64, WindowState>,
    active: u64,
    next_slot: u64,
}

impl Desktop {
    pub(crate) fn new(app: App, boot: Task<Msg>) -> (Self, Task<Message>) {
        let mut desktop = Self {
            windows: BTreeMap::from([(0, WindowState { app, tasks: 0 })]),
            active: 0,
            next_slot: 1,
        };
        let boot = desktop.track(0, None, boot);
        (desktop, boot)
    }

    fn slot_of(&self, id: Id) -> Option<u64> {
        self.windows
            .iter()
            .find_map(|(&slot, lane)| lane.app.role_of(id).is_some().then_some(slot))
    }

    fn app_for(&self, id: Id) -> &App {
        &self.windows[&self.slot_of(id).unwrap_or(self.active)].app
    }

    pub(crate) fn view(&self, id: Id) -> Element<'_, Message> {
        self.app_for(id)
            .view_window(id)
            .map(move |message| Message::Window(id, message))
    }

    pub(crate) fn title(&self, id: Id) -> String {
        self.app_for(id).title(id)
    }

    pub(crate) fn theme(&self, id: Id) -> iced::Theme {
        self.app_for(id).theme(id)
    }

    pub(crate) fn subscription(&self) -> Subscription<Message> {
        let events = iced::event::listen_with(|event, status, id| {
            if matches!(event, iced::Event::Window(window::Event::Focused)) {
                return Some(Message::Focused(id));
            }
            classify_event_with_status(&event, status, id)
                .map(|message| Message::Window(id, message))
        });
        let closes = window::close_events().map(|id| Message::Window(id, Msg::WindowClosed(id)));
        let close_requests =
            window::close_requests().map(|id| Message::Window(id, Msg::CloseRequested(id)));
        let shared = self.windows[&self.active]
            .app
            .shared_subscriptions()
            .map(Message::Active);
        Subscription::batch(
            [events, closes, close_requests, shared].into_iter().chain(
                self.windows
                    .iter()
                    .filter(|(_, lane)| lane.live())
                    .map(|(&slot, lane)| {
                        lane.app
                            .window_subscriptions()
                            .with(slot)
                            .map(|(slot, message)| Message::Work(slot, None, message))
                    }),
            ),
        )
    }

    pub(crate) fn update(&mut self, message: Message) -> Task<Message> {
        let (mut slot, mut source, message) = match message {
            Message::Active(message) => {
                let owner = self.windows[&self.active].app.shared.download_dialog_owner;
                let slot = if matches!(message, Msg::DownloadPortalTick)
                    && self.windows.get(&owner).is_some_and(WindowState::live)
                {
                    owner
                } else {
                    self.active
                };
                (slot, None, message)
            }
            Message::Work(slot, source, message) => (slot, source, message),
            Message::Window(id, message) => {
                let Some(slot) = self.slot_of(id) else {
                    return Task::none();
                };
                (slot, Some(id), message)
            }
            Message::Focused(id) => {
                if let Some(slot) = self.slot_of(id).filter(|slot| self.windows[slot].live()) {
                    self.active = slot;
                }
                return window::invalidate(window::Invalidation::none());
            }
            Message::WorkDone(slot) => {
                if let Some(lane) = self.windows.get_mut(&slot) {
                    lane.tasks -= 1;
                }
                self.reap(slot);
                return window::invalidate(window::Invalidation::none());
            }
        };
        if let Msg::ActivityControl(key, crate::ActivityControl::Cancel) = &message
            && key.provider == crate::activity::FILES
            && let Some((&owner, lane)) = self.windows.iter().find(|(_, lane)| {
                lane.app.archive_work.owns(*key)
                    || lane.app.copy_cancellations.contains_key(key)
                    || lane
                        .app
                        .extension_activity
                        .is_some_and(|activity| activity.key == *key)
            })
        {
            slot = owner;
            source = lane.app.main_window;
        }
        let Some(lane) = self.windows.get(&slot) else {
            return Task::none();
        };
        if let Msg::NewWindow(activation) = message {
            return if lane.live() && lane.app.shared.close_pending.is_none() {
                self.open(slot, activation)
            } else {
                Task::none()
            };
        }

        let main = lane.app.main_window;
        let closing = main.is_some()
            && match &message {
                Msg::WindowClosed(id) | Msg::CloseRequested(id) => main == Some(*id),
                Msg::Window(command) => {
                    *command == enzui_widgets::title_bar_gesture::WindowCommand::Close
                }
                _ => false,
            };
        let replacement = closing
            .then(|| {
                self.windows
                    .iter()
                    .find_map(|(&other, lane)| (other != slot && lane.live()).then_some(other))
            })
            .flatten();
        if let Some(replacement) = replacement {
            self.windows
                .get_mut(&slot)
                .expect("source window")
                .app
                .detaching_window = true;
            if self.active == slot {
                self.active = replacement;
            }
        }

        if self.windows.len() == 1 {
            let task = self
                .windows
                .get_mut(&slot)
                .expect("source window")
                .app
                .update(message);
            return self.track(slot, source.or(main), task);
        }

        let primary = self.windows[&slot].app.shared.primary_slot;
        let primary = if primary == slot {
            replacement.unwrap_or(slot)
        } else {
            primary
        };
        let primary_session = (slot != primary).then(|| self.windows[&primary].app.model.session());
        let before = self.windows[&slot].app.model.projection_settings();
        let hidden_before = self.windows[&slot].app.model.shared.show_hidden;
        self.detach_other_shared_state(slot);
        let app = &mut self.windows.get_mut(&slot).expect("source window").app;
        app.shared.primary_slot = primary;
        app.shared.primary_session = primary_session;
        let task = app.update(message);
        let after = app.model.projection_settings();
        let hidden_changed = hidden_before != app.model.shared.show_hidden;
        self.sync_shared_state(slot);
        let mut searches = Vec::new();
        if before != after {
            for (&other, lane) in &mut self.windows {
                if other != slot && lane.live() {
                    lane.app.model.apply_resolved_folder_sort();
                    let projection = lane.app.project_listing(None);
                    if projection.units() > 0 {
                        searches.push((other, lane.app.main_window, projection));
                    }
                    if hidden_changed {
                        let task = lane.app.restart_active_recursive_search();
                        if task.units() > 0 {
                            searches.push((other, lane.app.main_window, task));
                        }
                    }
                }
            }
        }
        let task = self.track(slot, source.or(main), task);
        self.reap(slot);
        if searches.is_empty() {
            return task;
        }
        Task::batch(std::iter::once(task).chain(
            searches.into_iter().map(|(slot, id, task)| self.track(slot, id, task)),
        ))
    }

    fn open(&mut self, source: u64, activation: Option<Activation>) -> Task<Message> {
        let primary = self.windows[&source].app.shared.primary_slot;
        let session = self.windows[&primary].app.model.session();
        self.detach_other_shared_state(source);
        let origin = &mut self.windows.get_mut(&source).expect("source window").app;
        let shared_model = SharedSlot(origin.model.shared.0.take());
        let mut model = Model::with_shared(origin.model.home.clone(), shared_model);
        // Home and the XDG folders were promoted to the shared bookmark list at
        // boot; each window keeps its own Locations rows.
        model.places.retain(|place| {
            !matches!(
                place.kind,
                crate::model::PlaceKind::Home | crate::model::PlaceKind::XdgDir
            )
        });
        model.cwd = if origin.model.screen == crate::Screen::Directory {
            origin.model.cwd.clone()
        } else {
            origin.model.home.clone()
        };
        model.view_mode = model.shared.default_view_mode;
        model.apply_resolved_folder_sort();
        model.refresh_path_display();
        model.restore_session(&[model.cwd.clone()], 0);
        let shared_app = SharedSlot(origin.shared.0.take());
        let mut app = App::with_window_model(model, shared_app, true);
        let slot = self.next_slot;
        self.next_slot += 1;
        app.slot = slot;
        app.shared.primary_session = Some(session);
        #[cfg(target_os = "linux")]
        app.install_real_dir_watch_backend();
        app.arm_dir_watch();
        let mut settings = desktop_identity().window_settings(MAIN_LAYOUT);
        settings.exit_on_close_request = false;
        if let Some(placement) = app.shared.placement.get_for(&WindowRole::Main) {
            settings.size = placement.to_iced_size();
        }
        let (id, open) = window::open(settings);
        app.main_window = Some(id);
        let open = open.then(move |id| {
            let activate = activation.clone().and_then(Activation::take).map_or_else(
                || window::gain_focus(id),
                |context| context.activate(id, Instant::now()).discard(),
            );
            Task::batch([Task::done(Msg::MainWindowOpened(id)), activate])
        });
        let boot = Task::batch([app.reload(), open]);
        self.windows.insert(slot, WindowState { app, tasks: 0 });
        self.sync_shared_state(slot);
        self.active = slot;
        self.track(slot, Some(id), boot)
    }

    fn detach_other_shared_state(&mut self, slot: u64) {
        for (&other, lane) in &mut self.windows {
            if other != slot {
                lane.app.shared.0 = None;
                lane.app.model.shared.0 = None;
            }
        }
    }

    fn sync_shared_state(&mut self, slot: u64) {
        let app = &self.windows[&slot].app;
        let shared = app.shared.share();
        let model = app.model.shared.share();
        for (&other, lane) in &mut self.windows {
            if other != slot {
                lane.app.shared = shared.share();
                lane.app.model.shared = model.share();
            }
        }
    }

    fn reap(&mut self, slot: u64) {
        if self.windows.get(&slot).is_some_and(|lane| {
            !lane.live()
                && lane.tasks == 0
                && lane.app.main_window.is_none()
                && lane.app.previews.is_empty()
        }) {
            self.windows.remove(&slot);
        }
    }

    fn track(&mut self, slot: u64, source: Option<Id>, task: Task<Msg>) -> Task<Message> {
        // Ready messages such as Task::done have no work units.
        if task.units() == 0 {
            return task.map(move |message| Message::Work(slot, source, message));
        }
        self.windows.get_mut(&slot).expect("task owner").tasks += 1;
        let task = if let Some(id) = source.filter(|_| self.windows.len() > 1) {
            scoped_task(task, id, slot)
        } else {
            task.map(move |message| Message::Work(slot, source, message))
        };
        task.chain(Task::done(Message::WorkDone(slot)))
    }
}

// Older widget helpers return app-wide operations. Many IDs are identical in
// each Files window, so dispatch the operation only to the window that asked.
fn scoped_task(task: Task<Msg>, id: Id, slot: u64) -> Task<Message> {
    use iced_runtime::Action;
    iced_runtime::task::into_stream(task).map_or_else(Task::none, |actions| {
        Task::stream(actions).then(move |action| {
            iced_runtime::task::effect(match action {
                Action::Output(message) => {
                    return Task::done(Message::Work(slot, Some(id), message));
                }
                Action::Widget(operation) => Action::WidgetIn {
                    window: id,
                    operation,
                },
                Action::WidgetIn { window, operation } => Action::WidgetIn { window, operation },
                Action::Clipboard(action) => Action::Clipboard(action),
                Action::Window(action) => Action::Window(action),
                Action::System(action) => Action::System(action),
                Action::Font(action) => Action::Font(action),
                Action::Image(action) => Action::Image(action),
                Action::Backend(action) => Action::Backend(action),
                Action::Event { window, event } => Action::Event { window, event },
                Action::Tick => Action::Tick,
                Action::Reload => Action::Reload,
                Action::Invalidate(action) => Action::Invalidate(action),
                Action::Exit => Action::Exit,
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use enzui_core::activation::{ApplicationIntent, launch_request};

    #[test]
    fn spent_history_button_focuses_its_partner_in_the_same_window() {
        use crate::view::shell::{HISTORY_BACK_ID, HISTORY_FORWARD_ID};
        use iced::advanced::renderer::{Headless, Settings};
        use iced::advanced::widget::{Id as WidgetId, Operation, operation};
        use iced::futures::{StreamExt, executor::block_on};
        use iced_runtime::user_interface::{Cache, UserInterface};

        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let (mut app, _) = App::new_with_start_directory(
            crate::PersistenceRoots::disarmed(),
            false,
            Some(home.path().to_owned()),
        );
        let window = Id::unique();
        app.main_window = Some(window);
        app.model.navigate_to(folder.clone());
        let (mut desktop, _) = Desktop::new(app, Task::none());
        let _ = desktop.update(Message::Window(window, Msg::NewWindow(None)));
        assert_eq!(desktop.windows.len(), 2);
        let mut renderer = block_on(<iced::Renderer as Headless>::new(
            Settings::default(),
            Some("tiny-skia"),
        ))
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        for (forward, expected_path, partner) in [
            (false, home.path(), HISTORY_FORWARD_ID),
            (true, folder.as_path(), HISTORY_BACK_ID),
        ] {
            let task = desktop.update(Message::Window(window, Msg::HistoryButton { forward }));
            assert_eq!(desktop.app_for(window).model.cwd, expected_path);
            let mut actions = iced_runtime::task::into_stream(task).unwrap();
            let operation = runtime.block_on(async {
                while let Some(action) = actions.next().await {
                    if let iced_runtime::Action::WidgetIn {
                        window: target,
                        operation,
                    } = action
                    {
                        assert_eq!(target, window);
                        return Some(operation);
                    }
                }
                None
            });
            let mut operation = operation.expect("focus handoff");
            let mut ui = UserInterface::build(
                desktop.view(window),
                iced::Size::new(1000.0, 700.0),
                Cache::default(),
                &mut renderer,
            );
            ui.operate(&renderer, &mut *operation);
            let mut focused = operation::focusable::find_focused();
            ui.operate(&renderer, &mut operation::black_box(&mut focused));
            assert!(matches!(
                focused.finish(),
                operation::Outcome::Some(id) if id == WidgetId::new(partner)
            ));
        }
    }

    #[test]
    fn a_conflict_received_during_close_settles_its_shared_activity() {
        use crate::conflict::{ClipMode, Conflict, ConflictKind, ConflictQueue};
        use enzui_core::operation_activity::ActivityKind;

        let home = tempfile::tempdir().unwrap();
        let (mut app, _) = App::new_with_start_directory(
            crate::PersistenceRoots::disarmed(),
            false,
            Some(home.path().to_owned()),
        );
        let first = Id::unique();
        app.main_window = Some(first);
        app.ledger.opened_primary(first);
        let activity = app.start_file_activity(ActivityKind::Copy, "Copying files", 1);
        let (mut desktop, _) = Desktop::new(app, Task::none());
        let _ = desktop.update(Message::Window(first, Msg::NewWindow(None)));
        let second = desktop.windows[&1].app.main_window.unwrap();
        let _ = desktop.update(Message::Window(first, Msg::CloseRequested(first)));

        let queue = ConflictQueue::new(
            home.path().to_owned(),
            ClipMode::Copy,
            vec![Conflict {
                src: home.path().join("source/report.txt"),
                dst: home.path().join("report.txt"),
                kind: ConflictKind::FileVsFile,
                dst_detail: String::new(),
                src_detail: String::new(),
                nested: false,
            }],
        );
        let _ = desktop.update(Message::Work(
            0,
            Some(first),
            Msg::PasteExecuted {
                activity,
                queue: Box::new(queue),
            },
        ));
        let _ = desktop.update(Message::Window(first, Msg::WindowClosed(first)));

        let row = desktop
            .app_for(second)
            .shared
            .activity_center
            .get(activity.key)
            .unwrap();
        assert!(row.phase.is_terminal(), "the closed window cannot answer the conflict");
    }

    #[test]
    fn showing_hidden_files_restarts_searches_in_other_windows() {
        let home = tempfile::tempdir().unwrap();
        let (mut app, _) = App::new_with_start_directory(
            crate::PersistenceRoots::disarmed(),
            false,
            Some(home.path().to_owned()),
        );
        let first = Id::unique();
        app.main_window = Some(first);
        let (mut desktop, _) = Desktop::new(app, Task::none());
        let _ = desktop.update(Message::Window(first, Msg::NewWindow(None)));
        let second = desktop.windows[&1].app.main_window.unwrap();
        let _ = desktop.update(Message::Window(second, Msg::ToggleSearch));
        let _ = desktop.update(Message::Window(second, Msg::SearchChanged("notes".into())));
        let _ = desktop.update(Message::Window(second, Msg::SetSearchScope(true)));
        let old_generation = desktop.app_for(second).model.search_generation;

        let _ = desktop.update(Message::Window(first, Msg::ToggleHidden));

        assert!(desktop.app_for(second).model.shared.show_hidden);
        assert_eq!(
            desktop.app_for(second).model.search_generation,
            old_generation + 1,
        );
    }

    #[test]
    fn closing_a_window_discards_its_pending_paste() {
        use enzui_clipboard::{FileIntent, FileTransfer};
        use iced::futures::{StreamExt as _, executor::block_on};

        let home = tempfile::tempdir().unwrap();
        let source_dir = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("source.txt");
        std::fs::write(&source, "clipboard fixture").unwrap();
        let (mut app, _) = App::new_with_start_directory(
            crate::PersistenceRoots::disarmed(),
            false,
            Some(home.path().to_owned()),
        );
        let clipboard = crate::file_clipboard_tests::Clipboard::install(&mut app);
        clipboard.set(FileTransfer::new(FileIntent::Cut, vec![source]));
        let first = Id::unique();
        app.main_window = Some(first);
        app.ledger.opened_primary(first);
        let (mut desktop, _) = Desktop::new(app, Task::none());
        let _ = desktop.update(Message::Window(first, Msg::NewWindow(None)));
        let second = desktop.windows[&1].app.main_window.unwrap();

        let paste = desktop.update(Message::Window(first, Msg::PasteHere));
        let mut actions = iced_runtime::task::into_stream(paste).unwrap();
        let receipt = block_on(async {
            while let Some(action) = actions.next().await {
                if let iced_runtime::Action::Output(
                    receipt @ Message::Work(_, _, Msg::FileClipboardFinished(_)),
                ) = action
                {
                    return receipt;
                }
            }
            panic!("paste did not return a clipboard receipt");
        });

        let _ = desktop.update(Message::Window(second, Msg::CloseRequested(second)));
        assert!(desktop.app_for(first).model.shared.clipboard_pending);
        let _ = desktop.update(Message::Window(first, Msg::NewWindow(None)));
        let survivor = desktop.windows[&2].app.main_window.unwrap();

        let _ = desktop.update(Message::Window(first, Msg::CloseRequested(first)));
        let _ = desktop.update(Message::Window(first, Msg::WindowClosed(first)));
        assert!(!desktop.app_for(survivor).model.shared.clipboard_pending);
        let _ = desktop.update(Message::Window(survivor, Msg::PasteHere));
        assert!(desktop.app_for(survivor).model.shared.clipboard_pending);

        let _ = desktop.update(receipt);
        assert!(desktop.app_for(survivor).model.shared.clipboard_pending);
        assert!(desktop.app_for(survivor).shared.activity_center.iter().all(|row| {
            row.kind != enzui_core::operation_activity::ActivityKind::Move
        }));
    }

    #[test]
    fn new_window_owns_its_tabs_and_shares_preferences() {
        let home = tempfile::tempdir().unwrap();
        let other_dir = home.path().join("other");
        std::fs::create_dir(&other_dir).unwrap();
        let (mut app, _) = App::new_with_start_directory(
            crate::PersistenceRoots::disarmed(),
            false,
            Some(home.path().to_owned()),
        );
        let first = Id::unique();
        app.main_window = Some(first);
        app.ledger.opened_primary(first);
        let (mut desktop, _) = Desktop::new(app, Task::none());
        let request = launch_request(["--new-window"], home.path());
        assert_eq!(
            crate::desktop_launch::launch_intent(request),
            ApplicationIntent::ActivateAction {
                name: "new-window".into()
            },
        );
        let action = enzui_widgets::menu_button::MenuButtonEvent::Activated {
            id: crate::view::FILES_MENU_NEW_WINDOW.into(),
            check: enzui_core::menu_model::CheckState::None,
        };
        let open = desktop.update(Message::Window(first, Msg::FilesMenu(action)));
        use iced::futures::{StreamExt as _, executor::block_on};
        let mut messages =
            iced_runtime::task::into_stream(open).expect("menu dispatches an action");
        let open = block_on(async {
            while let Some(action) = messages.next().await {
                if let iced_runtime::Action::Output(
                    message @ Message::Work(_, _, Msg::NewWindow(_)),
                ) = action
                {
                    return Some(message);
                }
            }
            None
        })
        .expect("menu dispatches New window");
        let _ = desktop.update(open);
        let second = desktop.windows[&1].app.main_window.unwrap();
        let _ = desktop.update(Message::Work(
            1,
            Some(second),
            Msg::MainWindowOpened(second),
        ));
        let _ = desktop.update(Message::Window(second, Msg::NewTab));
        let _ = desktop.update(Message::Window(second, Msg::NavigateTo(other_dir.clone())));
        let _ = desktop.update(Message::Window(second, Msg::ToggleHidden));
        assert_eq!(desktop.app_for(first).model.cwd, home.path());
        assert_eq!(desktop.app_for(first).model.tabs().len(), 1);
        assert!(desktop.app_for(first).model.shared.show_hidden);
        assert_eq!(desktop.app_for(second).model.cwd, other_dir);
        assert_eq!(desktop.app_for(second).model.tabs().len(), 2);
        let kinds = |slot: Id| -> Vec<crate::model::PlaceKind> {
            desktop
                .app_for(slot)
                .model
                .places
                .iter()
                .map(|place| place.kind)
                .collect()
        };
        assert_eq!(kinds(second), kinds(first));
        assert!(kinds(second).contains(&crate::model::PlaceKind::Trash));

        let _ = desktop.update(Message::Window(first, Msg::CloseRequested(first)));
        let _ = desktop.update(Message::Window(first, Msg::WindowClosed(first)));
        assert_eq!(desktop.active, 1);
        assert_eq!(desktop.app_for(second).shared.primary_slot, 1);
        assert!(desktop.app_for(second).shared.close_pending.is_none());
        assert_eq!(desktop.app_for(second).model.tabs().len(), 2);
    }
}
