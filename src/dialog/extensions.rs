use super::*;
use crate::extensions::{Change, SettingKind, Worker};
use enzui_services::extension_package::{DraftValue, SettingField, SettingsDraft};
use enzui_widgets::dialog_actions::dialog_action;
use enzui_widgets::form::{FormRow, enz_form, form_break, form_field, form_row};
use enzui_widgets::preferences_row::enz_preferences_row;
use enzui_widgets::task_dialog::enz_task_dialog;
use enzui_widgets::text_field::enz_text_field_owned;
use enzui_widgets::toggle::enz_toggle;
use enzui_widgets::toolbar_icon::enz_toolbar_icon;
use iced::widget::column;

const EXTENSION_SETTINGS_WIDTH: f32 = 460.0;

// A round icon action for a row's suffix slot, named for assistive technology.
pub(super) fn row_icon<'a>(icon: &'a str, label: String, on_press: Msg) -> Element<'a, Msg> {
    enz_toolbar_icon(icon, on_press)
        .aria_label(label.clone())
        .tooltip(label)
        .into_element()
}

// The installed extensions, the install and restore actions, and any pending
// package review or removal confirmation.
pub(super) fn management<'a>(model: &'a Model, theme: &'a EnzTheme) -> Element<'a, Msg> {
    let catalog = &model.shared.extensions;
    let enabled = !catalog.busy && catalog.root.is_some();

    // Each extension reads like a built-in setting: its name and origin, its
    // settings and removal as icons, and its switch at the trailing edge.
    let mut rows = column![].width(Length::Fill);
    for entry in &catalog.entries {
        let id = entry.id.clone();
        let mut subtitle = entry.manifest.as_ref().map_or_else(String::new, |m| {
            let origin = crate::i18n::format(
                "files-extension-origin",
                &[
                    ("version", m.version.clone()),
                    ("author", m.author.clone()),
                    (
                        "origin",
                        crate::i18n::tr(if entry.bundled {
                            "Bundled"
                        } else {
                            "Installed"
                        })
                        .to_owned(),
                    ),
                ],
            );
            format!("{origin}\n{}", entry.display_text(&m.description))
        });
        if let Some(error) = &entry.problem {
            subtitle = format!("{subtitle}\n{error}");
        }
        let name = entry.display_name();
        let settings_label =
            crate::i18n::format("files-extension-settings-for", &[("name", name.clone())]);
        let remove_label =
            crate::i18n::format("files-extension-remove-name", &[("name", name.clone())]);
        let mut row = enz_preferences_row(name)
            .subtitle(subtitle)
            .id_prefix(format!("files-extension-{}", entry.id))
            .enabled(enabled && entry.problem.is_none());
        if !catalog.busy {
            row = row.suffix(
                enz_toolbar_icon("settings", Msg::ExtensionDetails(entry.id.clone()))
                    .aria_label(settings_label.clone())
                    .tooltip(settings_label)
                    .id(extension_settings_invoker_id(&entry.id)),
            );
        }
        if enabled {
            row = row.suffix(row_icon(
                "trash-2",
                remove_label,
                Msg::AskRemoveExtension(entry.id.clone()),
            ));
        }
        rows = rows.push(
            row.switch(entry.active(), move |value| {
                Msg::ChangeExtension(Change::Enable(id.clone(), value))
            })
            .into_element(),
        );
    }
    rows = rows.push(
        enz_preferences_row(crate::i18n::tr("Install from file…"))
            .subtitle(crate::i18n::tr(
                "Install a .enzfiles package, or double-click it in Files.",
            ))
            .enabled(enabled)
            .action("", Msg::BeginInstallExtension)
            .into_element(),
    );
    rows = rows.push(
        enz_preferences_row(crate::i18n::tr("Restore bundled extensions"))
            .enabled(enabled)
            .action("", Msg::ChangeExtension(Change::Restore))
            .into_element(),
    );
    if catalog.running {
        rows = rows.push(
            enz_preferences_row(crate::i18n::tr("Cancel action"))
                .action("", Msg::CancelExtensionAction)
                .into_element(),
        );
    }

    let mut body = column![
        enz_preferences_group(rows)
            .title(crate::i18n::tr("Extensions"))
            .into_element()
    ]
    .spacing(theme.spacing.md())
    .width(Length::Fill);
    if let Some(error) = &catalog.error {
        body = body.push(enz_text(error).tone(TextTone::Danger).into_element());
    }
    if let Some(review) = package_review(model, theme, enabled) {
        body = body.push(review);
    }
    if let Some(id) = &catalog.remove {
        let name = catalog
            .entries
            .iter()
            .find(|e| e.id == *id)
            .map_or(id.as_str(), |e| e.name());
        body = body.push(
            enz_preferences_group(
                column![
                    enz_text(crate::i18n::format(
                        "files-remove-name-its-saved-settings-will-ed33921c",
                        &[("name", name.to_owned())]
                    ))
                    .size(TextSize::Caption)
                    .into_element(),
                    row![
                        enz_button(
                            crate::i18n::tr("Remove extension"),
                            Msg::ConfirmRemoveExtension
                        )
                        .kind(ButtonKind::Destructive)
                        .enabled(enabled)
                        .into_element(),
                        enz_button(crate::i18n::tr("Cancel"), Msg::CancelExtensionReview)
                            .kind(ButtonKind::Quiet)
                            .enabled(enabled)
                            .into_element()
                    ]
                    .mirrored(crate::i18n::rtl())
                    .spacing(theme.spacing.sm())
                ]
                .spacing(theme.spacing.sm()),
            )
            .title(crate::i18n::tr("Remove extension"))
            .into_element(),
        );
    }
    body.into()
}

