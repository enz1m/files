// Files' enzui-center functions, behind the `center` feature.
//
// Reading and navigation follow the window: list the open folder, open one of
// its sub-folders or one in home, go up, go home. Every navigation is an
// ordinary [`Msg`] through [`App::update`]; the listing that follows loads
// asynchronously, and `current_folder` reads it. Every change names its exact
// target and needs approval each time.

#[path = "center_move.rs"]
mod movement;

use crate::services::display_folder;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[cfg(not(test))]
use enzui_agent::center::CenterHost;
use enzui_agent::center::{
    AppFunction, AppFunctionRegistry, AppMetadata, CenterFailure, CenterOutcome, CenterTurn,
    ConnectorEvent, ConsentScope, FunctionRisk, FunctionSpec, Subject, SubjectLabel,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::model::EntryKind;

// The app id the center credential is enrolled under.
pub(crate) const CENTER_APP_ID: &str = crate::APP_ID;

pub(crate) const LIST_LIMIT: usize = 200;

pub(crate) const WAITING_CALLS_MAX: usize = 16;

// What an admitted call asks Files to do.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CenterCall {
    CurrentFolder {
        offset: usize,
        limit: usize,
    },
    OpenFolder {
        parent: Option<String>,
        name: String,
    },
    SearchFiles {
        query: String,
        limit: usize,
    },
    OpenFile {
        parent: String,
        name: String,
    },
    MoveFile(movement::MoveArgs),
    RenameEntry {
        parent: String,
        name: String,
        new_name: String,
    },
    TrashEntry {
        parent: String,
        name: String,
    },
    Describe(Box<CenterCall>),
}

