// Search filters, preview rows, and bulk rename.

use super::*;
use iced::widget::column;

// The search type-facet options in display order; the radio selects by index
// and `filter_type_index` is the inverse.
pub(crate) const FILTER_TYPES: [SearchFilterType; 6] = [
    SearchFilterType::Any,
    SearchFilterType::Folder,
    SearchFilterType::Image,
    SearchFilterType::Document,
    SearchFilterType::Audio,
    SearchFilterType::Video,
];

pub(crate) const FILTER_DATES: [SearchFilterDate; 4] = [
    SearchFilterDate::Any,
    SearchFilterDate::Today,
    SearchFilterDate::Week,
    SearchFilterDate::Month,
];

// The index of `facet` in [`FILTER_TYPES`].
pub(crate) fn filter_type_index(facet: SearchFilterType) -> usize {
    FILTER_TYPES.iter().position(|f| *f == facet).unwrap_or(0)
}

// The index of `facet` in [`FILTER_DATES`].
pub(crate) fn filter_date_index(facet: SearchFilterDate) -> usize {
    FILTER_DATES.iter().position(|f| *f == facet).unwrap_or(0)
}

// The search field's Filters surface: type facet, date facet and recursive
// scope. The framework widget owns placement, focus order and dismissal.
// The narrowest a facet's name column gets before its choices stack below.
const FACET_LABEL_MIN_WIDTH: f32 = 120.0;

pub(crate) fn search_filters_surface<'a>(
    theme: &'a EnzTheme,
    model: &'a Model,
) -> Element<'a, Msg> {
    use enzui_widgets::preferences_row::enz_preferences_row;
    let sp = &theme.spacing;
    let radio_tokens = RadioTokens::from_palette(&theme.palette);

    // Each facet is a settings row: its name at the leading edge, its
    // choices in one line at the trailing edge, as in the platform search
    // and settings panels. A narrow field stacks the choices under the name.
    let choices = |title: &'static str,
                   group: &'static str,
                   selected: usize,
                   on_select: fn(usize) -> Msg,
                   prefix: &'static str|
     -> Element<'a, Msg> {
        enz_preferences_row(crate::i18n::tr(title))
            // A short name needs little room; the choices take the rest
            // and stack under it only when the field is truly narrow.
            .label_min_width(FACET_LABEL_MIN_WIDTH)
            .control(
                enz_radio_group(
                    crate::i18n::tr(title),
                    crate::i18n::radio_labels(group),
                    Some(selected),
                    on_select,
                )
                // The row paints the name; the group keeps it for AT.
                .label_visible(false)
                .orientation(Orientation::Horizontal)
                .spacing(sp.md())
                .tokens(radio_tokens)
                .option_id_prefix(prefix)
                .into_element(),
            )
            .into_element()
    };
    let type_row = choices(
        "File type",
        "type",
        filter_type_index(model.search_filter_type),
        |i| {
            Msg::SetFilterType(
                FILTER_TYPES
                    .get(i)
                    .copied()
                    .unwrap_or(SearchFilterType::Any),
            )
        },
        "files-app-filters-type",
    );
    let date_row = choices(
        "Date modified",
        "date",
        filter_date_index(model.search_filter_date),
        |i| {
            Msg::SetFilterDate(
                FILTER_DATES
                    .get(i)
                    .copied()
                    .unwrap_or(SearchFilterDate::Any),
            )
        },
        "files-app-filters-date",
    );
    let scope = enz_preferences_row(crate::i18n::tr("Search subfolders"))
        .subtitle(crate::i18n::tr(
            "Include every folder below the current location.",
        ))
        .id_prefix("files-app-search-subfolders")
        .switch(
            model.search_scope == crate::model::SearchScope::Everywhere,
            Msg::SetSearchScope,
        )
        .into_element();

    column![scope, type_row, date_row]
        .width(Length::Fill)
        .into()
}

const RENAME_WIDTH: f32 = 560.0;

pub(crate) fn rename_one_id() -> iced::advanced::widget::Id {
    iced::advanced::widget::Id::new("files-app-rename-one")
}

