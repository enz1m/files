// Calm server-share protection header strip, Details pane section, and
// Properties dialog section for paired enzimOS Server shares.

use crate::message::Msg;
use crate::model::Model;
use crate::server_link::{
    self, ServerSnapshot, ShareAccessState, ShareHealth, ShareProtection, ShareProtectionLevel,
};
use enzui_theme::EnzTheme;
use enzui_widgets::badge::{BadgeTone, enz_badge};
use enzui_widgets::divider::enz_divider;
use enzui_widgets::enz_text::{TextSize, TextTone, enz_text};
use enzui_widgets::icon::{IconTone, enz_icon};
use enzui_widgets::labeled_content::enz_labeled_content;
use enzui_widgets::preferences_group::enz_preferences_group;
use enzui_widgets::tooltip::enz_tooltip;
use iced::widget::{Space, column, container, row};
use iced::{Alignment, Border, Element, Length, Padding};

const STRIP_HEIGHT: f32 = 34.0;
const GLYPH: f32 = 14.0;

fn badge_tone(share: &ShareProtection) -> BadgeTone {
    match share.health {
        ShareHealth::Offline | ShareHealth::Degraded | ShareHealth::Rebuilding => {
            BadgeTone::Warning
        }
        ShareHealth::Healthy => match share.level {
            ShareProtectionLevel::SuperSafe | ShareProtectionLevel::Protected => {
                BadgeTone::Success
            }
            ShareProtectionLevel::Unprotected => BadgeTone::Warning,
            ShareProtectionLevel::Unknown => BadgeTone::Default,
        },
    }
}

pub(crate) fn icon_tone(share: &ShareProtection) -> IconTone {
    match share.health {
        ShareHealth::Offline => IconTone::Danger,
        ShareHealth::Degraded | ShareHealth::Rebuilding => IconTone::Warning,
        ShareHealth::Healthy => match share.level {
            ShareProtectionLevel::SuperSafe | ShareProtectionLevel::Protected => IconTone::Success,
            ShareProtectionLevel::Unprotected => IconTone::Warning,
            ShareProtectionLevel::Unknown => IconTone::Muted,
        },
    }
}

/// Compact folder header strip shown above the file list when browsing a
/// mounted enzimOS Server share whose protection state is known.
pub(crate) fn header_strip<'a>(
    model: &'a Model,
    theme: &'a EnzTheme,
    content_width: f32,
) -> Option<Element<'a, Msg>> {
    let (server, share) =
        server_link::for_path(&model.server_shares, &model.storage_locations, &model.cwd)?;
    let sp = &theme.spacing;
    let tip = server_link::tooltip_text(server, share);

    let protection = enz_tooltip(
        row![
            enz_icon(server_link::protection_icon(share))
                .size(GLYPH)
                .tint_theme_tone(icon_tone(share))
                .into_element(),
            enz_badge(&server_link::protection_label(share))
                .tone(badge_tone(share))
                .into_element(),
        ]
        .mirrored(crate::i18n::rtl())
        .spacing(sp.xs())
        .align_y(Alignment::Center)
        .into(),
        tip.clone(),
        iced::widget::tooltip::Position::Bottom,
    );

    let wide = content_width >= 760.0;
    let medium = content_width >= 520.0;

    let mut line = row![protection]
        .mirrored(crate::i18n::rtl())
        .spacing(sp.sm())
        .align_y(Alignment::Center);

    if !server.online {
        line = line.push(
            enz_badge(crate::i18n::tr("Offline (cached)"))
                .tone(BadgeTone::Default)
                .into_element(),
        );
    }

    if let Some(warning) = server_link::health_warning(share) {
        line = line.push(enz_badge(&warning).tone(BadgeTone::Warning).into_element());
    }

    match share.access {
        ShareAccessState::Editable => {}
        ShareAccessState::ReadOnly => {
            line = line.push(
                enz_badge(&server_link::access_label(share))
                    .tone(BadgeTone::Default)
                    .into_element(),
            );
        }
        ShareAccessState::ReadOnlyRenewalRequired => {
            let reason_tip = server_link::renewal_detail(share.renewal_reason.as_deref())
                .unwrap_or_else(|| crate::i18n::tr("Read-only until the owner renews access"));
            let label = if wide {
                server_link::access_label(share)
            } else {
                crate::i18n::tr("Renew access").to_owned()
            };
            line = line.push(enz_tooltip(
                enz_badge(&label)
                    .tone(BadgeTone::Warning)
                    .into_element(),
                reason_tip.to_owned(),
                iced::widget::tooltip::Position::Bottom,
            ));
        }
    }

    // Secondary status items yield calmly at narrow widths; full details stay
    // in the tooltip, Details pane, and Properties dialog.
    if wide {
        if let Some(snaps) = server_link::snapshots_badge(share) {
            line = line.push(
                row![
                    enz_icon("history")
                        .size(GLYPH)
                        .tint_theme_tone(IconTone::Muted)
                        .into_element(),
                    enz_text(snaps)
                        .size(TextSize::Caption)
                        .tone(TextTone::Muted)
                        .single_line_elided()
                        .into_element(),
                ]
                .mirrored(crate::i18n::rtl())
                .spacing(sp.space1)
                .align_y(Alignment::Center),
            );
        }
        line = line.push(
            enz_text(server_link::backup_label(share))
                .size(TextSize::Caption)
                .tone(if share.last_backup_at.is_some() {
                    TextTone::Muted
                } else {
                    TextTone::Warning
                })
                .single_line_elided()
                .into_element(),
        );
    }

    line = line.push(Space::new().width(Length::Fill));

    if wide && share.encrypted {
        line = line.push(enz_tooltip(
            row![
                enz_icon("lock")
                    .size(GLYPH)
                    .tint_theme_tone(IconTone::Muted)
                    .into_element(),
                enz_text(server_link::encryption_label(share))
                    .size(TextSize::Caption)
                    .tone(TextTone::Muted)
                    .into_element(),
            ]
            .mirrored(crate::i18n::rtl())
            .spacing(sp.space1)
            .align_y(Alignment::Center)
            .into(),
            crate::i18n::tr("Encrypted").to_owned(),
            iced::widget::tooltip::Position::Bottom,
        ));
    }

    if medium && let Some(space) = server_link::free_space_short(share) {
        line = line.push(
            enz_text(space)
                .size(TextSize::Caption)
                .tone(TextTone::Muted)
                .into_element(),
        );
    }

    let palette = theme.palette.clone();
    let bar = container(line)
        .height(Length::Fixed(STRIP_HEIGHT))
        .width(Length::Fill)
        .padding(Padding::from([0.0, sp.md()]))
        .align_y(Alignment::Center)
        .style(move |_| container::Style {
            background: Some(palette.surface_alt.into()),
            border: Border::default(),
            ..container::Style::default()
        });

    Some(
        column![bar, enz_divider().into_element()]
            .width(Length::Fill)
            .into(),
    )
}

