use super::*;
use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, RenameFlags, open, openat, renameat_with, statat,
};

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MoveArgs {
    name: String,
    from: String,
    to: String,
}

impl MoveArgs {
    /// The file to move and the folder it goes to.
    pub(super) fn paths(&self, home: &Path) -> Option<(PathBuf, PathBuf)> {
        let from = home_folder(&self.from, home)?;
        let to = home_folder(&self.to, home)?;
        is_plain_name(&self.name).then(|| (home.join(from).join(&self.name), home.join(to)))
    }
}

pub(super) fn function() -> AppFunction<CenterCall> {
    use enzui_agent::center::object_schema;
    let folder = |example: &str| {
        json!({"type": "string", "description": format!("Folder in home, such as {example}"),
               "minLength": 1, "maxLength": 4096})
    };
    let spec = FunctionSpec::new(
        "move_file",
        "Move a file",
        "Moves one file from one folder to another. Never overwrites.",
        object_schema(
            json!({
                "name": {"type": "string", "description": "File name", "minLength": 1, "maxLength": 255},
                "from": folder("Downloads"),
                "to": folder("Documents")
            }),
            &["name", "from", "to"],
        ),
        object_schema(
            json!({"name": {"type": "string"}, "moved_to": {"type": "string"}}),
            &["name", "moved_to"],
        ),
        FunctionRisk::Mutating,
        vec![ConsentScope::Once],
    )
    .required_capabilities(vec!["consent.exact-target".into()]);
    AppFunction::typed(spec, CenterCall::MoveFile).expect("move_file spec")
}

// `Downloads`, `~/Downloads` and the absolute path name the same folder.
// Hidden folders and `..` are refused, so a move stays among visible files.
fn home_folder(value: &str, home: &Path) -> Option<PathBuf> {
    let value = value.trim_end_matches('/');
    let relative = if value == "~" {
        ""
    } else if let Some(rest) = value.strip_prefix("~/") {
        rest
    } else if value.starts_with('/') {
        Path::new(value).strip_prefix(home).ok()?.to_str()?
    } else {
        value
    };
    if relative.is_empty() {
        return (!value.is_empty()).then(PathBuf::new);
    }
    relative
        .split('/')
        .all(|part| is_plain_name(part) && !part.starts_with('.'))
        .then(|| PathBuf::from(relative))
}

