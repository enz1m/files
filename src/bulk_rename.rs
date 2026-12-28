// Preview and execution share one plan; any collision blocks the entire batch.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use enzui_core::civil_date::Date;
use enzui_core::virtual_sequence::{ItemProvider, KeyedProvider, SequenceKey};
use enzui_widgets::scroll_view::ScrollTranslation;
use enzui_widgets::token_field::{TokenFieldEvent, TokenText};

// A part of the new name that differs per file. Each is used at most once, so
// its options live in [`BulkRename`] and survive taking it out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Piece {
    OldName,
    Number,
    Date,
}

impl Piece {
    pub(crate) const ALL: [Self; 3] = [Self::OldName, Self::Number, Self::Date];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OldName => crate::i18n::tr("Old name"),
            Self::Number => crate::i18n::tr("Number"),
            Self::Date => crate::i18n::tr("Date"),
        }
    }

    pub(crate) const fn icon(self) -> &'static str {
        match self {
            Self::OldName => "file-text",
            Self::Number => "hash",
            Self::Date => "calendar-days",
        }
    }
}

// How the date piece is written. No form holds a character a name can't.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DateStyle {
    YearMonthDay,
    DayMonthYear,
    Compact,
    YearMonth,
    Year,
}

impl DateStyle {
    pub(crate) const ALL: [Self; 5] = [
        Self::YearMonthDay,
        Self::DayMonthYear,
        Self::Compact,
        Self::YearMonth,
        Self::Year,
    ];

    pub(crate) fn write(self, date: Date) -> String {
        let (year, month, day) = (date.year(), date.month(), date.day());
        match self {
            Self::YearMonthDay => format!("{year:04}-{month:02}-{day:02}"),
            Self::DayMonthYear => format!("{day:02}-{month:02}-{year:04}"),
            Self::Compact => format!("{year:04}{month:02}{day:02}"),
            Self::YearMonth => format!("{year:04}-{month:02}"),
            Self::Year => format!("{year:04}"),
        }
    }
}

// A changed option of one of the pieces.
#[derive(Clone, Debug)]
pub(crate) enum PieceOption {
    Find(String),
    Replace(String),
    // Whether replacing also looks at the file ending.
    WithEnding(bool),
    Start(u32),
    Step(u32),
    Digits(u32),
    Date(DateStyle),
}

pub(crate) const MAX_START: u32 = 999_999;
pub(crate) const MAX_STEP: u32 = 999;
pub(crate) const MAX_DIGITS: u32 = 8;
// The longest name Linux file systems take, in bytes.
const MAX_NAME: usize = 255;

pub(crate) const NAME_FIELD: &str = "files-app-bulk-rename-name";
pub(crate) const NAME_LIST: &str = "files-app-bulk-rename-list";

// The height of a line in the list of names.
pub(crate) fn row_height() -> f32 {
    enzui_theme::text_scale::effective().apply_px(34.0)
}

// The height of the list showing `rows` names; more than seven scroll.
pub(crate) fn list_height(rows: usize) -> f32 {
    row_height() * rows.min(7) as f32
}

// Why a proposed name is or is not going to be applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RenameStatus {
    // The rule produced the current name; skipped without blocking the batch.
    Unchanged,
    SkippedNonUtf8,
    // Will be renamed.
    Ready,
    // The rule produced an empty name.
    Empty,
    // A path separator, a NUL, or one of the names `.` and `..`.
    Illegal,
    TooLong,
    // The name asks for a date the file doesn't have.
    NoDate,
    // Another target in this batch wants the same name.
    CollidesInBatch,
    // A non-target file in this directory already has this name.
    CollidesOnDisk,
}

impl RenameStatus {
    pub(crate) const fn will_rename(self) -> bool {
        matches!(self, RenameStatus::Ready)
    }

    pub(crate) const fn blocks(self) -> bool {
        matches!(
            self,
            RenameStatus::Empty
                | RenameStatus::Illegal
                | RenameStatus::TooLong
                | RenameStatus::NoDate
                | RenameStatus::CollidesInBatch
                | RenameStatus::CollidesOnDisk
        )
    }