// The review of a package chosen for install or update.
fn package_review<'a>(
    model: &'a Model,
    theme: &'a EnzTheme,
    enabled: bool,
) -> Option<Element<'a, Msg>> {
    let catalog = &model.shared.extensions;
    let package = catalog.pending.as_ref()?;
    let m = &package.manifest;
    let update = catalog.entries.iter().find(|e| e.id == m.id);
    let label = if update.is_some() {
        crate::i18n::tr("Update extension")
    } else {
        crate::i18n::tr("Install extension")
    };
    let mut review = column![
        enz_text(crate::i18n::format(
            "files-review-408b5f87",
            &[("arg0", m.name.clone())]
        ))
        .size(TextSize::Body)
        .into_element(),
        enz_text(crate::i18n::format(
            "files-extension-author-version",
            &[("author", m.author.clone()), ("version", m.version.clone())]
        ))
        .size(TextSize::Caption)
        .into_element(),
        enz_text(&m.description)
            .size(TextSize::Caption)
            .into_element()
    ]
    .spacing(theme.spacing.sm())
    .width(Length::Fill);
    if let Some(old) = update.and_then(|e| e.manifest.as_ref()) {
        review = review.push(
            enz_text(crate::i18n::format(
                "files-replaces-version-by-the-update-starts-572a249c",
                &[
                    ("arg0", (old.version).clone()),
                    ("arg1", (old.author).clone()),
                ],
            ))
            .size(TextSize::Caption)
            .into_element(),
        );
    }
    if matches!(m.worker, Worker::Native { .. }) {
        review = review.push(enz_text(crate::i18n::tr("Native extensions run with your account’s permissions. Install only extensions from authors you trust.")).size(TextSize::Caption).into_element());
    }
    if !m.permissions.is_empty() {
        review = review.push(
            enz_text(crate::i18n::format(
                "files-host-access-5b6cba8d",
                &[(
                    "arg0",
                    (m.permissions
                        .iter()
                        .map(|p| match p {
                            crate::extensions::Permission::Clipboard => {
                                crate::i18n::tr("copy text to clipboard")
                            }
                            crate::extensions::Permission::Navigate => {
                                crate::i18n::tr("open local folders")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")),
                )],
            ))
            .size(TextSize::Caption)
            .into_element(),
        );
    }
    if let Some(reason) = m.compatibility() {
        review = review.push(
            enz_text(reason)
                .size(TextSize::Caption)
                .tone(TextTone::Danger)
                .into_element(),
        );
    }
    review = review.push(
        row![
            enz_button(label, Msg::ConfirmInstallExtension)
                .kind(ButtonKind::Accent)
                .enabled(enabled)
                .into_element(),
            enz_button(crate::i18n::tr("Cancel"), Msg::CancelExtensionReview)
                .kind(ButtonKind::Quiet)
                .enabled(!catalog.busy)
                .into_element()
        ]
        .mirrored(crate::i18n::rtl())
        .spacing(theme.spacing.sm()),
    );
    Some(
        enz_preferences_group(review)
            .title(crate::i18n::tr("Package review"))
            .into_element(),
    )
}

// The invoker name of the Downloads settings button; package ids never hold a space.
pub(crate) const DOWNLOADS_SETTINGS: &str = "built-in downloads";

pub(crate) fn extension_settings_invoker_id(id: &str) -> iced::advanced::widget::Id {
    iced::advanced::widget::Id::from(format!("files-extension-settings-{id}"))
}

// One extension's settings, in a window over Settings.
pub(crate) fn extension_settings<'a>(model: &'a Model, entry_id: &str) -> Element<'a, Msg> {
    let catalog = &model.shared.extensions;
    let Some(entry) = catalog.entries.iter().find(|e| e.id == entry_id) else {
        return Space::new().into();
    };
    let close = Msg::ExtensionDetails(entry.id.clone());
    let dialog = enz_task_dialog(entry.display_name()).width(EXTENSION_SETTINGS_WIDTH);
    let Some(m) = &entry.manifest else {
        let problem = entry.problem.as_deref().unwrap_or_default();
        return dialog
            .content(enz_text(problem).tone(TextTone::Danger))
            .on_close(close)
            .into_surface();
    };
    let enabled = !catalog.busy && catalog.root.is_some();
    let applied = SettingsDraft::new(&m.settings, &entry.settings());
    let draft = catalog.drafts.get(&entry.id).unwrap_or(&applied);
    let mut rows: Vec<_> = draft
        .fields(&m.settings)
        .iter()
        .filter_map(|field| extension_setting(&entry.id, field, enabled))
        .collect();
    let has_settings = !rows.is_empty();
    if !has_settings {
        rows.push(form_row(
            enz_text(crate::i18n::tr("This extension has no settings.")).tone(TextTone::Muted),
        ));
    }
    rows.push(form_break());
    let mut notes = vec![m.id.clone()];
    if matches!(m.worker, Worker::Native { .. }) {
        notes.push(
            crate::i18n::tr("This native worker runs with your account’s permissions.").to_owned(),
        );
    }
    rows.push(form_row(
        enz_text(notes.join("\n"))
            .size(TextSize::Footnote)
            .tone(TextTone::Muted),
    ));
    let dialog = dialog
        .subtitle(entry.display_text(&m.description))
        .content(enz_form(rows).inset(SpaceToken::None));
    if !has_settings {
        return dialog.on_close(close).into_surface();
    }
    let ready = draft.is_changed(&m.settings) && draft.apply(&m.settings).is_ok();
    dialog
        .action(dialog_action(crate::i18n::tr("Cancel"), close))
        .action(
            dialog_action(
                crate::i18n::tr("Save"),
                Msg::SaveExtensionSettings(entry.id.clone()),
            )
            .kind(ButtonKind::Accent)
            .enabled(enabled && ready),
        )
        .into_surface()
}

// The Downloads feature's settings, in a window over Settings.
pub(crate) fn downloads_settings<'a>(model: &'a Model) -> Element<'a, Msg> {
    let downloads = &model.shared.downloads;
    let draft = &downloads.settings_draft;
    let field = |label: &'static str,
                 id: &str,
                 value: &'a str,
                 hint: &'static str,
                 edited: fn(String) -> Msg| {
        let input = enz_text_field("", "", value, edited)
            .aria_label(label)
            .id_prefix(format!("files-downloads-{id}"))
            .input_purpose(iced::advanced::input_method::Purpose::Digits)
            .description(hint);
        form_field(label, input)
    };
    let unit = crate::i18n::tr("KiB/s, 0 for no limit");
    let mut rows = vec![
        field(
            crate::i18n::tr("Download limit"),
            "download-limit",
            &draft.max_download_kib,
            unit,
            Msg::TorrentDownloadLimitChanged,
        ),
        field(
            crate::i18n::tr("Upload limit"),
            "upload-limit",
            &draft.max_upload_kib,
            unit,
            Msg::TorrentUploadLimitChanged,
        ),
        field(
            crate::i18n::tr("Downloads at once"),
            "concurrency",
            &draft.concurrency,
            crate::i18n::tr("1 to 16"),
            Msg::DownloadConcurrencyChanged,
        ),
    ];
    let problem = |text: String| form_row(enz_text(text).tone(TextTone::Danger));
    let remedy = |label, message| {
        form_row(enz_button(crate::i18n::tr(label), message).kind(ButtonKind::Secondary))
    };
    if let Some(refusal) = &downloads.settings_refusal {
        rows.push(problem(crate::i18n::format(
            "files-label-detail",
            &[
                (
                    "title",
                    crate::i18n::tr(crate::downloads::SETTINGS_REFUSED_TITLE).to_owned(),
                ),
                ("detail", refusal.message().to_owned()),
            ],
        )));
        rows.push(remedy("Retry loading settings", Msg::RetryDownloadSettings));
        rows.push(remedy("Replace with defaults", Msg::RetireDownloadSettings));
    } else if downloads.settings_durability_debt {
        rows.push(problem(
            crate::i18n::tr("Settings saved but durability is uncertain").to_owned(),
        ));
        rows.push(remedy("Retry saving settings", Msg::RetryDownloadSettings));
    }
    if let Some(error) = &draft.error {
        rows.push(problem(error.clone()));
    }
    rows.push(form_break());
    rows.push(form_row(
        enz_text(crate::i18n::format(
            "files-torrent-policy-16b3a907",
            &[(
                "arg0",
                downloads.settings.torrent_policy.description().to_owned(),
            )],
        ))
        .size(TextSize::Footnote)
        .tone(TextTone::Muted),
    ));
    enz_task_dialog(crate::i18n::tr("Downloads"))
        .width(EXTENSION_SETTINGS_WIDTH)
        .content(enz_form(rows).inset(SpaceToken::None))
        .action(dialog_action(
            crate::i18n::tr("Cancel"),
            Msg::ShowDownloadsSettings(false),
        ))
        .action(
            dialog_action(crate::i18n::tr("Save"), Msg::ApplyDownloadSettings)
                .kind(ButtonKind::Accent)
                .enabled(!downloads.has_settings_debt_or_refusal() && downloads.settings_edited()),
        )
        .into_surface()
}