pub(super) fn apply(app: &mut App, args: &MoveArgs) -> (Task<Msg>, CenterOutcome) {
    let fail = |code: &'static str, message: &'static str| {
        (Task::none(), Err(CenterFailure::new(code, message)))
    };
    let home = app.model.home.clone();
    let (Some(from), Some(to)) = (home_folder(&args.from, &home), home_folder(&args.to, &home))
    else {
        return fail(
            "invalid_arguments",
            "Send from and to as folders in home, such as Downloads or ~/Documents.",
        );
    };
    if !is_plain_name(&args.name) {
        return fail(
            "invalid_arguments",
            "Send only the file name as name, such as report.pdf, and its folder as from.",
        );
    }
    if to
        .file_name()
        .is_some_and(|last| last == args.name.as_str())
        && !home.join(&to).is_dir()
    {
        return fail(
            "invalid_arguments",
            "to is only the folder, such as Documents.",
        );
    }
    if from == to {
        return fail("invalid_arguments", "The file is already in that folder.");
    }
    match move_file(&home, &from, &args.name, &to) {
        Ok(()) => {
            let folder = home.join(&to);
            let dst = folder.join(&args.name);
            app.record_center_change(&dst, |dst_inode| crate::journal::OpRecord::Move {
                src: home.join(&from).join(&args.name),
                dst: dst.clone(),
                dst_inode,
            });
            (
                app.update(Msg::Refresh),
                Ok(json!({"name": args.name, "moved_to": display_folder(&folder, &home)})),
            )
        }
        Err(Refused::Source) => fail(
            "not_found",
            "No such file in the from folder. Open that folder and read current_folder for its file names.",
        ),
        Err(Refused::Folder) => fail(
            "not_found",
            "One of the folders does not exist or is a link. Check from and to.",
        ),
        Err(Refused::Exists) => fail(
            "already_exists",
            "The to folder already has a file with that name. Nothing was moved.",
        ),
        Err(Refused::Other) => fail(
            "unavailable",
            "The file could not be moved. Nothing was changed.",
        ),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Refused {
    Source,
    Folder,
    Exists,
    Other,
}

// Every folder is opened without following links, so a swapped link cannot
// redirect a move the person approved.
fn open_folder(home: &Path, relative: &Path) -> Result<rustix::fd::OwnedFd, Refused> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
    let mut folder = open(home, flags, Mode::empty()).map_err(|_| Refused::Folder)?;
    for part in relative {
        folder = openat(&folder, part, flags, Mode::empty()).map_err(|_| Refused::Folder)?;
    }
    Ok(folder)
}

fn move_file(home: &Path, from: &Path, name: &str, to: &Path) -> Result<(), Refused> {
    let source = open_folder(home, from)?;
    let destination = open_folder(home, to)?;
    let file = statat(&source, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| Refused::Source)?;
    if FileType::from_raw_mode(file.st_mode) != FileType::RegularFile {
        return Err(Refused::Source);
    }
    renameat_with(&source, name, &destination, name, RenameFlags::NOREPLACE).map_err(|error| {
        match error {
            rustix::io::Errno::EXIST => Refused::Exists,
            rustix::io::Errno::NOENT => Refused::Source,
            _ => Refused::Other,
        }
    })
}

#[test]
fn moves_between_home_folders_without_overwriting_or_following_links() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    for value in [
        "Downloads",
        "Downloads/",
        "~/Downloads",
        home.join("Downloads").to_str().unwrap(),
    ] {
        assert_eq!(home_folder(value, home), Some("Downloads".into()));
    }
    for value in [
        "",
        "/etc",
        "../other",
        "~/../other",
        ".ssh",
        "Documents/.git",
    ] {
        assert_eq!(home_folder(value, home), None, "{value}");
    }
    let (source, target) = (home.join("Downloads"), home.join("Documents"));
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("ticket"), "new").unwrap();
    std::os::unix::fs::symlink(home, &target).unwrap();
    let run = || {
        move_file(
            home,
            Path::new("Downloads"),
            "ticket",
            Path::new("Documents"),
        )
    };
    assert_eq!(run(), Err(Refused::Folder));
    std::fs::remove_file(&target).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("ticket"), "old").unwrap();
    assert_eq!(run(), Err(Refused::Exists));
    std::fs::remove_file(target.join("ticket")).unwrap();
    assert_eq!(run(), Ok(()));
    assert_eq!(std::fs::read(target.join("ticket")).unwrap(), b"new");
}

#[test]
fn undo_takes_back_exactly_the_assistants_move() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    for folder in ["Downloads", "Documents"] {
        std::fs::create_dir(home.join(folder)).unwrap();
    }
    for file in ["ticket", "other"] {
        std::fs::write(home.join("Downloads").join(file), file).unwrap();
    }
    let (mut app, _task) = App::new();
    app.model.home = home.to_path_buf();
    app.model.cwd = home.join("Downloads");
    let mut run = |name: &str, to: &str| {
        let args = MoveArgs {
            name: name.into(),
            from: "Downloads".into(),
            to: to.into(),
        };
        apply(&mut app, &args).1
    };
    assert!(run("other", "Documents").is_ok());
    let refused = run("ticket", "Documents/ticket").unwrap_err();
    assert_eq!(refused.code, "invalid_arguments");
    assert!(run("ticket", "Documents").is_ok());
    crate::file_clipboard_tests::dispatch(&mut app, Msg::UndoLastOperation);
    assert!(home.join("Downloads/ticket").exists());
    assert!(home.join("Documents/other").exists());
}
