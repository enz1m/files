// The view layer. Reads only the `Model`; never touches the filesystem.

pub(crate) mod activity_status;
pub(crate) mod computer;
pub(crate) mod downloads;
pub(crate) mod grid;
pub(crate) mod journal_prompt;
pub(crate) mod list;
pub(crate) mod network;
pub(crate) mod phone;
pub(crate) mod preview;
pub(crate) mod project_strip;
pub(crate) mod server_strip;
pub(crate) mod shell;
pub(crate) mod sidebar;
pub(crate) mod storage;
pub(crate) mod widgets;

use crate::model::Model;

pub(crate) use shell::{FILES_MENU_NEW_TAB, FILES_MENU_NEW_WINDOW, files_menu_model};

// Hover text for an icon button, left out where the icon is familiar.
pub(crate) fn hint<'a>(icon: &str, label: &'a str) -> &'a str {
    match icon {
        "x" | "circle-x" | "play" | "pause" | "rotate-cw" => "",
        _ => label,
    }
}

pub(crate) const EMPTY_FOLDER_TITLE: &str = "This folder is empty";

pub(crate) const EMPTY_FOLDER_DESCRIPTION: &str = "Drop files or create a new one to get started.";
/// A phone has no file drag: [`EMPTY_FOLDER_DESCRIPTION`] without "Drop files"
pub(crate) const EMPTY_FOLDER_DESCRIPTION_PHONE: &str = "Create a file or folder to get started.";

/// The empty folder's description for this form factor
pub(crate) fn empty_folder_description() -> &'static str {
    if enzui_widgets::phone::is_phone() {
        EMPTY_FOLDER_DESCRIPTION_PHONE
    } else {
        crate::i18n::tr(EMPTY_FOLDER_DESCRIPTION)
    }
}

pub(crate) const SEARCHING_TITLE: &str = "Searching\u{2026}";

// A command the no-matches page offers to widen the search.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WidenSearch {
    SearchSubfolders,
    ClearFilters,
    ShowHidden,
}

impl WidenSearch {
    fn action(self) -> enzui_core::Action<crate::message::Msg> {
        use crate::message::Msg;
        let (id, label, message) = match self {
            Self::SearchSubfolders => (
                "search-subfolders",
                "Search subfolders",
                Msg::SetSearchScope(true),
            ),
            Self::ClearFilters => ("clear-filters", "Clear filters", Msg::ClearSearchFilters),
            Self::ShowHidden => ("show-hidden", "Show hidden files", Msg::ToggleHidden),
        };
        enzui_core::Action::new(id, message).with_label(crate::i18n::tr(label))
    }
}

// What a search with no rows shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SearchEmpty {
    // The subfolder walk has not found anything yet.
    Searching,
    NoMatches {
        title: String,
        description: String,
        // At most two, primary first.
        actions: Vec<WidenSearch>,
    },
}

// A query short enough for a page title.
fn bounded_query(query: &str) -> String {
    const MAX_CHARS: usize = 40;
    let query = query.trim();
    if query.chars().count() <= MAX_CHARS {
        return query.to_owned();
    }
    let mut short: String = query.chars().take(MAX_CHARS - 1).collect();
    short.push('\u{2026}');
    short
}

