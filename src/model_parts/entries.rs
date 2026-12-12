// File entries, providers, thumbnails, and kinds.

use super::*;

// One row in the file view. `path` is the stable identity for keyed lists.
#[derive(Clone, Debug)]
pub(crate) struct FileEntry {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) kind: EntryKind,
    pub(crate) size: u64,
    pub(crate) modified: Option<SystemTime>,
    pub(crate) is_hidden: bool,
    pub(crate) mime: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EntrySource {
    Directory,
    Search,
}

// A cheap provider item: index storage, not a duplicate `FileEntry`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectedEntry {
    pub(crate) source: EntrySource,
    pub(crate) index: usize,
    pub(crate) key: SequenceKey,
}

// The keyed projection consumed by both virtual views, rebuilt only when
// filtering, sorting or source data changes.
#[derive(Clone, Debug, Default)]
pub(crate) struct FileEntryProvider {
    pub(crate) revision: u64,
    pub(crate) rows: Vec<ProjectedEntry>,
    pub(crate) selection_order: Option<IndexedClickModel<PathBuf>>,
    pub(crate) indices: std::collections::HashMap<SequenceKey, u64>,
    // Widest painted Size / Modified / Type cell, measured with the list cells'
    // typography when the source changes.
    pub(crate) metadata_cell_widths: [f32; 3],
    // Fingerprint of the source fields behind metadata-cell text; filtering and
    // sorting keep the widths, so a query cannot hide a header.
    pub(crate) metadata_fingerprint: Option<u64>,
    // The policy and source length the rows were built for, so a query
    // refinement never narrows a projection of other entries or filters.
    built_for: Option<(ProjectionPolicy, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectionPolicy {
    show_hidden: bool,
    search_active: bool,
    search_query: String,
    search_scope: SearchScope,
    search_filter_type: SearchFilterType,
    search_filter_date: SearchFilterDate,
    sort_ascending: bool,
    sort_folders_first: bool,
    sort_key: SortKey,
}

impl ProjectionPolicy {
    pub(crate) fn from_model(model: &Model) -> Self {
        Self {
            show_hidden: model.shared.show_hidden,
            search_active: model.search_active,
            search_query: model.search_query.clone(),
            search_scope: model.search_scope,
            search_filter_type: model.search_filter_type,
            search_filter_date: model.search_filter_date,
            sort_ascending: model.sort_ascending,
            sort_folders_first: model.shared.sort_folders_first,
            sort_key: model.sort_key,
        }
    }

    // An empty query keeps the folder listing until there is something to
    // look for.
    pub(crate) fn recursive(&self) -> bool {
        self.search_active
            && self.search_scope == SearchScope::Everywhere
            && !self.search_query.is_empty()
    }
}

impl FileEntryProvider {
    // Opening the empty search field leaves the directory order unchanged.
    pub(crate) fn reuse_unfiltered(&mut self, policy: &ProjectionPolicy, count: usize) -> bool {
        let Some((built, len)) = &mut self.built_for else {
            return false;
        };
        let unfiltered = |p: &ProjectionPolicy| {
            !p.search_active
                || (p.search_query.is_empty()
                    && p.search_filter_type == SearchFilterType::Any
                    && p.search_filter_date == SearchFilterDate::Any)
        };
        if *len == count
            && unfiltered(built)
            && unfiltered(policy)
            && built.show_hidden == policy.show_hidden
            && built.sort_key == policy.sort_key
            && built.sort_key != SortKey::Kind
            && built.sort_ascending == policy.sort_ascending
            && built.sort_folders_first == policy.sort_folders_first
        {
            built.clone_from(policy);
            return true;
        }
        false
    }

    pub(crate) fn widths_only(&self) -> Self {
        Self {
            metadata_cell_widths: self.metadata_cell_widths,
            metadata_fingerprint: self.metadata_fingerprint,
            ..Self::default()
        }
    }

    pub(crate) fn build(
        source: &[FileEntry],
        source_kind: EntrySource,
        policy: &ProjectionPolicy,
        cached: &Self,
    ) -> Self {
        Self::build_with_prefix(source, source_kind, policy, cached, None)
    }

    // Within a walk the inventory only grows. The first reply of a new walk
    // clears the provider, so these indices never refer to a different walk.
    pub(crate) fn search_prefix(&self, policy: &ProjectionPolicy) -> Option<(usize, Vec<usize>)> {
        let (built, count) = self.built_for.as_ref()?;
        (policy.recursive()
            && built == policy
            && policy.search_filter_date == SearchFilterDate::Any
            && policy.sort_key != SortKey::Kind)
            .then(|| (*count, self.rows.iter().map(|row| row.index).collect()))
    }

    pub(crate) fn build_with_prefix(
        source: &[FileEntry],
        source_kind: EntrySource,
        policy: &ProjectionPolicy,
        cached: &Self,
        prefix: Option<(usize, Vec<usize>)>,
    ) -> Self {
        let (start, order) = prefix.unwrap_or_default();
        let query = policy.search_query.to_lowercase();
        let now = SystemTime::now();
        let mut rows: Vec<(usize, &FileEntry)> = source
            .iter()
            .enumerate()
            .skip(start)
            .filter(|(_, e)| policy.show_hidden || !e.is_hidden)
            .filter(|(_, e)| !policy.search_active || matches_name(&e.name, &query))
            .filter(|(_, e)| !policy.search_active || policy.search_filter_type.matches(e))
            .filter(|(_, e)| !policy.search_active || policy.search_filter_date.matches(e, now))
            .collect();
        let asc = policy.sort_ascending;
        let folders_first = policy.sort_folders_first;
        let key = policy.sort_key;
        // Type labels are built once per row, not once per comparison.
        let kind_labels: std::collections::HashMap<usize, String> = if key == SortKey::Kind {
            rows.iter()
                .map(|(index, entry)| (*index, entry.kind.label(&entry.mime)))
                .collect()
        } else {
            std::collections::HashMap::new()
        };
        let compare = |(ia, a): &(usize, &FileEntry), (ib, b): &(usize, &FileEntry)| {
            if folders_first {
                let dir_cmp = dir_priority(a).cmp(&dir_priority(b));
                if dir_cmp != Ordering::Equal {
                    return dir_cmp;
                }
            }
            let cmp = match key {
                SortKey::Name => natural_cmp(&a.name, &b.name),
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Modified => a.modified.cmp(&b.modified),
                SortKey::Kind => natural_cmp(
                    kind_labels.get(ia).map_or("", String::as_str),
                    kind_labels.get(ib).map_or("", String::as_str),
                ),
            };
            if asc { cmp } else { cmp.reverse() }
        };
        rows.sort_by(compare);
        if !order.is_empty() {
            let mut older = order.into_iter().map(|i| (i, &source[i])).peekable();
            let mut newer = rows.into_iter().peekable();
            let mut merged = Vec::with_capacity(older.len() + newer.len());
            while let (Some(a), Some(b)) = (older.peek(), newer.peek()) {
                // Older hits precede new hits for equal keys, as in a stable sort.
                if compare(a, b).is_gt() {
                    merged.extend(newer.next());
                } else {
                    merged.extend(older.next());
                }
            }
            merged.extend(older);
            merged.extend(newer);
            rows = merged;
        }

        // Inventory-wide widths keep filtering from changing the column layout.
        let mut fingerprint = std::collections::hash_map::DefaultHasher::new();
        (source_kind as u8).hash(&mut fingerprint);
        for entry in source {
            entry.size.hash(&mut fingerprint);
            entry.modified.hash(&mut fingerprint);
            std::mem::discriminant(&entry.kind).hash(&mut fingerprint);
            entry.mime.hash(&mut fingerprint);
        }
        let fingerprint = fingerprint.finish();
        let cell_widths = if cached.metadata_fingerprint == Some(fingerprint) {
            cached.metadata_cell_widths
        } else {
            enzui_widgets::sans_serif_fallback::ensure_sans_serif_fallback();
            let typography = MeasureTypography::new(TextSize::Caption);
            let mut widths = [0.0_f32; 3];
            let labels = metadata_labels(source);
            for (column, values) in labels.into_iter().enumerate() {
                for value in values {
                    widths[column] = widths[column].max(enz_text_measure_width(&value, typography));
                }
            }
            widths
        };
        let projected: Vec<_> = rows
            .into_iter()
            .map(|(index, entry)| ProjectedEntry {
                source: source_kind,
                index,
                key: SequenceKey::new(crate::drag_drop::path_to_id(&entry.path).as_str()),
            })
            .collect();
        let mut provider = FileEntryProvider {
            rows: projected,
            metadata_cell_widths: cell_widths,
            metadata_fingerprint: Some(fingerprint),
            built_for: Some((policy.clone(), source.len())),
            ..Self::default()
        };
        provider.reindex(source);
        provider
    }

    pub(crate) fn refine_folder_query(
        &mut self,
        source: &[FileEntry],
        policy: &ProjectionPolicy,
        previous: &str,
    ) -> bool {
        let current = self.built_for.as_ref().is_some_and(|(built, len)| {
            *len == source.len()
                && ProjectionPolicy {
                    search_query: previous.to_owned(),
                    ..policy.clone()
                } == *built
        });
        let query = policy.search_query.to_lowercase();
        let previous = previous.to_lowercase();
        if !current || !query.starts_with(&previous) {
            return false;
        }
        self.built_for = Some((policy.clone(), source.len()));
        if query == previous {
            return true;
        }

        let previous_count = self.rows.len();
        self.rows
            .retain(|row| matches_name(&source[row.index].name, &query));
        if self.rows.len() != previous_count {
            self.rows.shrink_to(self.rows.len().saturating_mul(2));
            self.reindex(source);
        }
        true
    }

    fn reindex(&mut self, source: &[FileEntry]) {
        self.revision = next_revision();
        self.selection_order = Some(IndexedClickModel::new(
            self.rows.iter().map(|row| source[row.index].path.clone()),
        ));
        self.indices = self
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.key.clone(), index as u64))
            .collect();
    }
}