    // The mark beside the name in the list of several files.
    pub(crate) fn mark(self) -> Option<&'static str> {
        match self {
            RenameStatus::Unchanged | RenameStatus::Ready => None,
            RenameStatus::SkippedNonUtf8 => Some(crate::i18n::tr("Skipped")),
            RenameStatus::Empty => Some(crate::i18n::tr("Empty")),
            RenameStatus::Illegal => Some(crate::i18n::tr("Not allowed")),
            RenameStatus::TooLong => Some(crate::i18n::tr("Too long")),
            RenameStatus::NoDate => Some(crate::i18n::tr("No date")),
            RenameStatus::CollidesInBatch => Some(crate::i18n::tr("Duplicate")),
            RenameStatus::CollidesOnDisk => Some(crate::i18n::tr("Taken")),
        }
    }

    // What is wrong and what helps, for the line under the list.
    fn explanation(self) -> Option<&'static str> {
        match self {
            RenameStatus::Unchanged | RenameStatus::Ready | RenameStatus::SkippedNonUtf8 => None,
            RenameStatus::Empty => Some(crate::i18n::tr("Some names would be empty.")),
            RenameStatus::Illegal => Some(crate::i18n::tr("Names can’t contain a slash (/).")),
            RenameStatus::TooLong => Some(crate::i18n::tr("Some names are too long.")),
            RenameStatus::NoDate => Some(crate::i18n::tr(
                "Some items have no date to put in the name.",
            )),
            RenameStatus::CollidesInBatch => Some(crate::i18n::tr(
                "Some items would get the same name. A number keeps them apart.",
            )),
            RenameStatus::CollidesOnDisk => Some(crate::i18n::tr(
                "Some names are already used in this folder.",
            )),
        }
    }

    // The reason shown under a single name's field.
    pub(crate) fn notice(self) -> Option<&'static str> {
        match self {
            RenameStatus::Unchanged => Some(crate::i18n::tr("Unchanged")),
            RenameStatus::SkippedNonUtf8 => Some(crate::i18n::tr("Skipped (non-UTF-8 filename)")),
            RenameStatus::Ready => None,
            RenameStatus::Empty => Some(crate::i18n::tr("Name would be empty")),
            RenameStatus::Illegal => Some(crate::i18n::tr("Illegal character")),
            RenameStatus::TooLong => Some(crate::i18n::tr("Name is too long")),
            RenameStatus::NoDate => None,
            RenameStatus::CollidesInBatch => Some(crate::i18n::tr("Two files want this name")),
            RenameStatus::CollidesOnDisk => Some(crate::i18n::tr("A file already has this name")),
        }
    }
}

// One previewed rename.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RenameRow {
    // The file as it is now.
    pub(crate) original: PathBuf,
    // `original`'s file name, for the `Original:` line.
    pub(crate) original_name: String,
    // The proposed file name, for the `New:` line.
    pub(crate) new_name: String,
    pub(crate) is_dir: bool,
    pub(crate) status: RenameStatus,
}

impl RenameRow {
    pub(crate) fn new_path(&self) -> PathBuf {
        match self.original.parent() {
            Some(parent) => parent.join(&self.new_name),
            None => PathBuf::from(&self.new_name),
        }
    }
}

// The complete plan: one row per target, in target order, used by both preview
// and executor.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RenamePlan {
    pub(crate) rows: Vec<RenameRow>,
    // The file ending every new name has, with its dot; empty when they differ.
    pub(crate) ending: String,
}

impl ItemProvider<()> for RenamePlan {
    fn len(&self) -> u64 {
        self.rows.len() as u64
    }

    fn item(&self, index: u64) -> Option<()> {
        (index < self.len()).then_some(())
    }
}

impl KeyedProvider<()> for RenamePlan {
    fn key(&self, index: u64) -> Option<SequenceKey> {
        let row = self.rows.get(usize::try_from(index).ok()?)?;
        Some(SequenceKey::new(row.original.to_string_lossy()))
    }
}

impl RenamePlan {
    // The `(from, to)` pairs to perform, in plan order; blocked and unchanged rows
    // are absent.
    pub(crate) fn operations(&self) -> Vec<(PathBuf, PathBuf)> {
        self.rows
            .iter()
            .filter(|r| r.status.will_rename())
            .map(|r| (r.original.clone(), r.new_path()))
            .collect()
    }

    pub(crate) fn rename_count(&self) -> usize {
        self.rows.iter().filter(|r| r.status.will_rename()).count()
    }

    pub(crate) fn is_blocked(&self) -> bool {
        self.rows.iter().any(|r| r.status.blocks())
    }
}

// One item to rename, as the listing knew it.
#[derive(Clone, Debug)]
pub(crate) struct RenameTarget {
    pub(crate) path: PathBuf,
    is_dir: bool,
    // The local day it was last changed.
    date: Option<Date>,
}

