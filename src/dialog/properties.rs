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

// A label/value metadata row that sits side by side when wide and stacks when
// narrow, using `enz_labeled_content`'s auto-compact.
fn meta_row<'a>(label: &'a str, value: impl Into<String>) -> Element<'a, Msg> {
    enz_labeled_content(label).value(value).into_element()
}

// The Backups page of Properties, for an item in the home when the
// enzimOS history service is installed.
pub(crate) struct BackupInfo {
    pub(crate) path: std::path::PathBuf,
    pub(crate) dir: bool,
    pub(crate) exclusion: crate::history::Exclusion,
}

fn backups_page<'a>(backup: BackupInfo) -> Element<'a, Msg> {
    use crate::history::{Exclusion, HistoryMsg};
    let (subtitle, enabled) = match &backup.exclusion {
        Exclusion::Included => (
            crate::i18n::tr("Kept in backups, with earlier versions every hour.").to_owned(),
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
    let is_dir = info.icon == "folder";
    let mut rows = Vec::new();
    if let Some(folder) = info.path.parent() {
        rows.push(meta_row(
            crate::i18n::tr("Location"),
            crate::services::display_folder(folder, &model.home),
        ));
    }
    // A folder's size arrives when its walk finishes, with a spinner until then.
    rows.push(if info.recursive_size_pending() {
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
        (crate::i18n::tr("Accessed"), &info.accessed_text),
        (crate::i18n::tr("Link target"), &info.link_target),
    ];
    for (label, value) in texts {
        if !value.is_empty() {
            rows.push(meta_row(label, value.clone()));
        }
    }
    // `inode/directory` says nothing the picture doesn't.
    if !is_dir && !info.mime_type.is_empty() {
        rows.push(meta_row(
            crate::i18n::tr("MIME type"),
            info.mime_type.clone(),
        ));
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
    let is_dir = info.icon == "folder";
    let summary = if is_dir {
        info.kind_label.clone()
    } else {
        format!("{} · {}", info.kind_label, info.size_text)
    };
    let mut dialog = enz_properties_dialog(
        info.name.clone(),
        crate::icon::item_preview(model, &info.path, &info.name, &info.mime_type, is_dir),
        window,
        Msg::PropertiesPage,
    )
    .summary(summary)
    .id_prefix("files-app-properties")
    .page(
        "general",
        crate::i18n::tr("General"),
        general_page(model, info),
    )
    .page(
        "permissions",
        crate::i18n::tr("Permissions"),
        permissions_page(info, dirty),
    );
    if let Some(backup) = backup {
        dialog = dialog.page("backups", crate::i18n::tr("Backups"), backups_page(backup));
    }
    if let Some((server, share)) = server {
        dialog = dialog.page(
            "server",
            crate::i18n::tr("Server protection"),
            crate::view::server_strip::properties_page(server, share),
        );
    }
    dialog
        .selected(model.properties_page)
        .on_close(
            Msg::DialogEvent(ModalHostEvent::Dismissed(
                enzui_core::modal::DismissCause::CloseButton,
            )),
            Some(iced::advanced::widget::Id::new("files-app-dialog-close")),
        )
        .into_surface()
}
