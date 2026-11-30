// Phone-only reducer arms: the system Back and the pinch zoom.

use super::*;

impl App {
    /// Phone: the system Back (`Msg::PhoneBack`)
    pub(crate) fn phone_back(&mut self) -> Task<Msg> {
        // the top thing first, as Escape would: a menu, a delete confirmation, a dialog, a
        // rename in progress; then the previous folder
        if self.picker.fallback_is_open() {
            self.update(Msg::PickerFallback(
                enzui_widgets::file_chooser::FallbackEvent::Cancel,
            ))
        } else if self.model.context_menu.is_some() {
            self.model.context_menu = None;
            Task::none()
        } else if self.model.settings_menu.is_some() {
            self.update(Msg::CloseSettingsMenus)
        } else if self.model.filters_open {
            self.update(Msg::SearchFiltersOpenChanged(false))
        } else if self.model.pending_permanent_delete.is_some() {
            self.update(Msg::CancelPermanentDelete)
        } else if self.dialogs.is_empty()
            && matches!(
                self.active_generic_dialog(),
                Some(ActiveGenericDialog::ViewSettings)
            )
            && self.model.settings_page_open
        {
            // a View Settings page goes back to the page list first
            self.update(Msg::SettingsStackedBack)
        } else if !self.dialogs.is_empty() || self.active_generic_dialog().is_some() {
            self.update(Msg::DialogEvent(ModalHostEvent::Dismissed(
                enzui_core::modal::DismissCause::Escape,
            )))
        } else if self.model.inline_rename.is_some() {
            self.update(Msg::CancelInlineRename)
        } else if self.model.toolbar_overflow_open {
            self.update(Msg::CloseToolbarOverflow)
        } else if crate::phone_places::open() {
            crate::phone_places::set_open(false);
            Task::none()
        } else if self.model.search_active {
            // a search ends before the folder history is walked
            self.update(Msg::ToggleSearch)
        } else if self.model.details_open {
            self.update(Msg::ToggleDetails)
        } else {
            self.update(Msg::GoBack)
        }
    }

    /// Phone: a pinch on the file view steps its zoom as Ctrl+plus / minus would, one step for
    /// each ~30 % the fingers spread or close (measured from the last step)
    pub(crate) fn view_pinch(&mut self, event: enzui_widgets::pinch::PinchEvent) -> Task<Msg> {
        use enzui_widgets::pinch::PinchEvent;
        thread_local! {
            static LAST: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
        }
        match event {
            PinchEvent::Start => LAST.with(|l| l.set(Some(1.0))),
            PinchEvent::End => LAST.with(|l| l.set(None)),
            PinchEvent::Change { scale, .. } => {
                let Some(last) = LAST.with(std::cell::Cell::get) else {
                    return Task::none();
                };
                let step = if scale >= last * 1.3 {
                    enzui_core::zoom_levels::ZoomStep::In
                } else if scale <= last / 1.3 {
                    enzui_core::zoom_levels::ZoomStep::Out
                } else {
                    return Task::none();
                };
                LAST.with(|l| l.set(Some(scale)));
                return self.view_zoom(Msg::Zoom(step));
            }
        }
        Task::none()
    }
}
