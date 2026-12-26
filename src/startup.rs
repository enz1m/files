// Local launch locations for desktop directory handlers.

use std::{ffi::OsString, path::PathBuf};

pub(crate) fn first_local_directory(
    arguments: impl IntoIterator<Item = OsString>,
) -> Option<PathBuf> {
    arguments.into_iter().find_map(|argument| {
        let path = local_path(argument)?;
        if path.is_dir() {
            Some(path)
        } else if path.is_file() {
            path.parent().map(PathBuf::from)
        } else {
            None
        }
    })
}

// The file to select when Files is started for a file.
pub(crate) fn first_file(arguments: &[OsString]) -> Option<PathBuf> {
    let path = arguments
        .iter()
        .find_map(|argument| local_path(argument.clone()).filter(|path| path.exists()))?;
    path.is_file().then_some(path)
}

// A single opaque URI survives both desktop launch paths. Recognize the
// intent before probing anything, even when the item has disappeared.
pub(crate) const REVEAL: &str = "enzim-reveal:";

pub(crate) fn reveal_argument(arguments: &[OsString]) -> Option<&str> {
    arguments
        .iter()
        .filter_map(|s| s.to_str())
        .find(|s| s.starts_with(REVEAL))
}

pub(crate) fn reveal_path(uri: &str) -> Option<PathBuf> {
    if !uri.starts_with("file://") || uri.trim() != uri || uri.contains(['?', '#']) {
        return None;
    }
    let item = enzui_clipboard::validate_file_uri(uri).ok()?;
    item.file_name()?;
    Some(item)
}

pub(crate) fn shown_item(argument: &str) -> Option<(PathBuf, PathBuf)> {
    let item = reveal_path(argument.strip_prefix(REVEAL)?)?;
    let folder = item.parent()?.to_owned();
    (folder.is_dir() && item.symlink_metadata().is_ok()).then_some((folder, item))
}

pub(crate) fn local_path(argument: OsString) -> Option<PathBuf> {
    let path = match argument.to_str() {
        Some(text) if text.contains("://") || text.starts_with("file:") => {
            // URI query/fragment syntax must not become a literal filename.
            if text.contains(['?', '#']) {
                return None;
            }
            enzui_clipboard::validate_file_uri(text).ok()?
        }
        _ => PathBuf::from(argument),
    };
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    Some(path)
}

pub(crate) fn first_archive(arguments: &[OsString]) -> Option<PathBuf> {
    arguments
        .iter()
        .filter_map(|arg| local_path(arg.clone()))
        .find(|path| path.is_file() && crate::archive::ArchiveFormat::detect(path).is_some())
}

pub(crate) fn first_extension_package(arguments: &[OsString]) -> Option<PathBuf> {
    arguments
        .iter()
        .filter_map(|argument| local_path(argument.clone()))
        .find(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("enzfiles"))
        })
}

#[cfg(test)]
mod archive_tests {}
