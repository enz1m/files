// Conflicts, open-with, attach, downloads, matching, activity, shortcuts.

use super::*;
use enzui_theme::text_scale::ui_px;
use iced::widget::column;

// Keep both has the first focus, so Enter never replaces anything.
pub(crate) fn keep_both_id() -> iced::advanced::widget::Id {
    iced::advanced::widget::Id::new("files-app-conflict-keep-both")
}

// One side of a conflict: where it is, when it changed and what it is.
fn conflict_card(
    model: &Model,
    heading: String,
    path: &std::path::Path,
    name: &str,
    info: &crate::conflict::ItemInfo,
) -> enzui_widgets::EnzFileCard {
    enz_file_card(
        heading,
        crate::icon::item_preview(model, path, name, &info.mime, info.is_dir),
    )
    .detail(
        info.modified
            .map(crate::services::format_time)
            .unwrap_or_default(),
    )
    .detail(info.summary.clone())
}

// The conflict-resolution dialog.
//
// The replacing button's label and message both derive from the conflict kind,
// so `Merge` and `Replace` always match their operation.
pub(crate) fn conflicts<'a>(
    model: &Model,
    queue: &crate::conflict::ConflictQueue,
    busy: bool,
) -> Element<'a, Msg> {
    use crate::conflict::{ClipMode, ConflictChoice};

    let Some(current) = queue.current.as_ref() else {
        return Space::new().into();
    };
    let name = current.name();
    let folder = current.dst.parent().unwrap_or(&queue.dest_dir);
    let folder = folder
        .file_name()
        .map_or_else(|| folder.to_string_lossy(), |name| name.to_string_lossy())
        .into_owned();
    let restoring = model.pending_trash_restore.is_some();
    let merging = current.kind.is_merge();
    let incoming = match queue.clip_mode {
        _ if restoring => crate::i18n::tr("From the Trash"),
        ClipMode::Copy => crate::i18n::tr("The one you’re copying"),
        ClipMode::Cut => crate::i18n::tr("The one you’re moving"),
    };
    let comparison = enz_file_comparison(
        conflict_card(
            model,
            crate::i18n::format("files-conflict-already-in", &[("folder", folder)]),
            &current.dst,
            &name,
            &current.dst_info,
        ),
        conflict_card(
            model,
            incoming.to_owned(),
            &current.src,
            &name,
            &current.src_info,
        ),
    );
    let mut body = column![comparison]
        .spacing(SpaceToken::Lg.px())
        .width(Length::Fill);
    if !queue.remaining.is_empty() {
        body = body.push(
            enz_checkbox(
                queue.apply_to_all,
                crate::i18n::tr("Apply to all remaining conflicts"),
                Msg::SetApplyToAllConflicts,
            )
            .enabled(!busy)
            .into_element(),
        );
    }
    // A running copy can still be cancelled between files.
    let stop = !busy || queue.clip_mode == ClipMode::Copy;
    let mut dialog = enz_task_dialog(crate::i18n::format(
        if merging {
            "files-conflict-merge"
        } else {
            "files-conflict-replace"
        },
        &[("name", name)],
    ))
    .width(CONFLICT_WIDTH)
    .content(body);
    if merging {
        dialog = dialog.subtitle(crate::i18n::tr(
            "Merging adds what’s inside to the folder that is already there.",
        ));
    }
    dialog = if queue.is_single() {
        dialog.action(dialog_action(crate::i18n::tr("Cancel"), Msg::CancelConflicts).enabled(stop))
    } else {
        dialog
            .action(
                dialog_action(
                    match queue.clip_mode {
                        ClipMode::Copy => crate::i18n::tr("Stop copying"),
                        ClipMode::Cut => crate::i18n::tr("Stop moving"),
                    },
                    Msg::CancelConflicts,
                )
                .leading()
                .enabled(stop),
            )
            .action(
                dialog_action(
                    crate::i18n::tr("Skip"),
                    Msg::ResolveConflict(ConflictChoice::Skip),
                )
                .enabled(!busy),
            )
    };
    dialog
        .action(
            dialog_action(
                current.kind.primary_label(),
                Msg::ResolveConflict(ConflictChoice::primary_for(current.kind)),
            )
            .enabled(!busy),
        )
        .action(
            dialog_action(
                crate::i18n::tr("Keep both"),
                Msg::ResolveConflict(ConflictChoice::KeepBoth),
            )
            .kind(ButtonKind::Accent)
            .enabled(!busy)
            .id(keep_both_id()),
        )
        .into_surface()
}