fn matches_name(name: &str, query: &str) -> bool {
    query.is_empty() || name.to_lowercase().contains(query)
}

// Every distinct Size, Modified and Type label, formatting each distinct input
// once.
fn metadata_labels(source: &[FileEntry]) -> [std::collections::BTreeSet<String>; 3] {
    let mut seen_dir = false;
    let mut seen_sizes: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let mut seen_modified_none = false;
    let mut seen_modified: std::collections::HashSet<i128> = std::collections::HashSet::new();
    let mut seen_kinds: std::collections::HashSet<(EntryKind, &str)> =
        std::collections::HashSet::new();
    let mut labels: [std::collections::BTreeSet<String>; 3] = Default::default();
    for entry in source {
        if matches!(entry.kind, EntryKind::Dir) {
            if !seen_dir {
                seen_dir = true;
                labels[0].insert(services::format_size(entry));
            }
        } else if seen_sizes.insert(entry.size) {
            labels[0].insert(services::format_size(entry));
        }

        match entry.modified {
            None => {
                if !seen_modified_none {
                    seen_modified_none = true;
                    labels[1].insert(String::new());
                }
            }
            Some(modified) => {
                // The label depends only on the floored Unix second.
                let second = match modified.duration_since(std::time::UNIX_EPOCH) {
                    Ok(duration) => i128::from(duration.as_secs()),
                    Err(error) => {
                        let duration = error.duration();
                        -i128::from(duration.as_secs()) - i128::from(duration.subsec_nanos() != 0)
                    }
                };
                if seen_modified.insert(second) {
                    labels[1].insert(services::format_modified(entry));
                }
            }
        }

        if seen_kinds.insert((entry.kind, entry.mime.as_str())) {
            labels[2].insert(entry.kind.label(&entry.mime));
        }
    }
    labels
}

