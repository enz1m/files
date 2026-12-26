// Shows files for other apps through org.freedesktop.FileManager1.
//
// The bus starts this process for a call. It answers, then becomes an ordinary
// launch of Files, which joins the running instance if there is one.

use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};
use std::time::Duration;
use tokio::sync::mpsc;

const OPTION: &str = "--file-manager-service";
const NAME: &str = "org.freedesktop.FileManager1";
const PATH: &str = "/org/freedesktop/FileManager1";
const PATIENCE: Duration = Duration::from_secs(20);

struct Request {
    item: String,
    token: String,
}

struct FileManager(mpsc::Sender<Request>);

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager {
    fn show_items(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        let request = validate(&uris, startup_id)?;
        self.0
            .try_send(request)
            .map_err(|_| zbus::fdo::Error::LimitsExceeded("another call is being answered".into()))
    }
}

// Validate the whole call in memory. This service shows the first item
// only, and never walks a list of paths looking for one that exists.
fn validate(uris: &[String], token: String) -> zbus::fdo::Result<Request> {
    let bad = || zbus::fdo::Error::InvalidArgs("expected bounded local file URIs".into());
    if !(1..=100).contains(&uris.len())
        || token.len() > 4096
        || token.chars().any(char::is_control)
        || uris.iter().any(|uri| uri.len() > 8192)
        || uris.iter().map(String::len).sum::<usize>() > 65536
        || uris
            .iter()
            .any(|uri| crate::startup::reveal_path(uri).is_none())
    {
        return Err(bad());
    }
    Ok(Request {
        item: format!("{}{}", crate::startup::REVEAL, uris[0]),
        token,
    })
}

async fn request() -> zbus::Result<Option<Request>> {
    let (sender, mut requests) = mpsc::channel(1);
    let connection = zbus::connection::Builder::session()?
        .serve_at(PATH, FileManager(sender))?
        .name(NAME)?
        .build()
        .await?;
    let request = tokio::time::timeout(PATIENCE, requests.recv()).await;
    connection.release_name(NAME).await?;
    connection.graceful_shutdown().await;
    Ok(request.ok().flatten())
}

pub(crate) fn service_mode() -> Option<ExitCode> {
    if std::env::args_os().nth(1)? != OPTION {
        return None;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let request = match runtime
        .map_err(zbus::Error::from)
        .and_then(|runtime| runtime.block_on(request()))
    {
        Ok(Some(request)) => request,
        Ok(None) => return Some(ExitCode::SUCCESS),
        Err(error) => {
            eprintln!("enzim-files: showing files for other apps: {error}");
            return Some(ExitCode::FAILURE);
        }
    };
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(_) => "enzim-files".into(),
    };
    let mut files = Command::new(program);
    files.arg(request.item);
    files.env_remove("XDG_ACTIVATION_TOKEN");
    if !request.token.is_empty() {
        files.env("XDG_ACTIVATION_TOKEN", request.token);
    }
    eprintln!("enzim-files: {}", files.exec());
    Some(ExitCode::FAILURE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_is_atomic_and_stays_a_reveal_if_the_folder_changes() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("photos.zip");
        std::fs::create_dir(&folder).unwrap();
        let item = folder.join("image.zip");
        std::fs::write(&item, []).unwrap();
        let uri = format!("file://{}", item.display());
        let request = validate(std::slice::from_ref(&uri), String::new()).unwrap();
        assert!(validate(&[uri.clone(), "file://remote/other".into()], String::new()).is_err());
        assert!(validate(&vec![uri.clone(); 101], String::new()).is_err());
        assert!(validate(&[uri], "a".repeat(4097)).is_err());
        let args = [request.item.into()];
        let shown = crate::startup::reveal_argument(&args).unwrap();
        assert_eq!(
            crate::startup::shown_item(shown),
            Some((folder.clone(), item.clone()))
        );
        std::fs::remove_file(item).unwrap();
        std::fs::remove_dir(&folder).unwrap();
        std::fs::write(&folder, []).unwrap();
        assert_eq!(crate::startup::reveal_argument(&args), Some(shown));
        assert_eq!(crate::startup::shown_item(shown), None);
    }
}
