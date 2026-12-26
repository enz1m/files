//! Phone-only views: the phone shell (header, content and bottom bar) and the phone forms of
//! the list row's name and the storage page's device row. The desktop views call in here under
//! `enzui_widgets::phone::is_phone()`.

use enzui_core::operation_activity::ActivityCenter;
use enzui_theme::{EnzTheme, Palette};
use enzui_widgets::drag_drop_host::DragHostChannel;
use enzui_widgets::enz_text::TextSize;
use enzui_widgets::list_row_surface::enz_list_row_surface;
use enzui_widgets::title_bar::enz_title_bar;
use iced::widget::{column, container};
use iced::{Element, Length};

use super::shell::{SIDEBAR_HEADER_TITLE, main_area, titlebar, toolbar_actions};
use super::sidebar;
use crate::message::Msg;
use crate::model::{FileEntry, Model, Screen};
use crate::services;

/// Phone: the folder's name as the header (Back goes up), the list, and the main places in a
/// bottom bar; while searching, the desktop titlebar's search field takes the header's place
pub(crate) fn composition<'a>(
    model: &'a Model,
    activity_center: &'a ActivityCenter,
    theme: &'a EnzTheme,
    window_height: f32,
    channel: DragHostChannel,
    native_drop_enabled: bool,
) -> Element<'a, Msg> {
    use crate::model::PlaceKind;
    use enzui_widgets::phone::{NavItem, enz_header_button, enz_phone_frame};
    let places = crate::phone_places::open() && !model.search_active;
    let content_channel = channel.clone();
    let content: Element<'a, Msg> = if places {
        sidebar::view(model, theme)
    } else {
        enzui_widgets::responsive::enz_responsive(move |size| {
            main_area(
                model,
                theme,
                size.width,
                window_height,
                &content_channel,
                native_drop_enabled,
            )
        })
        .into()
    };
    let header: Element<'a, Msg> = if model.search_active {
        enzui_widgets::responsive::enz_responsive(move |size| {
            titlebar(model, theme, size.width, false, &channel)
        })
        .height(Length::Shrink)
        .into()
    } else if places {
        // the folders' header (below), with Back: the header keeps its size and style
        enz_title_bar()
            .id("files-app-window")
            .height(46.0)
            .padding_x(4.0)
            .phone_large_title(true)
            .title(crate::i18n::tr(SIDEBAR_HEADER_TITLE).to_string())
            .leading(enz_header_button("arrow-left", Msg::PhoneBack))
            .into_element()
    } else {
        let at_home = model.cwd == model.home;
        let title = if model.screen == Screen::Directory {
            if at_home {
                crate::i18n::tr("Home").to_string()
            } else {
                model
                    .cwd
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "/".into())
            }
        } else {
            model
                .places
                .iter()
                .find(|p| sidebar::is_place_selected(p, model))
                .map(|p| p.label.clone())
                .unwrap_or_default()
        };
        let up = model.screen == Screen::Directory && !at_home && model.cwd.parent().is_some();
        // the desktop titlebar's commands (search, list/grid, paste, view settings, details; the
        // ones that don't fit go in its menu) with New folder, behind Up and the folder's name
        let mut actions = vec![enzui_widgets::action_bar::ActionItem::icon(
            "file.new-folder",
            "folder-plus",
            crate::i18n::tr("New Folder"),
            Msg::NewFolder,
        )];
        actions.extend(toolbar_actions(model, false, false));
        let mut bar = enz_title_bar()
            .id("files-app-window")
            // one header in every folder: the large title, as the other apps' main screens, in a
            // bar the height of their large-title rows; a subfolder only adds Up before it, so
            // the header doesn't change size or style while browsing
            .height(46.0)
            .padding_x(4.0)
            .phone_large_title(true)
            .title(title)
            .actions(actions, Msg::ToggleToolbarOverflow)
            .action_dismiss(Msg::CloseToolbarOverflow)
            .overflow_open(model.toolbar_overflow_open)
            .action_menu_id_prefix("files-app-titlebar-actions")
            .action_overflow_trigger_id(iced::advanced::widget::Id::new(
                "files-app-titlebar-overflow",
            ));
        bar = if up {
            bar.leading(enz_header_button("arrow-left", Msg::GoUp))
        } else {
            bar.leading(iced::widget::Space::new().width(Length::Fixed(4.0)))
        };
        bar.into_element()
    };
    // the places a phone reaches most: Home, Downloads, Pictures (folders under Home) and Trash;
    // Places has the rest (the desktop sidebar: storage, bookmarks, network, ...)
    let dirs = [("Downloads", "download"), ("Pictures", "image")];
    let in_dir = |name: &str| {
        !places && model.screen == Screen::Directory && model.cwd.starts_with(model.home.join(name))
    };
    let mut items = vec![NavItem::new(
        "house",
        crate::i18n::tr("Home").to_string(),
        !places
            && model.screen == Screen::Directory
            && model.cwd.starts_with(&model.home)
            && !dirs.iter().any(|(d, _)| in_dir(d)),
        Msg::PhoneSection(model.home.clone()),
    )];
    for (dir, icon) in dirs {
        if model.home.join(dir).is_dir() {
            items.push(NavItem::new(
                icon,
                crate::i18n::tr(dir).to_string(),
                in_dir(dir),
                Msg::PhoneSection(model.home.join(dir)),
            ));
        }
    }
    if let Some(place) = model.places.iter().find(|p| p.kind == PlaceKind::Trash) {
        let msg = match Model::screen_for_place(place) {
            Screen::Directory => Msg::PhoneSection(place.path.clone()),
            screen => Msg::NavigateScreen(screen, place.path.clone()),
        };
        items.push(NavItem::new(
            "trash-2",
            crate::i18n::tr("Trash").to_string(),
            !places && sidebar::is_place_selected(place, model),
            msg,
        ));
    }
    let elsewhere = !places
        && !(model.screen == Screen::Directory && model.cwd.starts_with(&model.home))
        && !model
            .places
            .iter()
            .any(|p| p.kind == PlaceKind::Trash && sidebar::is_place_selected(p, model));
    items.push(NavItem::new(
        "map-pin",
        crate::i18n::tr("Places").to_string(),
        places || elsewhere,
        Msg::PhonePlaces,
    ));
    // the storage overview, Network, the Download Manager and a Trash with something in it draw
    // their own large title and page action (and have no use for search or New folder): no app bar
    // above them repeating the title
    let own_title = match model.screen {
        Screen::Computer | Screen::Network | Screen::Downloads => true,
        Screen::Trash => !model.trash_entries.is_empty(),
        _ => false,
    };
    let header = (places || !own_title || model.search_active).then_some(header);
    // file operations in progress (copy, move, extract, ...), as on the desktop's sidebar foot,
    // just above the bottom bar (and floating with it when the bar floats)
    let activity = (!activity_center.is_empty()).then(|| {
        super::activity_status::view(
            activity_center,
            theme,
            enzui_widgets::nav_split::SidebarPresentation::Hidden,
            false,
        )
    });
    // the sections swipe sideways too; the bar is solid or floating as Settings says
    enz_phone_frame(
        header,
        enzui_widgets::phone::enz_nav_frame(content, items, activity),
        None,
    )
}