fn extension_setting<'a>(
    extension: &str,
    field: &SettingField<'_>,
    enabled: bool,
) -> Option<FormRow<'a, Msg>> {
    let setting = field.spec;
    let edited = {
        let extension = extension.to_owned();
        let key = setting.id.clone();
        move |value| Msg::ExtensionSettingEdited {
            extension: extension.clone(),
            key: key.clone(),
            value,
        }
    };
    let id = format!("extension-{extension}-{}", setting.id);
    let control: Element<'a, Msg> = match (&setting.value, field.value) {
        (SettingKind::Toggle { .. }, DraftValue::Toggle(value)) => {
            enz_toggle(*value, "", move |value| edited(DraftValue::Toggle(value)))
                .aria_label(setting.label.clone())
                .id_prefix(id)
                .enabled(enabled)
                .into()
        }
        (SettingKind::Text { .. } | SettingKind::Integer { .. }, DraftValue::Text(text)) => {
            let mut input = enz_text_field_owned("", "", text.clone(), move |text| {
                edited(DraftValue::Text(text))
            })
            .aria_label(setting.label.clone())
            .id_prefix(id)
            .enabled(enabled);
            if let Some(problem) = field.problem {
                input = input.error(problem.to_string());
            }
            input.into()
        }
        (SettingKind::Choice { choices, .. }, DraftValue::Choice(selected)) => enz_combo_box(
            "",
            choices.clone(),
            Some(selected.clone()),
            move |value: String| edited(DraftValue::Choice(value)),
        )
        .aria_label(setting.label.clone())
        .id_prefix(id)
        .enabled(enabled)
        .into(),
        _ => return None,
    };
    Some(form_field(setting.label.clone(), control))
}
