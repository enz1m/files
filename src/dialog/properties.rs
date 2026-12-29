// View settings and file properties.

use super::*;
use iced::widget::column;

// Focus scope shared with the app's generic dialog lifecycle.
pub(crate) const VIEW_SETTINGS_SCOPE: &str = GENERIC_DIALOG_SCOPE;

// Permission-grid row labels and column headers in 3×3 matrix order; the
// indices are the `(row, col)` carried by `Msg::TogglePermissionBit` and read
// by `PropertiesInfo::get_bit`.
pub(crate) const PERM_ROWS: [&str; 3] = ["Owner", "Group", "Other"];
pub(crate) const PERM_COLS: [&str; 3] = ["Read", "Write", "Execute"];

// Width of one permissions-grid column, shared by header and checkbox cell so
// their centres align. The framework has no table of checkboxes.
const PERM_CELL_WIDTH: f32 = 68.0;
// Two lines of text, so a row without a name is as high as the others.
const PERM_ROW_HEIGHT: f32 = 36.0;

fn meta_row<'a>(label: &'a str, value: String) -> Element<'a, Msg> {
    row![
        enz_text(label.to_owned())
            .size(TextSize::Callout)
            .tone(TextTone::Muted),
        enz_text(value)
            .size(TextSize::Callout)
            .align(enzui_widgets::enz_text::TextAlign::End)
            .wrapping(iced::widget::text::Wrapping::WordOrGlyph)
            .full_width(),
    ]
    .mirrored(crate::i18n::rtl())
    .spacing(SpaceToken::Lg.px())
    .padding([SpaceToken::Space3.px(), SpaceToken::Md.px()])
    .into()
}

pub(crate) struct BackupInfo {
    pub(crate) path: std::path::PathBuf,
    pub(crate) dir: bool,
    pub(crate) status: Option<String>,
    pub(crate) exclusion: crate::history::Exclusion,
}

fn backups_page<'a>(backup: BackupInfo) -> Element<'a, Msg> {
    use crate::history::{Exclusion, HistoryMsg};
    let (subtitle, enabled) = match &backup.exclusion {
        Exclusion::Included => (
            backup
                .status
                .unwrap_or_else(|| crate::i18n::tr("Loading…").to_owned()),
            true,
        ),
        Exclusion::Excluded => (crate::i18n::tr("Left out of backups.").to_owned(), true),
        Exclusion::Inside(folder) => (
            crate::i18n::format(
                "files-folder-is-not-backed-up",
                &[(
                    "folder",
                    folder
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                )],
            ),
            false,
        ),
    };
    let path = backup.path.clone();
    let toggle = enz_preferences_row(crate::i18n::tr("Back up"))
        .subtitle(subtitle)
        .subtitle_wrap(true)
        .switch(backup.exclusion == Exclusion::Included, move |on| {
            Msg::History(HistoryMsg::Exclude(path.clone(), !on))
        })
        .enabled(enabled)
        .id_prefix("files-app-properties-backup")
        .into_element();
    let versions = if backup.dir {
        enz_preferences_row(crate::i18n::tr("Browse Previous Versions"))
            .action("", Msg::History(HistoryMsg::Browse(backup.path)))
    } else {
        enz_preferences_row(crate::i18n::tr("Previous Versions"))
            .action("", Msg::History(HistoryMsg::ShowVersions(backup.path)))
    }
    .id_prefix("files-app-properties-versions")
    .into_element();
    column![toggle, versions].width(Length::Fill).into()
}