// The page for a search with no rows: what it looked for, where, and what
// would widen it.
pub(crate) fn search_empty(model: &Model) -> SearchEmpty {
    let recursive = crate::model::ProjectionPolicy::from_model(model).recursive();
    if recursive && model.search_walking {
        return SearchEmpty::Searching;
    }
    let place = model
        .breadcrumb_segments()
        .pop()
        .map(|(label, _)| label)
        .unwrap_or_default();
    let filtered = model.search_filter_type != crate::model::SearchFilterType::Any
        || model.search_filter_date != crate::model::SearchFilterDate::Any;
    let mut actions = Vec::new();
    if !recursive && !model.search_query.is_empty() {
        actions.push(WidenSearch::SearchSubfolders);
    }
    if filtered {
        actions.push(WidenSearch::ClearFilters);
    }
    if recursive && !model.shared.show_hidden {
        actions.push(WidenSearch::ShowHidden);
    }
    actions.truncate(2);
    let title = if model.search_query.is_empty() {
        crate::i18n::tr("No items match the filters").to_owned()
    } else {
        crate::i18n::format(
            "files-no-results-for-query",
            &[("query", bounded_query(&model.search_query))],
        )
    };
    let description = crate::i18n::format(
        if recursive {
            "files-searched-place-and-subfolders"
        } else {
            "files-searched-only-place"
        },
        &[("place", place)],
    );
    SearchEmpty::NoMatches {
        title,
        description,
        actions,
    }
}

pub(crate) fn empty_directory_page(model: &Model) -> iced::Element<'static, crate::message::Msg> {
    use crate::{i18n::tr, message::Msg};
    use enzui_core::Action;
    use enzui_widgets::action_emphasis::ActionEmphasis;
    use enzui_widgets::status_page::enz_status_page;

    // Search with an empty query lists the folder through any filters, so
    // only a query or a filter turns an empty page into a search result.
    let filtered = model.search_filter_type != crate::model::SearchFilterType::Any
        || model.search_filter_date != crate::model::SearchFilterDate::Any;
    if model.search_active && (!model.search_query.is_empty() || filtered) {
        return match search_empty(model) {
            SearchEmpty::Searching => enz_status_page(tr(SEARCHING_TITLE))
                .icon("search")
                .into_element(),
            SearchEmpty::NoMatches {
                title,
                description,
                actions,
            } => {
                let mut page = enz_status_page(title)
                    .description(description)
                    .icon("search-x");
                let mut actions = actions.into_iter();
                if let Some(primary) = actions.next() {
                    page = page.primary_action(primary.action());
                }
                if let Some(secondary) = actions.next() {
                    page = page.secondary_action(secondary.action());
                }
                page.into_element()
            }
        };
    }

    let mut page = enz_status_page(tr(EMPTY_FOLDER_TITLE))
        .description(empty_folder_description())
        .icon("folder-open");
    if !crate::services::is_virtual(&model.cwd) {
        page = page
            .primary_action(Action::new("new-folder", Msg::NewFolder).with_label(tr("New Folder")))
            .primary_action_emphasis(ActionEmphasis::Neutral)
            .secondary_action(Action::new("new-file", Msg::NewFile).with_label(tr("New File")));
    }
    page.into_element()
}

pub(crate) const DETAILS_EMPTY_HINT: &str = "Select a file to view details.";

// Thumbnail scheduling and shortcut dispatch share the shell's geometry resolver.
pub(crate) fn shell_geometry(
    model: &Model,
    theme: &enzui_theme::EnzTheme,
    window_width: f32,
) -> enzui_widgets::app_shell::ShellGeometry {
    enzui_widgets::app_shell::enz_app_shell::<crate::message::Msg>(|| {
        iced::widget::Space::new().into()
    })
    .layout(enzui_widgets::app_shell::ShellLayout::TitlebarSidebarContent)
    .tokens(shell::shell_tokens_for())
    .breakpoints(theme.breakpoints)
    .state(model.nav)
    .geometry_for(window_width.max(0.0))
}

mod native_transfer;

// Relative subfolder path for an entry shown in recursive search results.
pub(crate) fn search_result_location(
    model: &Model,
    entry: &crate::model::FileEntry,
) -> Option<String> {
    if !model.search_active
        || model.search_scope != crate::model::SearchScope::Everywhere
        || model.search_query.is_empty()
    {
        return None;
    }
    let parent = entry.path.parent()?;
    let rel = parent.strip_prefix(&model.cwd).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    Some(rel.to_string_lossy().into_owned())
}