/// Labeled rows for the Details inspector pane (used both when nothing is
/// selected inside a server share and below an item's own metadata).
pub(crate) fn details_section<'a>(
    server: &'a ServerSnapshot,
    share: &'a ShareProtection,
    theme: &'a EnzTheme,
) -> Element<'a, Msg> {
    let sp = &theme.spacing;
    let field = |label: &'static str, value: String| -> Element<'a, Msg> {
        enz_labeled_content(label)
            .value(value)
            .typography(theme.typography)
            .sizing(theme.sizing)
            .into()
    };

    let heading = row![
        enz_icon(server_link::protection_icon(share))
            .size(theme.sizing.icon_sm)
            .tint_theme_tone(icon_tone(share))
            .into_element(),
        enz_text(crate::i18n::tr("Server protection"))
            .size(TextSize::Body)
            .weight_rung(enzui_theme::WeightRung::Medium)
            .into_element(),
    ]
    .mirrored(crate::i18n::rtl())
    .spacing(sp.xs())
    .align_y(Alignment::Center);

    let mut rows: Vec<Element<'a, Msg>> = vec![
        heading.into(),
        field(
            crate::i18n::tr("Protection"),
            server_link::protection_label(share),
        ),
        field(
            crate::i18n::tr("Pool status"),
            if server.online {
                server_link::health_label(share)
            } else {
                crate::i18n::tr("Server offline (cached status)").to_owned()
            },
        ),
        field(crate::i18n::tr("Access"), server_link::access_label(share)),
    ];
    if let Some(reason) = server_link::renewal_detail(share.renewal_reason.as_deref()) {
        rows.push(field(crate::i18n::tr("Reason"), reason.to_owned()));
    }
    rows.push(field(
        crate::i18n::tr("Previous versions"),
        server_link::snapshots_label(share),
    ));
    rows.push(field(
        crate::i18n::tr("Backups"),
        server_link::backup_label(share),
    ));
    if let Some(space) = server_link::free_space_detailed(share) {
        rows.push(field(crate::i18n::tr("Free space"), space));
    }
    rows.push(field(
        crate::i18n::tr("Encryption"),
        server_link::encryption_label(share).to_owned(),
    ));

    column(rows).spacing(sp.xs()).width(Length::Fill).into()
}

/// Preferences group shown inside the Properties dialog for items on a paired
/// enzimOS Server share.
pub(crate) fn properties_group<'a>(
    server: &'a ServerSnapshot,
    share: &'a ShareProtection,
    theme: &'a EnzTheme,
) -> Element<'a, Msg> {
    let sp = &theme.spacing;
    let row_of = |label: &'static str, value: String| -> Element<'a, Msg> {
        enz_labeled_content(label).value(value).into_element()
    };
    let mut rows: Vec<Element<'a, Msg>> = vec![
        row_of(
            crate::i18n::tr("Protection"),
            server_link::protection_label(share),
        ),
        row_of(
            crate::i18n::tr("Pool status"),
            if server.online {
                server_link::health_label(share)
            } else {
                crate::i18n::tr("Server offline (cached status)").to_owned()
            },
        ),
        row_of(crate::i18n::tr("Access"), server_link::access_label(share)),
    ];
    if let Some(reason) = server_link::renewal_detail(share.renewal_reason.as_deref()) {
        rows.push(row_of(crate::i18n::tr("Reason"), reason.to_owned()));
    }
    rows.push(row_of(
        crate::i18n::tr("Previous versions"),
        server_link::snapshots_label(share),
    ));
    rows.push(row_of(
        crate::i18n::tr("Backups"),
        server_link::backup_label(share),
    ));
    if let Some(space) = server_link::free_space_detailed(share) {
        rows.push(row_of(crate::i18n::tr("Free space"), space));
    }
    rows.push(row_of(
        crate::i18n::tr("Encryption"),
        server_link::encryption_label(share).to_owned(),
    ));
    if let Some(pool_name) = &share.pool_name {
        rows.push(row_of(
            crate::i18n::tr("Pool"),
            format!("{pool_name} ({})", server.name),
        ));
    }

    enz_preferences_group(column(rows).spacing(sp.sm()).width(Length::Fill))
        .title(crate::i18n::tr("Server protection"))
        .into_element()
}