// Old name, arrow and new name on one line, with a mark on a name that can't be
// used.
fn rename_row<'a>(row: &crate::bulk_rename::RenameRow, height: f32) -> Element<'a, Msg> {
    let blocked = row.status.blocks();
    let mut new = row![
        enz_text(row.new_name.clone())
            .ellipsis(iced::widget::text::Ellipsis::Middle)
            .weight(if row.status.will_rename() {
                iced::font::Weight::Medium
            } else {
                iced::font::Weight::Normal
            })
            .tone(if blocked {
                TextTone::Danger
            } else if row.status.will_rename() {
                TextTone::Default
            } else {
                TextTone::Muted
            })
            .full_width()
            .into_element()
    ]
    .spacing(SpaceToken::Sm.px())
    .align_y(Alignment::Center)
    .width(Length::FillPortion(1));
    if let Some(mark) = row.status.mark() {
        new = new.push(
            enz_badge(mark)
                .tone(if blocked {
                    BadgeTone::Error
                } else {
                    BadgeTone::Default
                })
                .into_element(),
        );
    }
    row![
        crate::icon::line_file_icon(&row.original_name, row.is_dir),
        enz_text(row.original_name.clone())
            .ellipsis(iced::widget::text::Ellipsis::Middle)
            .tone(TextTone::Muted)
            .width(Length::FillPortion(1))
            .into_element(),
        enz_icon("arrow-right")
            .size(14.0)
            .tint_theme_tone(IconTone::Muted)
            .into_element(),
        new,
    ]
    .spacing(SpaceToken::Md.px())
    .align_y(Alignment::Center)
    .height(height)
    .padding(iced::Padding::ZERO.horizontal(SpaceToken::Md.px()))
    .into()
}

// The options of the piece that is pressed in.
fn piece_options<'a>(
    state: &'a crate::bulk_rename::BulkRename,
    piece: crate::bulk_rename::Piece,
    narrow: bool,
) -> Element<'a, Msg> {
    use crate::bulk_rename::{DateStyle, MAX_DIGITS, MAX_START, MAX_STEP, Piece, PieceOption};

    let gap = SpaceToken::Md.px();
    let options: Element<'a, Msg> = match piece {
        Piece::OldName => {
            let find = enz_text_field(
                crate::i18n::tr("Replace"),
                crate::i18n::tr("Text in the old name"),
                &state.find,
                |text| Msg::BulkRenameOption(PieceOption::Find(text)),
            )
            .id(iced::advanced::widget::Id::new(
                "files-app-bulk-rename-find",
            ))
            .on_submit(Msg::ApplyBulkRename)
            .into_element();
            let replace = enz_text_field(
                crate::i18n::tr("With"),
                crate::i18n::tr("Nothing"),
                &state.replace,
                |text| Msg::BulkRenameOption(PieceOption::Replace(text)),
            )
            .id(iced::advanced::widget::Id::new(
                "files-app-bulk-rename-replace",
            ))
            .on_submit(Msg::ApplyBulkRename)
            .into_element();
            let fields: Element<'a, Msg> = if narrow {
                column![find, replace].spacing(gap).into()
            } else {
                row![find, replace].spacing(gap).into()
            };
            column![
                fields,
                enz_checkbox(
                    state.with_ending,
                    crate::i18n::tr("Also replace in the file ending"),
                    |on| Msg::BulkRenameOption(PieceOption::WithEnding(on)),
                )
                .into_element(),
            ]
            .spacing(gap)
            .into()
        }
        Piece::Number => {
            let number = |label: &'static str,
                          id: &'static str,
                          value: u32,
                          (min, max): (u32, u32),
                          option: fn(u32) -> PieceOption| {
                enz_stepper_u32(value, move |value| Msg::BulkRenameOption(option(value)))
                    .label(label)
                    .min(min)
                    .max(max)
                    .editable(true)
                    .id_prefix(id)
                    .into_element()
            };
            enz_flow()
                .wrap(true)
                .gap(SpaceToken::Lg)
                .cross_gap(SpaceToken::Md)
                .push(number(
                    crate::i18n::tr("Start at"),
                    "files-app-bulk-rename-start",
                    state.start,
                    (0, MAX_START),
                    PieceOption::Start,
                ))
                .push(number(
                    crate::i18n::tr("Count by"),
                    "files-app-bulk-rename-step",
                    state.step,
                    (1, MAX_STEP),
                    PieceOption::Step,
                ))
                .push(number(
                    crate::i18n::tr("Digits"),
                    "files-app-bulk-rename-digits",
                    state.digits,
                    (1, MAX_DIGITS),
                    PieceOption::Digits,
                ))
                .into()
        }
        Piece::Date => {
            let sample = state.sample_date();
            let style = enz_combo_box(
                crate::i18n::tr("Date format"),
                DateStyle::ALL.map(|style| style.write(sample)).to_vec(),
                Some(state.date_style.write(sample)),
                |_| Msg::BulkRenameOption(PieceOption::Date(DateStyle::YearMonthDay)),
            )
            .on_select_index(|index| {
                Msg::BulkRenameOption(PieceOption::Date(DateStyle::ALL[index]))
            })
            .id_prefix("files-app-bulk-rename-date")
            .width(enzui_theme::text_scale::ui_px(200.0));
            column![
                style,
                enz_text(crate::i18n::tr("The day each file was last changed."))
                    .size(TextSize::Callout)
                    .tone(TextTone::Muted)
                    .into_element(),
            ]
            .spacing(SpaceToken::Sm.px())
            .into()
        }
    };
    enz_surface(options)
        .tone(SurfaceTone::SurfaceAlt)
        .padding(SpaceToken::Lg.px())
        .width(Length::Fill)
        .into_element()
}