const CONFLICT_WIDTH: f32 = 460.0;

const OPEN_WITH_WIDTH: f32 = 480.0;
// What the dialog and the window around it need besides the list of apps:
// distances, and what grows with the text.
const OPEN_WITH_SPACES: f32 = 208.0;
const OPEN_WITH_TEXT: f32 = 100.0;
// The subtitle's second line in a narrow window.
const OPEN_WITH_SECOND_LINE: f32 = 20.0;
// Below this width the buttons are stacked and the check box takes two lines.
const OPEN_WITH_BUTTONS: f32 = 370.0;
const OPEN_WITH_STACKED_BUTTONS: f32 = 110.0;
const OPEN_WITH_PICTURE: f32 = 40.0;

pub(crate) fn open_with<'a>(
    model: &Model,
    state: &'a crate::open_with::OpenWithState,
    window: Size,
) -> Element<'a, Msg> {
    let picture = state.files.last().map(|path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        crate::icon::item_preview(model, path, &name, &state.mime, false)
            .icon_size(ui_px(OPEN_WITH_PICTURE))
            .width(ui_px(OPEN_WITH_PICTURE))
            .height(ui_px(OPEN_WITH_PICTURE))
            .into_element()
    });
    let mut dialog = enz_task_dialog(state.title())
        .subtitle(state.subtitle())
        .width(OPEN_WITH_WIDTH);
    if let Some(picture) = picture {
        dialog = dialog.leading(picture);
    }
    dialog = match &state.command {
        Some(command) => dialog
            .content(
                enz_text_field(
                    crate::i18n::tr("Command"),
                    "gimp --new-instance",
                    command,
                    |command| Msg::SetOpenWithCommand(Some(command)),
                )
                .on_submit(Msg::ConfirmOpenWith)
                .id(iced::advanced::widget::Id::new(
                    crate::open_with::COMMAND_ID,
                ))
                .into_element(),
            )
            .action(
                dialog_action(
                    crate::i18n::tr("Choose an app"),
                    Msg::SetOpenWithCommand(None),
                )
                .kind(ButtonKind::Quiet)
                .leading(),
            ),
        None => dialog.content(open_with_apps(state, window)).action(
            dialog_action(
                // The longer label leaves no room for the other buttons.
                if window.width < ui_px(OPEN_WITH_WIDTH) {
                    crate::i18n::tr("Command…")
                } else {
                    crate::i18n::tr("Use a command…")
                },
                Msg::SetOpenWithCommand(Some(String::new())),
            )
            .kind(ButtonKind::Quiet)
            .leading(),
        ),
    };
    dialog
        .action(dialog_action(crate::i18n::tr("Cancel"), Msg::CloseOpenWith))
        .action(
            dialog_action(crate::i18n::tr("Open"), Msg::ConfirmOpenWith)
                .kind(ButtonKind::Accent)
                .enabled(state.can_open()),
        )
        .into_surface()
}