impl CenterCall {
    fn names_open_folder(&self) -> bool {
        let is_open_folder = |value: &str| value.trim_end_matches('/') == OPEN_FOLDER;
        match self {
            Self::OpenFolder { parent, name } => {
                is_open_folder(name) || parent.as_deref().is_some_and(is_open_folder)
            }
            Self::OpenFile { parent, .. }
            | Self::RenameEntry { parent, .. }
            | Self::TrashEntry { parent, .. } => is_open_folder(parent),
            _ => false,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageArgs {
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_page_limit")]
    limit: usize,
}

fn default_page_limit() -> usize {
    LIST_LIMIT
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenFolderArgs {
    #[serde(default)]
    parent: Option<String>,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameArgs {
    parent: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameArgs {
    parent: String,
    name: String,
    new_name: String,
}

fn location_result() -> Value {
    enzui_agent::center::object_schema(json!({"folder": {"type": "string"}}), &["folder"])
}

// Locale changes must preserve the packaged English catalogue and saved permission hashes.
pub(crate) fn registry() -> AppFunctionRegistry<CenterCall> {
    crate::i18n::for_locale(enzui_core::localization::Locale::default()).scope(localized_registry)
}

fn localized_registry() -> AppFunctionRegistry<CenterCall> {
    let scopes = vec![
        ConsentScope::Once,
        ConsentScope::Session,
        ConsentScope::Always,
    ];
    let current = FunctionSpec::new(
        "current_folder",
        crate::i18n::tr("Current folder"),
        crate::i18n::tr(
            "Lists the folder the window shows, as the view orders and filters it: name, \
         kind and size of each entry. Optional offset and limit page through the current \
         ordered view; next_offset is null at the end. Changes to the view may reorder pages.",
        ),
        enzui_agent::center::object_schema(
            json!({
                "offset": {"type": "integer", "minimum": 0, "maximum": 4294967295_u64},
                "limit": {"type": "integer", "minimum": 1, "maximum": LIST_LIMIT}
            }),
            &[],
        ),
        enzui_agent::center::object_schema(
            json!({
                "folder": {"type": "string"},
                "entries": {"type": "array", "items": enzui_agent::center::object_schema(json!({
                    "name": {"type": "string"},
                    "kind": {"type": "string", "enum": ["folder", "file", "link"]},
                    "size": {"type": "integer"}
                }), &["name", "kind", "size"])},
                "truncated": {"type": "boolean"},
                "next_offset": {"type": ["integer", "null"]},
                "total": {"type": "integer"},
                "note": {"type": "string"}
            }),
            &["folder", "entries", "truncated", "next_offset", "total"],
        ),
        FunctionRisk::SensitiveRead,
        scopes.clone(),
    );
    let open = FunctionSpec::new(
        "open_folder",
        crate::i18n::tr("Open a folder"),
        "Opens a folder by name, such as Downloads. Use \"~\" for home or \"..\" to go up. \
         Pass parent from current_folder for a sub-folder of the open folder.",
        enzui_agent::center::object_schema(
            json!({
                "parent": {"type":"string","description":"Folder from current_folder; omit for a folder in home","minLength":1,"maxLength":4096},
                "name": {"type": "string", "minLength": 1, "maxLength": 255}
            }),
            &["name"],
        ),
        location_result(),
        FunctionRisk::Mutating,
        vec![ConsentScope::Once],
    ).required_capabilities(vec!["consent.exact-target".into()]);
    let search = FunctionSpec::new(
        "search_files",
        "Search current folder",
        "Finds names in the open folder only, not in its sub-folders. Open the folder first.",
        enzui_agent::center::object_schema(
            json!({
                "query": {"type": "string", "minLength": 1, "maxLength": 200},
                "limit": {"type": "integer", "minimum": 1, "maximum": LIST_LIMIT}
            }),
            &["query"],
        ),
        enzui_agent::center::object_schema(
            json!({
                "folder": {"type": "string"},
                "entries": {"type": "array", "items": enzui_agent::center::object_schema(json!({
                    "name": {"type": "string"},
                    "kind": {"type": "string", "enum": ["folder", "file", "link"]},
                    "size": {"type": "integer"}
                }), &["name", "kind", "size"])},
                "total": {"type": "integer"},
                "note": {"type": "string"}
            }),
            &["folder", "entries", "total"],
        ),
        FunctionRisk::SensitiveRead,
        scopes,
    );
    let open_file = FunctionSpec::new(
        "open_file",
        "Open a file",
        "Opens a file in the current folder with its default application.",
        enzui_agent::center::object_schema(
            json!({
                "parent": {"type": "string", "description": "Exact folder returned by current_folder", "minLength": 1, "maxLength": 4096},
                "name": {"type": "string", "minLength": 1, "maxLength": 255}
            }),
            &["parent", "name"],
        ),
        enzui_agent::center::object_schema(
            json!({
                "folder": {"type": "string"},
                "name": {"type": "string"},
                "opened": {"type": "boolean"}
            }),
            &["folder", "name", "opened"],
        ),
        FunctionRisk::Mutating,
        vec![ConsentScope::Once],
    )
    .required_capabilities(vec!["consent.exact-target".into()]);
    let rename = FunctionSpec::new(
        "rename_entry",
        "Rename a file or folder",
        "Renames an entry in the current folder. Pass exact parent folder from current_folder, existing name, and new_name.",
        enzui_agent::center::object_schema(
            json!({
                "parent": {"type": "string", "description": "Exact folder returned by current_folder", "minLength": 1, "maxLength": 4096},
                "name": {"type": "string", "minLength": 1, "maxLength": 255},
                "new_name": {"type": "string", "minLength": 1, "maxLength": 255}
            }),
            &["parent", "name", "new_name"],
        ),
        enzui_agent::center::object_schema(
            json!({
                "folder": {"type": "string"},
                "old_name": {"type": "string"},
                "new_name": {"type": "string"}
            }),
            &["folder", "old_name", "new_name"],
        ),
        FunctionRisk::Mutating,
        vec![ConsentScope::Once],
    )
    .required_capabilities(vec!["consent.exact-target".into()]);
    let trash = FunctionSpec::new(
        "trash_entry",
        "Move file or folder to Trash",
        "Moves an entry in the current folder to the Trash. Pass exact parent folder from current_folder and entry name.",
        enzui_agent::center::object_schema(
            json!({
                "parent": {"type": "string", "description": "Exact folder returned by current_folder", "minLength": 1, "maxLength": 4096},
                "name": {"type": "string", "minLength": 1, "maxLength": 255}
            }),
            &["parent", "name"],
        ),
        enzui_agent::center::object_schema(
            json!({
                "folder": {"type": "string"},
                "name": {"type": "string"},
                "trashed": {"type": "boolean"}
            }),
            &["folder", "name", "trashed"],
        ),
        FunctionRisk::Destructive,
        vec![ConsentScope::Once],
    )
    .required_capabilities(vec!["consent.exact-target".into()]);
    let mut registry = AppFunctionRegistry::from_functions(vec![
        AppFunction::typed(current, |args: PageArgs| CenterCall::CurrentFolder {
            offset: args.offset,
            limit: args.limit,
        })
        .expect("current_folder spec"),
        AppFunction::typed(open, |args: OpenFolderArgs| CenterCall::OpenFolder {
            parent: args.parent,
            name: args.name,
        })
        .expect("open_folder spec"),
        AppFunction::typed(search, |args: SearchArgs| CenterCall::SearchFiles {
            query: args.query,
            limit: args.limit.unwrap_or(50).clamp(1, LIST_LIMIT),
        })
        .expect("search_files spec"),
        AppFunction::typed(open_file, |args: NameArgs| CenterCall::OpenFile {
            parent: args.parent,
            name: args.name,
        })
        .expect("open_file spec"),
        movement::function(),
        AppFunction::typed(rename, |args: RenameArgs| CenterCall::RenameEntry {
            parent: args.parent,
            name: args.name,
            new_name: args.new_name,
        })
        .expect("rename_entry spec"),
        AppFunction::typed(trash, |args: NameArgs| CenterCall::TrashEntry {
            parent: args.parent,
            name: args.name,
        })
        .expect("trash_entry spec"),
    ])
    .expect("the files registry is valid");
    registry
        .describe_subjects(
            &[
                "move_file",
                "open_file",
                "open_folder",
                "rename_entry",
                "trash_entry",
            ],
            CenterCall::Describe,
        )
        .expect("approval subjects");
    registry
}

pub(crate) fn metadata() -> AppMetadata {
    // English for the same reason as the registry: it is part of the manifest.
    crate::i18n::for_locale(enzui_core::localization::Locale::default()).scope(|| AppMetadata {
        id: CENTER_APP_ID.into(),
        name: crate::i18n::tr("Files").into(),
        description: crate::i18n::tr("File manager").into(),
        version: env!("CARGO_PKG_VERSION").into(),
    })
}

// A plain name of one directory entry: no separator, no `.`/`..`.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}

// The folder the window shows, which may be another one by the time the person answers.
const OPEN_FOLDER: &str = ".";

// `~/Work`, `Work` and the absolute path name the same folder.
fn matches_parent(cwd: &Path, home: &Path, parent: &str) -> bool {
    let shown = display_folder(cwd, home);
    let parent = match parent.trim_end_matches('/') {
        "" => parent,
        OPEN_FOLDER => return true,
        trimmed => trimmed,
    };
    cwd.to_str()
        .is_some_and(|absolute| shown == parent || absolute == parent)
        || shown.strip_prefix("~/") == Some(parent)
}

// One answer for every reason, because a refusal here comes before consent and must not tell
// which files exist.
fn undescribed() -> CenterFailure {
    CenterFailure::new(
        "unavailable",
        "No such file in that folder. Read current_folder for the open folder and its file names.",
    )
}

// Names the open folder, so the caller can correct `parent` in one step.
fn other_folder(cwd: &Path, home: &Path) -> CenterFailure {
    CenterFailure::new(
        "folder_changed",
        format!(
            "The open folder is {}, not that parent. Open the right folder first, or send this one as parent.",
            display_folder(cwd, home)
        ),
    )
}

#[test]
fn same_name_under_a_different_parent_is_not_authorized() {
    let home = Path::new("/home/test");
    assert!(matches_parent(&home.join("Work"), home, "~/Work"));
    assert!(matches_parent(&home.join("Work"), home, "Work/"));
    assert!(matches_parent(&home.join("Work"), home, "/home/test/Work"));
    assert!(!matches_parent(&home.join("Other"), home, "~/Work"));
    assert!(!matches_parent(&home.join("Other/Work"), home, "Work"));
}

impl App {
    // Connect to enzui-center when this build opted in and a credential is
    // enrolled for [`CENTER_APP_ID`]; otherwise stay unexposed.
    #[cfg(not(test))]
    pub(crate) fn start_center(&mut self) {
        let Some(provision) = enzui_agent::center::CenterProvision::discover(CENTER_APP_ID) else {
            return;
        };
        match CenterHost::spawn(provision, metadata(), registry()) {
            Ok(host) => self.shared.center = Some(host),
            Err(error) => eprintln!("enzim-files: center connector disabled: {error}"),
        }
    }

    pub(crate) fn center_subscription(&self) -> Subscription<Msg> {
        self.shared
            .center
            .as_ref()
            .map_or_else(Subscription::none, |host| host.subscription(Msg::Center))
    }

    // Final shutdown: refuse new calls, cancel live ones, join the connector.
    pub(crate) fn shutdown_center(&mut self) {
        if let Some(host) = self.shared.center.take() {
            host.shutdown();
        }
    }

    pub(crate) fn center_event(&mut self, event: ConnectorEvent) -> Task<Msg> {
        let Some(host) = self.shared.center.as_mut() else {
            return Task::none();
        };
        let update = host.receive_with_ends(event);
        self.waiting_center_calls.retain(|(call, _)| {
            !update
                .ended
                .iter()
                .any(|ended| ended.call == call.reference())
        });
        self.pending_trash_center.retain(|(_, call, _, _)| {
            !update
                .ended
                .iter()
                .any(|ended| ended.call == call.reference())
        });
        let CenterTurn::Call(call, request) = update.turn else {
            return Task::none();
        };
        // A listing read while a folder is still loading waits for
        // that load. A cold-started worker is asked before its first listing
        // arrives, and a window mid-navigation would otherwise pair the new
        // folder's name with the previous folder's entries.
        if self.dir_load_in_flight
            && matches!(
                request,
                CenterCall::CurrentFolder { .. } | CenterCall::Describe(_)
            )
        {
            if self.waiting_center_calls.len() >= WAITING_CALLS_MAX {
                host.fail(
                    call,
                    "busy",
                    crate::i18n::tr("too many calls are waiting for the folder to load"),
                );
            } else {
                self.waiting_center_calls.push((call, request));
            }
            return Task::none();
        }
        let confirmed = if request.names_open_folder() && call.approved_subject().is_none() {
            Err(other_folder(&self.model.cwd, &self.model.home))
        } else {
            call.confirm(|| self.subject(&request))
        };
        if let Err(failure) = confirmed {
            if let Some(host) = self.shared.center.as_mut() {
                host.answer(call, Err(failure));
            }
            return Task::none();
        }
        if let CenterCall::TrashEntry { parent, name } = request {
            return self.start_trash_center_call(call, parent, name);
        }
        let (task, outcome) = self.apply_center_call(request);
        if let Some(host) = self.shared.center.as_mut() {
            host.answer(call, outcome);
        }
        task
    }

    pub(crate) fn answer_waiting_center_calls(&mut self) -> Task<Msg> {
        if self.dir_load_in_flight || self.waiting_center_calls.is_empty() {
            return Task::none();
        }
        let waiting = std::mem::take(&mut self.waiting_center_calls);
        let mut tasks = Vec::new();
        for (call, request) in waiting {
            // A call whose deadline passed, or whose connection went away,
            // while it waited is already answered by the host.
            if !self
                .shared
                .center
                .as_ref()
                .is_some_and(|host| host.is_live(&call))
            {
                continue;
            }
            let (task, outcome) = self.apply_center_call(request);
            if let Some(host) = self.shared.center.as_mut() {
                host.answer(call, outcome);
            }
            tasks.push(task);
        }
        Task::batch(tasks)
    }

    fn subject(&self, request: &CenterCall) -> Result<Subject, CenterFailure> {
        let home = &self.model.home;
        if let CenterCall::OpenFolder { parent, name } = request {
            let path = self
                .folder_to_open(parent.as_deref(), name)
                .map_err(|_| undescribed())?;
            return Ok(Subject::new(format!("{path:?}"))
                .quote(SubjectLabel::Folder, display_folder(&path, home))
                .row(
                    SubjectLabel::Opens,
                    crate::i18n::tr("Files will open this folder in the current window."),
                ));
        }
        let (path, label, after, quoted) = match request {
            CenterCall::OpenFile { parent, name } => (
                self.open_folder_entry(parent, name)?,
                SubjectLabel::Opens,
                crate::i18n::tr("Files will open this file in its default app.").to_owned(),
                false,
            ),
            CenterCall::TrashEntry { parent, name } => (
                self.open_folder_entry(parent, name)?,
                SubjectLabel::MoveTo,
                "Trash".to_owned(),
                false,
            ),
            CenterCall::RenameEntry {
                parent,
                name,
                new_name,
            } => (
                self.open_folder_entry(parent, name)?,
                SubjectLabel::After,
                new_name.clone(),
                true,
            ),
            CenterCall::MoveFile(args) => {
                let (path, to) = args.paths(home).ok_or_else(undescribed)?;
                (path, SubjectLabel::MoveTo, display_folder(&to, home), true)
            }
            _ => return Err(undescribed()),
        };
        let meta = path.symlink_metadata().map_err(|_| undescribed())?;
        let (Some(name), Some(folder)) = (path.file_name(), path.parent()) else {
            return Err(undescribed());
        };
        let revision = (
            &path,
            meta.dev(),
            meta.ino(),
            meta.len(),
            (meta.mtime(), meta.mtime_nsec()),
        );
        let mut subject = Subject::new(format!("{revision:?}"))
            .quote(SubjectLabel::File, name.to_string_lossy())
            .quote(SubjectLabel::Folder, display_folder(folder, home));
        if meta.is_dir() {
            subject = subject.row(SubjectLabel::Contents, "A folder with everything in it");
        }
        Ok(if quoted {
            subject.quote(label, after)
        } else {
            subject.row(label, after)
        })
    }

    fn open_folder_entry(&self, parent: &str, name: &str) -> Result<PathBuf, CenterFailure> {
        self.model
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .filter(|_| matches_parent(&self.model.cwd, &self.model.home, parent))
            .map(|entry| entry.path.clone())
            .ok_or_else(undescribed)
    }

    fn folder_to_open(&self, parent: Option<&str>, name: &str) -> Result<PathBuf, CenterFailure> {
        let (cwd, home) = (&self.model.cwd, &self.model.home);
        if name == ".." {
            return cwd.parent().map(Path::to_path_buf).ok_or_else(|| {
                CenterFailure::new("unavailable", crate::i18n::tr("the folder has no parent"))
            });
        }
        if name == "~" {
            return Ok(home.clone());
        }
        if name == OPEN_FOLDER && parent.is_none_or(|parent| matches_parent(cwd, home, parent)) {
            return Ok(cwd.clone());
        }
        let named = name.strip_prefix("~/").unwrap_or(name);
        let Some(parent) = parent.filter(|_| named == name) else {
            let target = home.join(named);
            if !is_plain_name(named) || !target.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                return Err(CenterFailure::new(
                    "not_found",
                    "Home has no such folder. For a sub-folder send its parent from current_folder.",
                ));
            }
            return Ok(target);
        };
        if !matches_parent(cwd, home, parent) {
            return Err(other_folder(cwd, home));
        }
        if !is_plain_name(name) {
            return Err(CenterFailure::new(
                "invalid_arguments",
                crate::i18n::tr("a folder name, not a path"),
            ));
        }
        self.model
            .entries
            .iter()
            .find(|entry| entry.name == name && entry.kind == EntryKind::Dir)
            .map(|entry| entry.path.clone())
            .ok_or_else(|| {
                CenterFailure::new(
                    "not_found",
                    crate::i18n::tr("the current folder has no sub-folder with that name"),
                )
            })
    }

    fn center_location(&self) -> Value {
        json!({ "folder": display_folder(&self.model.cwd, &self.model.home) })
    }

    fn apply_center_call(&mut self, request: CenterCall) -> (Task<Msg>, CenterOutcome) {
        match request {
            CenterCall::Describe(call) => (
                Task::none(),
                self.subject(&call).map(|subject| subject.answer()),
            ),
            CenterCall::CurrentFolder { offset, limit } => {
                if limit == 0 || limit > LIST_LIMIT || offset > u32::MAX as usize {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "invalid_arguments",
                            crate::i18n::tr("offset or page limit is out of bounds"),
                        )),
                    );
                }
                if self.model.screen != Screen::Directory {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "unavailable",
                            crate::i18n::tr("no folder is being shown"),
                        )),
                    );
                }
                let visible = self.model.projected_entries();
                let mut page = json!({
                    "folder": display_folder(&self.model.cwd, &self.model.home),
                    "entries": [],
                    "truncated": false,
                    "next_offset": u64::MAX,
                    "total": visible.len(),
                });
                let budget = enzui_agent::center::protocol::DEFAULT_RESULT_BYTES as usize;
                let mut bytes = serde_json::to_vec(&page).expect("JSON page").len();
                let mut entries = Vec::new();
                for entry in visible.iter().skip(offset).take(limit) {
                    let row = json!({
                        "name": entry.name,
                        "kind": match entry.kind {
                            EntryKind::Dir => "folder",
                            EntryKind::File => "file",
                            EntryKind::Symlink => "link",
                        },
                        "size": entry.size,
                    });
                    let added = serde_json::to_vec(&row).expect("JSON row").len()
                        + usize::from(!entries.is_empty());
                    if bytes + added > budget {
                        break;
                    }
                    bytes += added;
                    entries.push(row);
                }
                if bytes > budget || (offset < visible.len() && entries.is_empty()) {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "result_too_large",
                            crate::i18n::tr("one folder entry exceeds the result budget"),
                        )),
                    );
                }
                let next = offset.saturating_add(entries.len());
                let truncated = next < visible.len();
                page["entries"] = json!(entries);
                page["truncated"] = json!(truncated);
                page["next_offset"] = if truncated { json!(next) } else { Value::Null };
                if visible.is_empty() {
                    page["note"] = json!(format!(
                        "{} is empty or has only hidden files. Open another folder with open_folder, such as Documents or Downloads.",
                        display_folder(&self.model.cwd, &self.model.home)
                    ));
                }
                (Task::none(), Ok(page))
            }
            CenterCall::OpenFolder { parent, name } => {
                match self.folder_to_open(parent.as_deref(), &name) {
                    Ok(_) if name == ".." => (self.update(Msg::GoUp), Ok(self.center_location())),
                    Ok(target) => {
                        let task = self.update(Msg::NavigateTo(target));
                        (task, Ok(self.center_location()))
                    }
                    Err(failure) => (Task::none(), Err(failure)),
                }
            }
            CenterCall::SearchFiles { query, limit } => {
                let needle = query.trim().to_lowercase();
                if needle.is_empty() {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "invalid_arguments",
                            "search query cannot be empty",
                        )),
                    );
                }
                if self.model.screen != Screen::Directory {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "unavailable",
                            crate::i18n::tr("no folder is being shown"),
                        )),
                    );
                }
                let visible = self.model.projected_entries();
                let mut matched = Vec::new();
                for entry in &visible {
                    if entry.name.to_lowercase().contains(&needle) {
                        matched.push(json!({
                            "name": entry.name,
                            "kind": match entry.kind {
                                EntryKind::Dir => "folder",
                                EntryKind::File => "file",
                                EntryKind::Symlink => "link",
                            },
                            "size": entry.size,
                        }));
                    }
                }
                let total = matched.len();
                matched.truncate(limit);
                let mut result = json!({
                    "folder": display_folder(&self.model.cwd, &self.model.home),
                    "entries": matched,
                    "total": total,
                });
                if total == 0 {
                    result["note"] = json!(
                        "Sub-folders were not searched. Open one with open_folder and search again."
                    );
                }
                (Task::none(), Ok(result))
            }
            CenterCall::OpenFile { parent, name } => {
                if !matches_parent(&self.model.cwd, &self.model.home, &parent) {
                    return (
                        Task::none(),
                        Err(other_folder(&self.model.cwd, &self.model.home)),
                    );
                }
                if !is_plain_name(&name) {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "invalid_arguments",
                            "provide a file name, not a path",
                        )),
                    );
                }
                let Some((path, kind)) = self
                    .model
                    .entries
                    .iter()
                    .find(|entry| entry.name == name && entry.kind != EntryKind::Dir)
                    .map(|entry| (entry.path.clone(), entry.kind))
                else {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "not_found",
                            "the current folder has no file with that name",
                        )),
                    );
                };
                let task = self.update(Msg::OpenEntry(path, kind));
                (
                    task,
                    Ok(json!({
                        "folder": display_folder(&self.model.cwd, &self.model.home),
                        "name": name,
                        "opened": true,
                    })),
                )
            }
            CenterCall::MoveFile(args) => movement::apply(self, &args),
            CenterCall::RenameEntry {
                parent,
                name,
                new_name,
            } => {
                if !matches_parent(&self.model.cwd, &self.model.home, &parent) {
                    return (
                        Task::none(),
                        Err(other_folder(&self.model.cwd, &self.model.home)),
                    );
                }
                if crate::services::is_virtual(&self.model.cwd) {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "unavailable",
                            "cannot rename entries in a virtual folder",
                        )),
                    );
                }
                if !is_plain_name(&name) || !is_plain_name(&new_name) || name == new_name {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "invalid_arguments",
                            "Use two distinct file names. To change folders use move_file.",
                        )),
                    );
                }
                let Some(src) = self
                    .model
                    .entries
                    .iter()
                    .find(|entry| entry.name == name)
                    .map(|entry| entry.path.clone())
                else {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "not_found",
                            "no entry with that name in the current folder",
                        )),
                    );
                };
                let dst = self.model.cwd.join(&new_name);
                if dst.symlink_metadata().is_ok() {
                    return (
                        Task::none(),
                        Err(CenterFailure::new(
                            "already_exists",
                            "an entry with new_name already exists in this folder",
                        )),
                    );
                }
                if let Err(err) = crate::services::rename_paths_no_replace(&src, &dst) {
                    let code = if err.kind() == std::io::ErrorKind::AlreadyExists {
                        "already_exists"
                    } else {
                        "unavailable"
                    };
                    return (Task::none(), Err(CenterFailure::new(code, err.to_string())));
                }
                self.record_center_change(&dst, |dst_inode| crate::journal::OpRecord::Rename {
                    src,
                    dst: dst.clone(),
                    dst_inode,
                });
                let task = self.update(Msg::Refresh);
                (
                    task,
                    Ok(json!({
                        "folder": display_folder(&self.model.cwd, &self.model.home),
                        "old_name": name,
                        "new_name": new_name,
                    })),
                )
            }
            CenterCall::TrashEntry { .. } => (
                Task::none(),
                Err(CenterFailure::new(
                    "unavailable",
                    "trash_entry must run asynchronously",
                )),
            ),
        }
    }

    /// Lets Undo take back a finished move or rename of one item.
    fn record_center_change(
        &mut self,
        dst: &Path,
        op: impl FnOnce(crate::journal::InodeIdent) -> crate::journal::OpRecord,
    ) {
        let mut tally = crate::JournalAdmissionTally::default();
        let journal = &mut self.model.shared.journal;
        journal.start_batch();
        match crate::journal::InodeIdent::of(dst) {
            Ok(inode) => tally.observe(journal.record(op(inode), crate::journal::now_ms())),
            Err(_) => tally.note_capture_unavailable(),
        }
        self.sweep_journal_prompts();
        if let Some(warning) = tally.warning_for(crate::i18n::tr("Move")) {
            self.post_status(warning, ToastTone::Warning);
        }
    }

    fn start_trash_center_call(
        &mut self,
        call: enzui_agent::center::CenterCall,
        parent: String,
        name: String,
    ) -> Task<Msg> {
        let fail = |this: &mut Self,
                    call: enzui_agent::center::CenterCall,
                    code: &'static str,
                    msg: &str| {
            if let Some(host) = this.shared.center.as_mut() {
                host.answer(call, Err(CenterFailure::new(code, msg)));
            }
            Task::none()
        };
        if !matches_parent(&self.model.cwd, &self.model.home, &parent) {
            return fail(
                self,
                call,
                "folder_changed",
                "Check the current folder before trashing an entry.",
            );
        }
        if crate::services::is_virtual(&self.model.cwd) {
            return fail(
                self,
                call,
                "unavailable",
                "cannot trash entries from a virtual folder",
            );
        }
        if !is_plain_name(&name) {
            return fail(
                self,
                call,
                "invalid_arguments",
                "provide a plain entry name without path separators",
            );
        }
        let Some(path) = self
            .model
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.path.clone())
        else {
            return fail(
                self,
                call,
                "not_found",
                "no entry with that name in the current folder",
            );
        };
        let folder = display_folder(&self.model.cwd, &self.model.home);
        let activity = self.start_file_activity(
            ActivityKind::Trash,
            crate::i18n::format(
                "files-moving-count-to-trash-150e0511",
                &[("count", "1".to_owned())],
            ),
            1,
        );
        self.pending_trash_center
            .push((activity, call, folder, name));
        Task::perform(
            trash_selection(vec![path], self.shared.home_data_dir.clone()),
            move |outcome| Msg::TrashFinished { activity, outcome },
        )
    }

    pub(crate) fn answer_pending_trash_center(
        &mut self,
        activity: crate::activity::FileActivity,
        ok: bool,
        summary: &str,
    ) {
        let mut remaining = Vec::new();
        for item in std::mem::take(&mut self.pending_trash_center) {
            if item.0 == activity {
                let (_, call, folder, name) = item;
                if let Some(host) = self.shared.center.as_mut()
                    && host.is_live(&call)
                {
                    let outcome = if ok {
                        Ok(json!({
                            "folder": folder,
                            "name": name,
                            "trashed": true,
                        }))
                    } else {
                        Err(CenterFailure::new("unavailable", summary))
                    };
                    host.answer(call, outcome);
                }
            } else {
                remaining.push(item);
            }
        }
        self.pending_trash_center = remaining;
    }
}