impl RenameTarget {
    pub(crate) fn new(path: PathBuf, is_dir: bool, modified: Option<SystemTime>) -> Self {
        let date = modified
            .and_then(|time| enzui_core::local_time::local_civil_time_at(time).ok())
            .map(|time| time.date);
        Self { path, is_dir, date }
    }
}

// The rename dialog's state.
#[derive(Clone, Debug)]
pub(crate) struct BulkRename {
    // Snapshot of the targets, taken when the dialog opened, in display order.
    pub(crate) targets: Vec<RenameTarget>,
    // Every other entry in the targets' own folders, as full paths: search
    // results can come from many folders, and a name only clashes with its
    // siblings. Snapshotted with `targets` so planning stays pure.
    occupied: BTreeSet<PathBuf>,
    // The new name of several files, without the file ending.
    pub(crate) name: TokenText<Piece>,
    // The piece whose options are on show.
    pub(crate) open: Option<Piece>,
    pub(crate) find: String,
    pub(crate) replace: String,
    pub(crate) with_ending: bool,
    pub(crate) start: u32,
    pub(crate) step: u32,
    pub(crate) digits: u32,
    pub(crate) date_style: DateStyle,
    // The new name of a single file, used only with exactly one target;
    // pre-filled with its current name.
    pub(crate) direct: String,
    // Kept rather than derived per frame: a selection can hold thousands.
    plan: RenamePlan,
    // Where the list of names is scrolled to.
    pub(crate) scroll: ScrollTranslation,
}

impl BulkRename {
    // Open on `targets`, with `occupied` naming everything else in the folder.
    pub(crate) fn new(targets: Vec<RenameTarget>, occupied: BTreeSet<PathBuf>) -> Self {
        let direct = match targets.as_slice() {
            [one] => file_name_of(&one.path),
            _ => String::new(),
        };
        // As many digits as the last number needs, so the files sort in order.
        let digits = targets.len().max(1).ilog10() + 1;
        let mut state = Self {
            targets,
            occupied,
            name: TokenText::from_token(Piece::OldName),
            open: Some(Piece::OldName),
            find: String::new(),
            replace: String::new(),
            with_ending: false,
            start: 1,
            step: 1,
            digits: digits.min(MAX_DIGITS),
            date_style: DateStyle::YearMonthDay,
            direct,
            plan: RenamePlan::default(),
            scroll: ScrollTranslation::new(),
        };
        state.plan = state.make_plan();
        state
    }

    // Whether this renames one file by name rather than several by pieces.
    //
    // Both the view and `propose` read this, so they agree on which dialog is shown.
    pub(crate) fn is_single(&self) -> bool {
        self.targets.len() == 1
    }

    // Whether this is the in-place edit of the item at `path`.
    pub(crate) fn edits(&self, path: &Path) -> bool {
        self.targets
            .first()
            .is_some_and(|target| target.path == path)
    }

    pub(crate) fn title(&self) -> String {
        if self.is_single() {
            crate::i18n::tr("Rename").to_owned()
        } else {
            self.count_label(self.targets.len())
        }
    }

    // `Rename 6 files`, or `items` when there are folders among them.
    pub(crate) fn count_label(&self, count: usize) -> String {
        let id = if self.targets.iter().any(|target| target.is_dir) {
            "files-rename-items"
        } else {
            "files-rename-files"
        };
        crate::i18n::count(id, count as u64)
    }

    pub(crate) fn collapse_inline_ending(&mut self) {
        let [target] = self.targets.as_slice() else {
            return;
        };
        let original = file_name_of(&target.path);
        let (stem, ending) = split_ending(&original, target.is_dir);
        let has_ending = |name: &str| {
            name.len()
                .checked_sub(ending.len())
                .and_then(|offset| name.get(offset..))
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case(ending))
        };
        if ending.is_empty() || has_ending(stem) {
            return;
        }