fn open_with_apps(state: &crate::open_with::OpenWithState, window: Size) -> Element<'_, Msg> {
    if let Some(failure) = &state.failure {
        return enzui_widgets::status_page::enz_status_page(crate::i18n::tr(
            "The installed apps couldn’t be read",
        ))
        .description(failure.clone())
        .icon("triangle-alert")
        .compact(true)
        .into_element();
    }
    let mut height = window.height - OPEN_WITH_SPACES - ui_px(OPEN_WITH_TEXT);
    if window.width < ui_px(OPEN_WITH_WIDTH) {
        height -= ui_px(OPEN_WITH_SECOND_LINE);
    }
    if window.width < ui_px(OPEN_WITH_BUTTONS) {
        height -= ui_px(OPEN_WITH_STACKED_BUTTONS);
    }
    let apps = enzui_widgets::app_chooser::enz_app_chooser(
        crate::open_with::CHOOSER_ID,
        &state.apps,
        Msg::OpenWithChooser,
    )
    .loading(state.loading)
    .max_height(height)
    .into_element();
    let divider = enzui_widgets::divider::enz_divider().into_element();
    if !state.can_remember() {
        return column![apps, Space::new().height(SpaceToken::Sm.px()), divider]
            .width(Length::Fill)
            .into();
    }
    let always = enz_checkbox(
        state.always,
        crate::i18n::format(
            "files-open-with-always",
            &[("kind", state.apps.kind().to_owned())],
        ),
        Msg::SetOpenWithAlways,
    )
    .wrap(true)
    .enabled(state.can_open())
    .into_element();
    column![
        apps,
        Space::new().height(SpaceToken::Sm.px()),
        divider,
        Space::new().height(SpaceToken::Md.px()),
        always,
    ]
    .width(Length::Fill)
    .into()
}

// The Attach network location dialog.
//
// The password uses [`enz_secure_field`](enzui_widgets::secure_field), labelled
// from the one requirement state. Discovered hosts render as rows that fill the
// form.
pub(crate) fn attach<'a>(
    theme: &EnzTheme,
    state: &'a crate::network::AttachState,
    window: Size,
) -> Element<'a, Msg> {
    use crate::network::{
        PROTOCOL_LABELS, USERNAME_FIELD_LABEL, protocol_from_index, protocol_index,
    };
    use enzui_widgets::secure_field::enz_secure_field;

    // The mount service asks for what a server needs as it connects.
    if let Some(target) = &state.service_target {
        return super::storage_dialogs::sign_in(theme, state, target, window);
    }
    if state.service {
        return super::storage_dialogs::connect_to_server(theme, state, window);
    }
    let sp = &theme.spacing;
    let radio_tokens = RadioTokens::from_palette(&theme.palette);

    let protocol = enz_radio_group(
        crate::i18n::tr("Protocol"),
        &PROTOCOL_LABELS,
        Some(protocol_index(state.protocol)),
        |i| Msg::SetAttachProtocol(protocol_from_index(i)),
    )
    .orientation(Orientation::Horizontal)
    .spacing(sp.sm())
    .tokens(radio_tokens)
    .option_id_prefix("files-app-attach-protocol")
    .into_element();

    let server = enz_preferences_row(crate::i18n::tr("Server"))
        .entry(&state.server, "fileserver.local", Msg::AttachServerChanged)
        .into_element();
    let share = enz_preferences_row(crate::i18n::tr("Share"))
        .entry(&state.share, "public", Msg::AttachShareChanged)
        .into_element();
    let domain = enz_preferences_row(crate::i18n::tr("Domain / workgroup (optional)"))
        .entry(&state.domain, "WORKGROUP", Msg::AttachDomainChanged)
        .into_element();
    // Optional: an empty username mounts anonymously.
    let username = enz_preferences_row(crate::i18n::tr(USERNAME_FIELD_LABEL))
        .entry(&state.username, "guest", Msg::AttachUsernameChanged)
        .into_element();

    // The plaintext is borrowed for one view pass; the allocation is wiped when
    // the last `SecretText` handle drops.
    let password = enz_secure_field(
        state.password.expose_secret(),
        Msg::AttachPasswordChanged,
        state.password_revealed,
        Msg::ToggleAttachPasswordRevealed,
    )
    .label(state.password_requirement.label())
    .placeholder("")
    .id_prefix("files-app-attach-password")
    .into_element();
    let remember = enz_checkbox(
        state.remember_password,
        crate::i18n::tr("Remember password in the keyring"),
        Msg::SetAttachRememberPassword,
    )
    .tokens(CheckboxTokens::from_palette(&theme.palette))
    .into_element();

    let discover_button: Element<'a, Msg> = row![
        Space::new().width(Length::Fill),
        enz_button(
            if state.backend == crate::network::BackendStatus::Working {
                crate::i18n::tr("Cancel scan")
            } else {
                crate::i18n::tr("Discover SMB")
            },
            if state.backend == crate::network::BackendStatus::Working {
                Msg::CancelNetworkOperation
            } else {
                Msg::DiscoverSmb
            },
        )
        .kind(ButtonKind::Quiet)
        .into_element(),
    ]
    .mirrored(crate::i18n::rtl())
    .into();
    let mut discovery = column![
        enz_section_header(crate::i18n::tr("Discover")).into_element(),
        discover_button,
    ]
    .spacing(sp.xs())
    .width(Length::Fill);
    for (i, sh) in state.discovered.iter().enumerate() {
        discovery = discovery.push(
            enz_preferences_row(&sh.host)
                .subtitle(&sh.share)
                .action(crate::i18n::tr("Use"), Msg::AdoptDiscovered(i))
                .into_element(),
        );
    }
    if let Some(msg) = state.discovery.message_for(&state.context.trust) {
        let tone = if state.discovery.is_failure() && !state.context.trust.discovery_blocked() {
            TextTone::Danger
        } else {
            TextTone::Muted
        };
        discovery = discovery.push(
            enz_text(msg)
                .size(TextSize::Caption)
                .tone(tone)
                .into_element(),
        );
    }

    let backend = enz_text(state.backend.status_line())
        .size(TextSize::Caption)
        .tone(TextTone::Muted)
        .into_element();

    let body: Element<'a, Msg> = column![
        protocol,
        server,
        share,
        domain,
        username,
        password,
        remember,
        Element::from(discovery),
        backend,
    ]
    .spacing(sp.md())
    .width(Length::Fill)
    .into();

    present(
        theme,
        crate::i18n::tr("Attach network location"),
        body,
        vec![
            Action::new(
                crate::i18n::tr("Cancel"),
                ButtonKind::Quiet,
                Msg::CloseAttach,
            ),
            Action::new(
                crate::i18n::tr("Attach"),
                ButtonKind::Accent,
                Msg::ConfirmAttach,
            ),
        ],
        window,
    )
}