#[test]
fn files_crud_specs_are_flat_and_destructive_trash_requires_once_consent() {
    let reg = registry();
    for id in [
        "current_folder",
        "open_folder",
        "search_files",
        "open_file",
        "rename_entry",
        "trash_entry",
    ] {
        let desc = reg.descriptor(id).expect("registered");
        assert!(desc.input_schema.get("oneOf").is_none());
    }
    let trash = reg.descriptor("trash_entry").expect("trash_entry");
    assert_eq!(trash.risk, FunctionRisk::Destructive);
    assert_eq!(trash.allowed_consent, vec![ConsentScope::Once]);
}

#[test]
fn a_trashed_file_is_described_from_the_disk_and_goes_stale_when_it_is_replaced() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("Documents");
    std::fs::create_dir(&folder).unwrap();
    let file = folder.join("report.txt");
    std::fs::write(&file, "old").unwrap();
    let (mut app, _task) = App::new();
    app.model.home = root.path().to_path_buf();
    app.model.cwd = folder;
    crate::file_clipboard_tests::dispatch(&mut app, Msg::Refresh);
    let trash = |name: &str| CenterCall::TrashEntry {
        parent: "~/Documents".into(),
        name: name.into(),
    };
    let asked = app.subject(&trash("report.txt")).unwrap();
    let rows = asked.answer()["rows"].to_string();
    for part in ["report.txt", "Documents", "Trash"] {
        assert!(rows.contains(part), "{rows}");
    }
    let dot = CenterCall::TrashEntry {
        parent: OPEN_FOLDER.into(),
        name: "report.txt".into(),
    };
    assert_eq!(app.subject(&dot).unwrap().version(), asked.version());
    let there = CenterCall::OpenFolder {
        parent: None,
        name: OPEN_FOLDER.into(),
    };
    let rows = app.subject(&there).unwrap().answer()["rows"].to_string();
    assert!(
        rows.contains("Documents") && rows.contains("opens"),
        "{rows}"
    );
    std::fs::write(&file, "another text").unwrap();
    let now = app.subject(&trash("report.txt")).unwrap();
    assert!(now.confirm(Some(&asked.version())).is_err());
    // Asked before consent, so it must not say that the file does not exist.
    assert_ne!(app.subject(&trash("gone")).unwrap_err().code, "not_found");
}