/// The storage page's device row on a phone.
// Phone: the fixed usage and actions columns would leave the name no width at all; the bar goes
// under the name instead, and the actions take only their own width
#[allow(clippy::too_many_arguments)]
pub(crate) fn device_row<'a>(
    model: &Model,
    theme: &EnzTheme,
    leading: Element<'a, Msg>,
    text: iced::widget::Column<'a, Msg>,
    usage: Element<'a, Msg>,
    actions: iced::widget::Row<'a, Msg>,
    key: String,
    name: String,
    open: Option<Msg>,
    menu: Option<String>,
) -> Element<'a, Msg> {
    let sp = &theme.spacing;
    let body = iced::widget::row![
        leading,
        column![text, usage].spacing(sp.xs()).width(Length::Fill),
        actions.mirrored(crate::i18n::rtl()),
    ]
    .mirrored(crate::i18n::rtl())
    .spacing(sp.md())
    .align_y(iced::Alignment::Center)
    .width(Length::Fill);
    let content = container(body)
        .padding(iced::Padding::from([sp.sm(), sp.md()]))
        .width(Length::Fill);
    let id = enzui_core::identity::derive_id("files-device-row", &key);
    let label = crate::i18n::format("files-open-de7585f8", &[("arg0", name.clone())]);
    let selected = model.device_row_selected.as_deref() == Some(key.as_str());
    let mut surface = match open {
        Some(open) => {
            let enter = open.clone();
            enz_list_row_surface(
                content,
                Msg::DeviceRowPressed {
                    key: key.clone(),
                    open: Box::new(open),
                },
            )
            .on_enter(move || enter.clone())
            .selectable(true)
            .selected(selected)
        }
        None => enzui_widgets::list_row_surface::enz_list_row_surface_lazy(content),
    };
    if let Some(menu) = menu {
        surface = surface.on_context(move |at| Msg::OpenLocationContextMenu(menu.clone(), at));
    }
    surface
        .id(id)
        .label(label)
        .content_height(true)
        .content_padding(0.0)
        .width(Length::Fill)
        .into()
}

/// The list row's name on a phone: the name, then date · size on a second line (a phone shows no
/// metadata columns)
pub(crate) fn list_row_name<'a>(entry: &FileEntry, palette: &Palette) -> Element<'a, Msg> {
    let detail = if matches!(entry.kind, crate::model::EntryKind::Dir) {
        services::format_modified(entry)
    } else {
        format!(
            "{} · {}",
            services::format_modified(entry),
            services::format_size(entry)
        )
    };
    iced::widget::column![
        iced::widget::text(entry.name.clone())
            .size(TextSize::Body.px() + 1.0)
            .color(palette.text)
            .wrapping(iced::widget::text::Wrapping::None),
        iced::widget::text(detail)
            .size(TextSize::Caption.px())
            .color(palette.text_muted),
    ]
    .spacing(2)
    .width(Length::Fill)
    .into()
}