// The Add-download dialog for an HTTP(S) URL or magnet link.
//
// The reducer re-checks the URI and, for torrents, the backend before opening the
// SaveFile portal; queue admission waits for its grant.
pub(crate) fn add_download<'a>(
    theme: &EnzTheme,
    state: &'a crate::downloads::AddDownloadState,
    torrent_backend: crate::downloads::Aria2Status,
    window: Size,
) -> Element<'a, Msg> {
    use crate::downloads::{
        ADD_DOWNLOAD_HINT, ADD_DOWNLOAD_LABEL, ADD_DOWNLOAD_PLACEHOLDER, ENQUEUE_LABEL,
    };

    let sp = &theme.spacing;

    let hint = enz_text(crate::i18n::tr(ADD_DOWNLOAD_HINT))
        .size(TextSize::Caption)
        .tone(TextTone::Muted)
        .into_element();

    let mut entry = enz_text_field(
        crate::i18n::tr("URL or magnet link"),
        ADD_DOWNLOAD_PLACEHOLDER,
        &state.url,
        Msg::AddDownloadUrlChanged,
    )
    .input_purpose(iced::advanced::input_method::Purpose::Url)
    .size(TextFieldSize::Md);
    if !state.url.trim().is_empty() && !crate::downloads::is_enqueueable(&state.url) {
        entry = entry.error(crate::i18n::tr(
            "Enter an HTTP or HTTPS URL, or a magnet link.",
        ));
    }
    let entry = entry.into_element();

    let mut speed_error = state.speed_limit().err();
    let mut speed_limit = enz_text_field(
        crate::i18n::tr("Speed limit (KiB/s; 0 = unlimited)"),
        "0",
        &state.speed_limit_kib,
        Msg::AddDownloadLimitChanged,
    )
    .input_purpose(iced::advanced::input_method::Purpose::Digits)
    .size(TextFieldSize::Md);
    if state.advanced_open
        && let Some(error) = speed_error.take()
    {
        speed_limit = speed_limit.error(error);
    }
    let speed_limit = speed_limit.into_element();
    let destination = enz_text(crate::i18n::format(
        "files-destination-change-in-the-system-save-d54b1a5b",
        &[("arg0", (state.destination_hint.display()).to_string())],
    ))
    .size(TextSize::Caption)
    .tone(TextTone::Muted)
    .into_element();
    let advanced_content = column![speed_limit, destination]
        .spacing(sp.sm())
        .width(Length::Fill);
    let advanced_body: Element<'a, Msg> = advanced_content.into();
    let advanced = enz_expander(crate::i18n::tr("Advanced"), state.advanced_open, |_| {
        Msg::ToggleDownloadAdvanced
    })
    .content(advanced_body)
    .into_element();

    let mut content = column![hint, entry, advanced]
        .spacing(sp.md())
        .width(Length::Fill);
    if let Some(error) = state.error.as_ref().or(speed_error.as_ref()) {
        content = content.push(
            enz_text(error.clone())
                .size(TextSize::Caption)
                .tone(TextTone::Danger),
        );
    } else if state.is_media_site() {
        // Said as soon as such a link is typed, since adding it stays disabled.
        content = content.push(
            enz_text(crate::i18n::tr(crate::downloads::MEDIA_SITE_UNSUPPORTED))
                .size(TextSize::Caption)
                .tone(TextTone::Warning),
        );
    }
    let body: Element<'a, Msg> = content.into();

    present(
        theme,
        crate::i18n::tr(ADD_DOWNLOAD_LABEL),
        body,
        vec![
            Action::new(
                crate::i18n::tr("Cancel"),
                ButtonKind::Quiet,
                Msg::CloseAddDownload,
            ),
            // Disabled until the entry is acceptable.
            Action::new(
                crate::i18n::tr(ENQUEUE_LABEL),
                ButtonKind::Accent,
                Msg::EnqueueDownload,
            )
            .enabled(state.can_enqueue(torrent_backend)),
        ],
        window,
    )
}