        let name = self.direct.trim();
        if has_ending(name)
            && let Some(once) = name.get(..name.len() - ending.len())
            && has_ending(once)
        {
            self.set_direct(once.to_owned());
        }
    }

    pub(crate) fn set_direct(&mut self, name: String) {
        self.direct = name;
        self.plan = self.make_plan();
    }

    pub(crate) fn set(&mut self, option: PieceOption) -> iced::Task<crate::message::Msg> {
        match option {
            PieceOption::Find(text) => self.find = text,
            PieceOption::Replace(text) => self.replace = text,
            PieceOption::WithEnding(on) => self.with_ending = on,
            PieceOption::Start(value) => self.start = value.min(MAX_START),
            PieceOption::Step(value) => self.step = value.clamp(1, MAX_STEP),
            PieceOption::Digits(value) => self.digits = value.clamp(1, MAX_DIGITS),
            PieceOption::Date(style) => self.date_style = style,
        }
        self.replan()
    }

    // Plans again and scrolls to the first name that can't be used, unless
    // it is in view.
    fn replan(&mut self) -> iced::Task<crate::message::Msg> {
        self.plan = self.make_plan();
        let Some(row) = self.plan.rows.iter().position(|row| row.status.blocks()) else {
            return iced::Task::none();
        };
        let (height, seen) = (row_height(), self.scroll.get().y);
        let top = row as f32 * height;
        if top >= seen && top + height <= seen + list_height(self.plan.rows.len()) {
            return iced::Task::none();
        }
        iced::widget::operation::scroll_to(
            iced::advanced::widget::Id::new(NAME_LIST),
            iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: top },
            iced::advanced::widget::operation::Animation::Instant,
        )
    }

    pub(crate) fn uses(&self, piece: Piece) -> bool {
        self.name.tokens().contains(&piece)
    }

    // Puts `piece` where the caret was and shows its options.
    pub(crate) fn add(&mut self, piece: Piece) -> iced::Task<crate::message::Msg> {
        if !self.uses(piece) {
            self.name.insert(piece);
            self.open = Some(piece);
            return self.replan().chain(self.name.focus(NAME_FIELD));
        }
        self.name.focus(NAME_FIELD)
    }

    pub(crate) fn edit_name(&mut self, event: TokenFieldEvent) -> iced::Task<crate::message::Msg> {
        if let TokenFieldEvent::Press(index) = event {
            let piece = self.name.tokens().get(index).copied();
            self.open = piece.filter(|_| self.open != piece);
        }
        let changes = matches!(
            event,
            TokenFieldEvent::Text(..) | TokenFieldEvent::Remove(_)
        );
        let task = self.name.update(event, NAME_FIELD);
        if changes {
            self.open = self.open.filter(|piece| self.uses(*piece));
            return self.replan().chain(task);
        }
        task
    }

    // The single plan: the preview renders this and apply performs it.
    pub(crate) fn plan(&self) -> &RenamePlan {
        &self.plan
    }

    fn make_plan(&self) -> RenamePlan {
        let proposed: Vec<Option<Proposal>> = self
            .targets
            .iter()
            .enumerate()
            .map(|(i, target)| self.propose(i, target))
            .collect();

        // Destinations are full paths, so the same new name in two folders is
        // no clash. A file that keeps its name holds on to it.
        let mut wanted: HashMap<PathBuf, usize> = HashMap::new();
        for (target, proposal) in self.targets.iter().zip(&proposed) {
            if let Some(proposal) = proposal {
                *wanted
                    .entry(target.path.with_file_name(&proposal.name))
                    .or_insert(0) += 1;
            }
        }

        let mut endings = proposed.iter().flatten().map(|proposal| &proposal.ending);
        let ending = endings
            .next()
            .filter(|first| endings.all(|other| other == *first))
            .cloned()
            .unwrap_or_default();

        let rows = self
            .targets
            .iter()
            .zip(proposed)
            .map(|(target, proposal)| {
                let original_name = file_name_of(&target.path);
                let (new_name, status) = match proposal {
                    None => (original_name.clone(), RenameStatus::SkippedNonUtf8),
                    Some(proposal) => {
                        let status = self.judge(target, &original_name, &proposal, &wanted);
                        (proposal.name, status)
                    }
                };
                RenameRow {
                    original: target.path.clone(),
                    original_name,
                    new_name,
                    is_dir: target.is_dir,
                    status,
                }
            })
            .collect();

        RenamePlan { rows, ending }
    }

    fn judge(
        &self,
        target: &RenameTarget,
        original: &str,
        proposal: &Proposal,
        wanted: &HashMap<PathBuf, usize>,
    ) -> RenameStatus {
        let name = proposal.name.as_str();
        // A name that is only an ending would hide the file.
        let stem = name.strip_suffix(proposal.ending.as_str()).unwrap_or(name);
        if name == original {
            return RenameStatus::Unchanged;
        }
        if target.date.is_none() && !self.is_single() && self.uses(Piece::Date) {
            return RenameStatus::NoDate;
        }
        if stem.trim().is_empty() {
            return RenameStatus::Empty;
        }
        if name.contains(['/', '\0']) || name == "." || name == ".." {
            return RenameStatus::Illegal;
        }
        if name.len() > MAX_NAME {
            return RenameStatus::TooLong;
        }
        let destination = target.path.with_file_name(name);
        if wanted.get(&destination).is_some_and(|count| *count > 1) {
            RenameStatus::CollidesInBatch
        } else if self.occupied.contains(&destination) {
            RenameStatus::CollidesOnDisk
        } else {
            RenameStatus::Ready
        }
    }

    pub(crate) fn can_apply(&self) -> bool {
        !self.plan.is_blocked() && self.plan.rename_count() > 0
    }

    // The line under the list, and whether it names a problem.
    pub(crate) fn summary(&self) -> (String, bool) {
        let problem = self
            .plan
            .rows
            .iter()
            .find_map(|row| row.status.explanation());
        if let Some(problem) = problem {
            return (problem.to_owned(), true);
        }
        let count = self.plan.rename_count();
        let total = self.targets.len();
        let text = if count == 0 {
            crate::i18n::tr("No name changes yet.").to_owned()
        } else if count == total {
            crate::i18n::tr("All names change.").to_owned()
        } else {
            crate::i18n::format(
                "files-rename-some-change",
                &[("count", count.to_string()), ("total", total.to_string())],
            )
        };
        (text, false)
    }

    // A real date of the selection, to show how each style looks.
    pub(crate) fn sample_date(&self) -> Date {
        self.targets
            .iter()
            .find_map(|target| target.date)
            .unwrap_or_else(|| Date::new(2026, 1, 31).expect("a calendar date"))
    }

    fn propose(&self, i: usize, target: &RenameTarget) -> Option<Proposal> {
        if self.is_single() {
            return Some(Proposal {
                name: self.direct.trim().to_owned(),
                ending: String::new(),
            });
        }
        let name = target.path.file_name()?.to_str()?;
        let (mut old, mut ending) = split_ending(name, target.is_dir);
        let replaced;
        if self.uses(Piece::OldName) && !self.find.is_empty() {
            if self.with_ending {
                replaced = name.replace(&self.find, &self.replace);
                (old, ending) = split_ending(&replaced, target.is_dir);
            } else {
                replaced = old.replace(&self.find, &self.replace);
                old = &replaced;
            }
        }
        let name = self.name.expand(|piece| match piece {
            Piece::OldName => old.to_owned(),
            Piece::Number => {
                // u64, so a large step cannot wrap into a duplicate.
                let number = u64::from(self.start) + i as u64 * u64::from(self.step);
                format!("{number:0width$}", width = self.digits as usize)
            }
            Piece::Date => target
                .date
                .map(|date| self.date_style.write(date))
                .unwrap_or_default(),
        });
        // Spaces at the ends of a name are invisible, and stay behind when a
        // piece is taken out.
        Some(Proposal {
            name: format!("{}{ending}", name.trim()),
            ending: ending.to_owned(),
        })
    }
}