fn general_page<'a>(model: &Model, info: &PropertiesInfo) -> Element<'a, Msg> {
    let mut rows = Vec::new();
    let original = model
        .trash_entries
        .iter()
        .find(|entry| entry.trashed_path == info.path);
    let path = original.map_or(&info.path, |entry| &entry.original_path);
    if let Some(folder) = path.parent()
        && info.selection.iter().all(|p| p.parent() == Some(folder))
    {
        rows.push(meta_row(
            crate::i18n::tr("Location"),
            crate::services::display_folder(folder, &model.home),
        ));
    }
    if !info.selection.is_empty() {
        let total = info.selection.iter().try_fold(0u64, |total, path| {
            let entry = model.entry_for_path(path)?;
            if entry.kind != crate::model::EntryKind::File {
                return None;
            }
            total.checked_add(entry.size)
        });
        if let Some(bytes) = total {
            rows.push(meta_row(
                crate::i18n::tr("Size"),
                crate::services::format_bytes(bytes),
            ));
        }
        return iced::widget::Column::with_children(rows)
            .width(Length::Fill)
            .into();
    }
    // A folder's size arrives when its walk finishes, with a spinner until then.
    rows.push(if info.recursive_size_pending() && !info.is_symlink {
        enz_labeled_content(crate::i18n::tr("Size"))
            .control_view(|_| {
                row![
                    enz_spinner().size(14.0).into_element(),
                    enz_text(crate::i18n::tr(RECURSIVE_SIZE_COMPUTING))
                        .size(TextSize::Callout)
                        .tone(TextTone::Muted)
                        .into_element(),
                ]
                .mirrored(crate::i18n::rtl())
                .spacing(SpaceToken::Space3.px())
                .align_y(Alignment::Center)
                .into()
            })
            .into_element()
    } else if info.recursive_size_text.is_empty() {
        meta_row(crate::i18n::tr("Size"), info.size_text.clone())
    } else {
        meta_row(crate::i18n::tr("Size"), info.recursive_size_text.clone())
    });
    let texts = [
        (crate::i18n::tr("Contents"), &info.content_summary),
        (crate::i18n::tr("Date modified"), &info.modified_text),
        (crate::i18n::tr("Link target"), &info.link_target),
    ];
    for (label, value) in texts {
        if !value.is_empty() {
            rows.push(meta_row(label, value.clone()));
        }
    }
    iced::widget::Column::with_children(rows)
        .width(Length::Fill)
        .into()
}

fn permissions_page<'a>(info: &PropertiesInfo, dirty: bool) -> Element<'a, Msg> {
    let cell = |content: Element<'a, Msg>| {
        iced::widget::container(content)
            .width(PERM_CELL_WIDTH)
            .align_x(Alignment::Center)
    };
    let mut header = row![Space::new().width(Length::Fill)];
    for column in PERM_COLS {
        header = header.push(cell(
            enz_text(crate::i18n::tr(column))
                .size(TextSize::Footnote)
                .tone(TextTone::Muted)
                .into_element(),
        ));
    }
    let mut grid = column![header.mirrored(crate::i18n::rtl())].spacing(SpaceToken::Space3.px());
    let names = [info.owner.as_str(), info.group.as_str(), ""];
    for (index, (label, name)) in PERM_ROWS.iter().zip(names).enumerate() {
        let who = crate::i18n::tr(label);
        let mut caption = column![enz_text(who).size(TextSize::Callout).into_element()];
        if !name.is_empty() {
            caption = caption.push(
                enz_text(name.to_owned())
                    .size(TextSize::Footnote)
                    .tone(TextTone::Muted)
                    .single_line_elided()
                    .into_element(),
            );
        }
        let mut line = row![caption.width(Length::Fill)]
            .height(Length::Shrink.min(PERM_ROW_HEIGHT))
            .align_y(Alignment::Center);
        for (bit, column) in PERM_COLS.iter().enumerate() {
            line = line.push(cell(
                enz_checkbox(info.get_bit(index, bit).unwrap_or(false), "", move |_| {
                    Msg::TogglePermissionBit {
                        row: index,
                        col: bit,
                    }
                })
                .enabled(info.editable)
                .aria_label(format!("{who}, {}", crate::i18n::tr(column)))
                .id(iced::advanced::widget::Id::from(format!(
                    "files-app-perm-{index}-{bit}"
                )))
                .into_element(),
            ));
        }
        grid = grid.push(line.mirrored(crate::i18n::rtl()));
    }
    // From the same bits, so `ls -l` and octal always match the grid.
    let codes = enz_text(crate::i18n::format(
        "files-permission-codes",
        &[
            ("symbolic", info.symbolic_permissions()),
            ("octal", info.octal_permissions()),
        ],
    ))
    .size(TextSize::Footnote)
    .tone(TextTone::Muted)
    .into_element();
    // Inert until a bit differs from the mode last read from disk.
    let apply = enz_button(crate::i18n::tr("Apply"), Msg::ApplyPermissions)
        .kind(ButtonKind::Accent)
        .enabled(dirty)
        .into_element();
    let footer = row![codes, Space::new().width(Length::Fill), apply]
        .align_y(Alignment::Center)
        .mirrored(crate::i18n::rtl());
    column![grid, footer]
        .spacing(SpaceToken::Lg.px())
        .padding([SpaceToken::Sm.px(), SpaceToken::Md.px()])
        .width(Length::Fill)
        .into()
}

