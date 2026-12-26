// Adds opened files to the desktop's shared recent files.

use enzui_core::portal::open_uri::OpenUri;
use enzui_icons::file_type::FileTypeTable;
use std::path::{Path, PathBuf};

// A list that cannot be read is left alone.
fn add(list: &Path, path: &Path) -> Result<(), glib::Error> {
    let (Ok(uri), Some(name)) = (OpenUri::from_file_path(path), path.file_name()) else {
        return Ok(());
    };
    let uri = uri.as_str();
    let mut recent = glib::BookmarkFile::new();
    if list.exists() {
        recent.load_from_file(list)?;
    }
    let mime = FileTypeTable::host().classify(&name.to_string_lossy()).mime;
    recent.set_mime_type(uri, &mime);
    recent.add_application(uri, Some("Files"), Some("enzim-files %u"));
    if let Ok(now) = glib::DateTime::now_utc() {
        recent.set_visited_date_time(uri, &now);
    }
    recent.to_file(list)
}

pub(crate) fn remember(path: &Path) {
    if cfg!(test) {
        return;
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| crate::services::home_dir().join(".local/share"));
    if path.starts_with(data.join("Trash")) {
        return;
    }
    if let Err(error) = add(&data.join("recently-used.xbel"), path) {
        eprintln!("enzim-files: recent files could not be saved: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_opened_file_joins_the_shared_list_once() {
        let folder = tempfile::tempdir().unwrap();
        let list = folder.path().join("recently-used.xbel");
        let file = folder.path().join("Rent & more.pdf");
        for path in [file.as_path(), Path::new("/tmp/other.txt"), file.as_path()] {
            add(&list, path).unwrap();
        }
        let text = std::fs::read_to_string(&list).unwrap();
        assert_eq!(text.matches("<bookmark href=").count(), 2);
        assert_eq!(text.matches("application/pdf").count(), 1);
    }
}