// The Select items matching glob dialog (Ctrl+S).
//
// `Msg::SelectMatchingSubmit` replaces the selection with every visible entry
// matching the pattern.
pub(crate) fn select_matching<'a>(
    theme: &EnzTheme,
    model: &'a Model,
    window: Size,
) -> Element<'a, Msg> {
    use crate::view::shell::{
        SELECT_MATCHING_HINT, SELECT_MATCHING_PLACEHOLDER, SELECT_MATCHING_TITLE,
    };

    let sp = &theme.spacing;

    let hint = enz_text(crate::i18n::tr(SELECT_MATCHING_HINT))
        .size(TextSize::Caption)
        .tone(TextTone::Muted)
        .into_element();

    let entry = enz_preferences_row(crate::i18n::tr("Pattern"))
        .entry(
            &model.select_matching_draft,
            SELECT_MATCHING_PLACEHOLDER,
            Msg::SelectMatchingDraftChanged,
        )
        .into_element();

    let body: Element<'a, Msg> = column![hint, entry]
        .spacing(sp.md())
        .width(Length::Fill)
        .into();

    present(
        theme,
        crate::i18n::tr(SELECT_MATCHING_TITLE),
        body,
        vec![
            Action::new(
                crate::i18n::tr("Cancel"),
                ButtonKind::Quiet,
                Msg::CloseSelectMatching,
            ),
            Action::new(
                crate::i18n::tr("Select"),
                ButtonKind::Accent,
                Msg::SelectMatchingSubmit,
            ),
        ],
        window,
    )
}

pub(crate) const FOLDER_COLOR_TITLE: &str = "Folder Color";