pub(crate) fn properties<'a>(
    model: &Model,
    info: &PropertiesInfo,
    dirty: bool,
    backup: Option<BackupInfo>,
    server: Option<(
        &'a crate::server_link::ServerSnapshot,
        &'a crate::server_link::ShareProtection,
    )>,
    window: iced::Size,
) -> Element<'a, Msg> {
    let multiple = !info.selection.is_empty();
    let is_dir = info.icon == "folder";
    let name = if multiple {
        crate::i18n::count("files-item-count", info.selection.len() as u64)
    } else {
        model
            .trash_entries
            .iter()
            .find(|entry| entry.trashed_path == info.path)
            .map_or_else(|| info.name.clone(), |entry| entry.name.clone())
    };
    let summary = if multiple {
        String::new()
    } else if is_dir {
        info.kind_label.clone()
    } else {
        format!("{} · {}", info.kind_label, info.size_text)
    };
    let label = crate::i18n::format("files-who", &[]);
    let options = [
        "files-only-me",
        "files-all-read",
        "files-all-write",
        "files-custom",
    ]
    .map(|key| crate::i18n::format(key, &[]));
    let access = enz_preferences_row(label.clone())
        .control(
            enz_combo_box("", options.to_vec(), None, |_| Msg::PropertiesAccess(3))
                .selected_index(Some(info.preset()))
                .on_select_index(Msg::PropertiesAccess)
                .enabled(info.editable)
                .aria_label(label)
                .id_prefix("files-access")
                .width(Length::Fixed(190.0))
                .popup_width(245.0),
        )
        .into_element();
    let mut page = column![
        general_page(model, info),
        enzui_widgets::divider::enz_divider().into_element(),
        access
    ]
    .spacing(SpaceToken::Xs.px())
    .width(Length::Fill);
    if let Some(backup) = backup {
        page = page.push(backups_page(backup));
    }
    if !multiple && let Some((server, share)) = server {
        page = page.push(crate::view::server_strip::properties_page(server, share));
    }
    let mut details = column![].width(Length::Fill);
    if !multiple {
        if !is_dir && !info.mime_type.is_empty() {
            details = details.push(meta_row(
                crate::i18n::tr("MIME type"),
                info.mime_type.clone(),
            ));
        }
        if !info.accessed_text.is_empty() {
            details = details.push(meta_row(
                crate::i18n::tr("Accessed"),
                info.accessed_text.clone(),
            ));
        }
    }
    let paths = if multiple {
        info.selection.as_slice()
    } else {
        std::slice::from_ref(&info.path)
    };
    if model.screen != crate::model::Screen::Trash
        && !crate::services::is_virtual(&model.cwd)
        && paths.len() <= 32
        && let Some(entries) = paths
            .iter()
            .map(|p| model.entry_for_path(p).cloned())
            .collect::<Option<Vec<_>>>()
        && model
            .shared
            .extensions
            .actions(&entries, false)
            .iter()
            .any(|(ext, _)| ext.id == "dev.enzim.checksums")
    {
        details = details.push(
            enz_preferences_row(crate::i18n::format("files-checksum", &[]))
                .subtitle(crate::i18n::format("files-sha-compare", &[]))
                .subtitle_wrap(true)
                .control(
                    enz_button(
                        crate::i18n::tr("Copy"),
                        Msg::RunExtension {
                            extension: "dev.enzim.checksums".into(),
                            action: "sha256".into(),
                            path: info.path.clone(),
                            background: false,
                        },
                    )
                    .enabled(!model.shared.extensions.busy)
                    .kind(ButtonKind::Secondary)
                    .size(enzui_widgets::button::ButtonSize::Sm),
                )
                .into_element(),
        );
    }
    if multiple {
        for path in paths.iter().take(32) {
            details = details.push(meta_row(
                "",
                crate::services::display_folder(path, &model.home),
            ));
        }
        if paths.len() > 32 {
            details = details.push(meta_row("", "…".into()));
        }
    } else {
        details = details.push(permissions_page(info, dirty));
    }
    let page = page
        .push(enzui_widgets::divider::enz_divider().into_element())
        .push(
            enz_expander(
                crate::i18n::format("files-technical", &[]),
                model.properties_details,
                Msg::PropertiesDetails,
            )
            .variant(enzui_widgets::expander::ExpanderVariant::Plain)
            .content(details.into())
            .into_element(),
        );
    enz_properties_dialog(
        name,
        crate::icon::item_preview(model, &info.path, &info.name, &info.mime_type, is_dir),
        window,
        |_| Msg::PropertiesDetails(false),
    )
    .summary(summary)
    .id_prefix("files-app-properties")
    .page("all", crate::i18n::tr("General"), page)
    .on_close(
        Msg::DialogEvent(ModalHostEvent::Dismissed(
            enzui_core::modal::DismissCause::CloseButton,
        )),
        Some(iced::advanced::widget::Id::new("files-app-dialog-close")),
    )
    .into_surface()
}