// Renames the selected items by building one name out of text and pieces.
//
// The list renders `BulkRename::plan()`, the same plan the reducer applies.
pub(crate) fn bulk_rename<'a>(
    state: &'a crate::bulk_rename::BulkRename,
    busy: bool,
    window: Size,
) -> Element<'a, Msg> {
    use crate::bulk_rename::{NAME_FIELD, Piece};

    let cancel = dialog_action(crate::i18n::tr("Cancel"), Msg::CancelBulkRename).enabled(!busy);
    let rename = |label: String| {
        dialog_action(label, Msg::ApplyBulkRename)
            .kind(ButtonKind::Accent)
            .enabled(state.can_apply() && !busy)
    };
    let plan = state.plan();

    if state.is_single() {
        let mut field = enz_text_field(
            crate::i18n::tr("New name"),
            "",
            &state.direct,
            Msg::BulkRenameDirectChanged,
        )
        .id(rename_one_id())
        .on_submit(Msg::ApplyBulkRename);
        let problem = plan
            .rows
            .first()
            .filter(|row| row.status.blocks())
            .and_then(|row| row.status.notice());
        if let Some(problem) = problem {
            field = field.error(problem);
        }
        return enz_task_dialog(state.title())
            .content(field.into_element())
            .action(cancel)
            .action(rename(crate::i18n::tr("Rename").to_owned()))
            .into_surface();
    }

    let narrow = window.width < enzui_theme::text_scale::ui_px(RENAME_WIDTH);
    let pressed = state
        .open
        .and_then(|open| state.name.tokens().iter().position(|piece| *piece == open));
    let name = enz_token_field(
        NAME_FIELD,
        &state.name,
        |piece: &Piece| (piece.label().to_owned(), piece.icon()),
        Msg::BulkRenameName,
    )
    .label(crate::i18n::tr("New name"))
    .placeholder(crate::i18n::tr("New name"))
    .suffix(plan.ending.clone())
    .pressed(pressed)
    .on_submit(Msg::ApplyBulkRename)
    .into_element();
    let mut add = enz_flow()
        .wrap(true)
        .gap(SpaceToken::Sm)
        .cross_gap(SpaceToken::Sm)
        .align_items(Alignment::Center)
        .push(
            enz_text(crate::i18n::tr("Add to the name"))
                .size(TextSize::Callout)
                .tone(TextTone::Muted)
                .into_element(),
        );
    for piece in Piece::ALL {
        add = add.push(
            enz_button(piece.label(), Msg::BulkRenameAdd(piece))
                .kind(ButtonKind::Secondary)
                .size(enzui_widgets::button::ButtonSize::Sm)
                .icon(piece.icon())
                .enabled(!state.uses(piece))
                .into_element(),
        );
    }

    let row_height = crate::bulk_rename::row_height();
    let list = enz_virtual_list(plan, row_height, move |index, ()| {
        match plan.rows.get(index as usize) {
            Some(row) => rename_row(row, row_height),
            None => Space::new().into(),
        }
    })
    .viewport_height(crate::bulk_rename::list_height(plan.rows.len()))
    .self_scrolling(state.scroll.clone())
    .id(iced::widget::Id::new(crate::bulk_rename::NAME_LIST));
    let list = enz_surface(list.into_element())
        .tone(SurfaceTone::SurfaceAlt)
        .padding([SpaceToken::Xs.px(), 0.0])
        .width(Length::Fill)
        .into_element();

    let (summary, problem) = state.summary();
    let mut line = row![]
        .spacing(SpaceToken::Sm.px())
        .align_y(Alignment::Center);
    if problem {
        line = line.push(
            enz_icon("circle-alert")
                .size(16.0)
                .tint_theme_tone(IconTone::Danger)
                .into_element(),
        );
    }
    let line = line.push(
        enz_text(summary)
            .size(TextSize::Callout)
            .tone(if problem {
                TextTone::Danger
            } else {
                TextTone::Muted
            })
            .wrap(true)
            .announce(true)
            .full_width()
            .into_element(),
    );

    let mut builder = column![name, add].spacing(SpaceToken::Md.px());
    if let Some(piece) = state.open {
        builder = builder.push(piece_options(state, piece, narrow));
    }
    let count = plan.rename_count();
    enz_task_dialog(state.title())
        .width(RENAME_WIDTH)
        .content(
            column![builder, column![list, line].spacing(SpaceToken::Sm.px())]
                .spacing(SpaceToken::Lg.px())
                .width(Length::Fill),
        )
        .action(cancel)
        .action(rename(if !state.can_apply() {
            crate::i18n::tr("Rename").to_owned()
        } else {
            state.count_label(count)
        }))
        .into_surface()
}