// The colour chooser for the folder at `path`. A swatch applies at once;
// *Default* clears the tag.
pub(crate) fn folder_color<'a>(
    theme: &EnzTheme,
    model: &'a Model,
    path: &'a std::path::Path,
    window: Size,
) -> Element<'a, Msg> {
    use enzui_widgets::workspace_accent_chooser::enz_workspace_accent_chooser;
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let palette = enzui_theme::WorkspaceAccentPalette::for_mode(&theme.palette);
    let target = path.to_path_buf();
    let chooser: Element<'a, Msg> =
        enz_workspace_accent_chooser(palette, model.folder_color(path), move |key| {
            Msg::SetFolderColor(target.clone(), key)
        })
        .aria_label(crate::i18n::tr(FOLDER_COLOR_TITLE))
        .into();
    let hint = enz_text(crate::i18n::format(
        "files-choose-how-name-is-marked-in-2e2ed08b",
        &[("name", (name))],
    ))
    .size(TextSize::Caption)
    .tone(TextTone::Muted)
    .into_element();
    let body: Element<'a, Msg> = column![hint, chooser]
        .spacing(theme.spacing.md())
        .width(Length::Fill)
        .into();
    present(
        theme,
        crate::i18n::tr(FOLDER_COLOR_TITLE),
        body,
        vec![Action::new(
            crate::i18n::tr("Done"),
            ButtonKind::Accent,
            Msg::CloseFolderColor,
        )],
        window,
    )
}

pub(crate) const ALL_ACTIVITY_TITLE: &str = "All activity";

pub(crate) const ALL_ACTIVITY_LIST_LABEL: &str = "All activity operations";

// The accessible-name prefix of one all-activity row.
//
// Distinct from [`enzui_widgets::activity_surface::ROW_LABEL_PREFIX`], so
// gates can tell the bounded surface from this exhaustive list.

pub(crate) const ALL_ACTIVITY_EMPTY: &str = "Nothing is running.";

// One all-activity row, read out of the centre before the dialog is built.
struct AllActivityRow {
    key: enzui_core::operation_activity::ActivityKey,
    label: String,
    detail: Option<String>,
    phase: enzui_core::operation_activity::ActivityPhase,
    announcement: String,
    fraction: Option<f32>,
    controls: Vec<enzui_core::operation_activity::ActivityControl>,
}