struct Proposal {
    name: String,
    // The part of `name` that is its file ending, with the dot.
    ending: String,
}

// Splits `name` before its file ending. A folder has none, a leading dot
// starts the name, and `.tar.gz` stays whole.
pub(crate) fn split_ending(name: &str, is_dir: bool) -> (&str, &str) {
    let Some((stem, ending)) = split_last(name).filter(|_| !is_dir) else {
        return (name, "");
    };
    match split_last(stem) {
        Some((stem, tar)) if tar.eq_ignore_ascii_case(".tar") => name.split_at(stem.len()),
        _ => (stem, ending),
    }
}

fn split_last(name: &str) -> Option<(&str, &str)> {
    let at = name.rfind('.').filter(|at| *at > 0)?;
    Some(name.split_at(at))
}

// `path`'s file name, or the empty string.
fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_rename_preserves_the_typed_extension_once() {
        for (original, typed, suffix) in [
            ("Report.PDF", "Final.pdf", ".PDF"),
            ("Backup.tar.gz", "Archive.tar.gz", ".tar.gz"),
        ] {
            assert_eq!(split_ending(original, false).1, suffix);
            let target = RenameTarget::new(PathBuf::from(original), false, None);
            let mut rename = BulkRename::new(vec![target], BTreeSet::new());
            rename.set_direct(format!("{typed}{suffix}"));
            rename.collapse_inline_ending();
            assert_eq!(rename.direct, typed);
        }
    }
}