impl ItemProvider<ProjectedEntry> for FileEntryProvider {
    fn len(&self) -> u64 {
        self.rows.len() as u64
    }

    fn item(&self, index: u64) -> Option<ProjectedEntry> {
        self.rows.get(usize::try_from(index).ok()?).cloned()
    }
}

impl KeyedProvider<ProjectedEntry> for FileEntryProvider {
    fn key(&self, index: u64) -> Option<SequenceKey> {
        self.rows
            .get(usize::try_from(index).ok()?)
            .map(|row| row.key.clone())
    }

    fn index_of(&self, key: &SequenceKey) -> Option<u64> {
        self.indices.get(key).copied()
    }
}

impl TileProvider<ProjectedEntry> for FileEntryProvider {}

// One source stamp's thumbnail lifecycle. `Failed` is kept so a broken image
// falls back to its MIME icon instead of retrying every frame.
#[derive(Clone, Debug)]
pub(crate) enum ThumbnailState {
    Loading(u64),
    Ready {
        mtime: u64,
        handle: iced::widget::image::Handle,
    },
    Failed(u64),
}

impl ThumbnailState {
    pub(crate) fn mtime(&self) -> u64 {
        match self {
            Self::Loading(mtime) | Self::Failed(mtime) | Self::Ready { mtime, .. } => *mtime,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum EntryKind {
    Dir,
    File,
    Symlink,
}

impl EntryKind {
    // Human-readable label for the Type column, from the framework's MIME label
    // table.
    pub(crate) fn label(self, mime: &str) -> String {
        match self {
            EntryKind::Dir => crate::i18n::tr("Folder").to_owned(),
            EntryKind::Symlink => crate::i18n::tr("Link").to_owned(),
            EntryKind::File => {
                if mime.is_empty() {
                    return crate::i18n::tr("File").to_owned();
                }
                enzui_widgets::file_browser::label_for_mime(mime)
            }
        }
    }
}

// Case-insensitive glob matching for the Select items matching dialog, with
// `*`, `?` and literal runs; no character classes.
pub(crate) fn glob_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let name: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    let mut pattern_index = 0;
    let mut name_index = 0;
    let mut star = None;
    let mut star_end = 0;

    while name_index < name.len() {
        match pattern.get(pattern_index) {
            Some('*') => {
                star = Some(pattern_index);
                star_end = name_index;
                pattern_index += 1;
            }
            Some(character) if *character == '?' || *character == name[name_index] => {
                pattern_index += 1;
                name_index += 1;
            }
            _ => {
                let Some(star_index) = star else {
                    return false;
                };
                star_end += 1;
                name_index = star_end;
                pattern_index = star_index + 1;
            }
        }
    }

    pattern[pattern_index..]
        .iter()
        .all(|character| *character == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn entry(kind: EntryKind, size: u64, modified: Option<SystemTime>, mime: &str) -> FileEntry {
        FileEntry {
            path: PathBuf::from("/fixture"),
            name: String::new(),
            kind,
            size,
            modified,
            is_hidden: false,
            mime: mime.to_owned(),
        }
    }

    #[test]
    fn metadata_labels_match_formatting_every_entry() {
        let before = |seconds: u64, nanos: u32| UNIX_EPOCH - Duration::new(seconds, nanos);
        let after = |seconds: u64, nanos: u32| UNIX_EPOCH + Duration::new(seconds, nanos);
        let now = SystemTime::now();
        let times = [
            None,
            Some(before(60, 0)),
            Some(before(60, 500_000_000)),
            Some(before(0, 1)),
            Some(before(86_400, 0)),
            Some(before(86_400, 1)),
            Some(UNIX_EPOCH),
            Some(after(59, 999_999_999)),
            Some(after(60, 0)),
            Some(now),
            Some(now - Duration::from_secs(61)),
        ];
        let mut source = Vec::new();
        for (index, modified) in times.into_iter().enumerate() {
            for (kind, mime) in [
                (EntryKind::Dir, "inode/directory"),
                (EntryKind::File, ""),
                (EntryKind::File, "text/plain"),
                (EntryKind::File, "image/png"),
                (EntryKind::Symlink, "text/plain"),
            ] {
                source.push(entry(kind, index as u64 * 1_000, modified, mime));
            }
        }
        let mut expected: [std::collections::BTreeSet<String>; 3] = Default::default();
        for entry in &source {
            expected[0].insert(services::format_size(entry));
            expected[1].insert(services::format_modified(entry));
            expected[2].insert(entry.kind.label(&entry.mime));
        }
        assert_eq!(metadata_labels(&source), expected);
    }
}