// Every row the activity centre holds, in the surface's attention order.
//
// The `+N more` destination when the hidden rows span providers. Order and prose
// come from `ActivityCenter::view` and `Activity::announcement`.
pub(crate) fn all_activity<'a>(
    theme: &EnzTheme,
    center: &enzui_core::operation_activity::ActivityCenter,
    window: Size,
) -> Element<'a, Msg> {
    use enzui_core::operation_activity::ActivityControl;
    use enzui_core::semantics::{Role, Semantics};
    use enzui_widgets::activity_surface::{outcome_icon, phase_tone};
    use enzui_widgets::gauge::Sampled;
    use enzui_widgets::progress_bar::enz_progress_bar_sampled;
    use enzui_widgets::semantics_container::SemanticsContainer;

    let sp = &theme.spacing;

    // Owned prose, so the unbudgeted clone drops before the `'a` element is built.
    let expanded = center.clone().with_row_budget(usize::MAX);
    let read: Vec<AllActivityRow> = {
        let view = expanded.view();
        debug_assert_eq!(view.overflow, 0, "the all-activity list withholds nothing");
        view.rows
            .iter()
            .map(|row| AllActivityRow {
                key: row.key,
                label: enzui_widgets::activity_surface::row_title(row),
                detail: row.detail.clone(),
                phase: row.phase,
                announcement: row.announcement(),
                fraction: row.progress.fraction(),
                controls: row.controls.clone(),
            })
            .collect()
    };

    let body: Element<'a, Msg> = if read.is_empty() {
        enz_text(crate::i18n::tr(ALL_ACTIVITY_EMPTY))
            .size(TextSize::Body)
            .tone(TextTone::Muted)
            .into_element()
    } else {
        let mut list = column![].spacing(sp.md()).width(Length::Fill);
        for row in read {
            let AllActivityRow {
                key,
                label,
                detail,
                phase,
                announcement,
                fraction,
                mut controls,
            } = row;
            // A settled row reads as its outcome, as in the shared activity
            // surface, so a cancelled copy does not look paused or failed.
            let lines = if let Some((icon, tone)) = outcome_icon(phase) {
                column![
                    iced::widget::row![
                        enzui_widgets::icon::enz_icon(icon)
                            .size(theme.sizing.icon_sm)
                            .tint_theme_tone(tone)
                            .into_element(),
                        enz_text(label.clone()).size(TextSize::Body)
                    ]
                    .mirrored(crate::i18n::rtl())
                    .spacing(sp.sm())
                    .align_y(iced::Alignment::Center)
                ]
                .width(Length::Fill)
            } else {
                let mut lines = column![enz_text(label.clone()).size(TextSize::Body)]
                    .spacing(sp.xs())
                    .width(Length::Fill);
                if let Some(detail) = detail {
                    lines = lines.push(
                        enz_text(detail)
                            .size(TextSize::Caption)
                            .tone(TextTone::Muted),
                    );
                }
                let sample: Sampled<f32> = fraction.into();
                lines = lines.push(enz_progress_bar_sampled(sample).tone(phase_tone(phase)));
                if key.provider == crate::activity::FILES
                    && controls.contains(&ActivityControl::Retry)
                {
                    let mut actions =
                        enzui_widgets::flow::enz_flow().gap(enzui_theme::SpaceToken::Sm);
                    for control in controls.drain(..) {
                        let label = if control == ActivityControl::Retry {
                            crate::i18n::tr("Try Again").to_owned()
                        } else {
                            control.label()
                        };
                        actions =
                            actions.push(enz_button(label, Msg::ActivityControl(key, control)));
                    }
                    lines = lines.push(actions);
                }
                lines
            };
            // The row's own controls, as quiet icon buttons beside it: the
            // sidebar status is only a summary, so this is where an operation
            // is paused, resumed, retried or cancelled.
            let mut buttons = iced::widget::row![]
                .spacing(sp.xs())
                .align_y(iced::Alignment::Center);
            for control in controls {
                let icon = match control {
                    ActivityControl::Pause => "pause",
                    ActivityControl::Resume => "play",
                    // Distinct from the dialog's own close button.
                    ActivityControl::Cancel => "circle-x",
                    ActivityControl::Retry => "rotate-cw",
                    ActivityControl::Resolve => "circle-question-mark",
                    ActivityControl::OpenPanel => "arrow-up-right",
                };
                buttons = buttons.push(
                    enzui_widgets::toolbar_icon::enz_toolbar_icon(
                        icon,
                        Msg::ActivityControl(key, control),
                    )
                    .aria_label(control.label())
                    .tooltip(crate::view::hint(icon, &control.label())),
                );
            }
            let content = iced::widget::row![lines, buttons]
                .mirrored(crate::i18n::rtl())
                .spacing(sp.md())
                .align_y(iced::Alignment::Center)
                .width(Length::Fill);
            list = list.push(SemanticsContainer::new(
                content,
                Semantics::new(Role::ListItem)
                    .label(crate::i18n::format(
                        "files-all-activity-row",
                        &[("activity", label)],
                    ))
                    .description(announcement),
            ));
        }
        SemanticsContainer::new(
            list,
            Semantics::new(Role::Group).label(crate::i18n::tr(ALL_ACTIVITY_LIST_LABEL)),
        )
        .into()
    };

    present(
        theme,
        crate::i18n::tr(ALL_ACTIVITY_TITLE),
        body,
        vec![Action::new(
            crate::i18n::tr("Close"),
            ButtonKind::Quiet,
            Msg::CloseAllActivity,
        )],
        window,
    )
}
