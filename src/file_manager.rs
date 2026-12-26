// Shows files for other apps through org.freedesktop.FileManager1.
//
// The bus starts this process for a call. It answers, then becomes an ordinary
// launch of Files, which joins the running instance if there is one.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::Duration;
use tokio::sync::mpsc;

const OPTION: &str = "--file-manager-service";
const NAME: &str = "org.freedesktop.FileManager1";
const PATH: &str = "/org/freedesktop/FileManager1";
const PATIENCE: Duration = Duration::from_secs(20);

struct Request {
    folder: PathBuf,
    item: PathBuf,
    token: String,
}

struct FileManager(mpsc::Sender<Request>);

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager {
    fn show_items(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        let refused = |why: &str| zbus::fdo::Error::InvalidArgs(why.into());
        let (folder, item) = uris
            .into_iter()
            .filter(|uri| uri.starts_with("file:"))
            .filter_map(|uri| crate::startup::local_path(uri.into()))
            .filter(|item| item.symlink_metadata().is_ok())
            .find_map(|item| Some((item.parent()?.to_owned(), item)))
            .ok_or_else(|| refused("none of the items is a local file"))?;
        let request = Request {
            folder,
            item,
            token: startup_id,
        };
        self.0
            .try_send(request)
            .map_err(|_| zbus::fdo::Error::LimitsExceeded("another call is being answered".into()))
    }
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
    files.arg(request.folder).arg(request.item);
    files.env_remove("XDG_ACTIVATION_TOKEN");
    if !request.token.is_empty() && !request.token.contains('\0') {
        files.env("XDG_ACTIVATION_TOKEN", request.token);
    }
    eprintln!("enzim-files: {}", files.exec());
    Some(ExitCode::FAILURE)
}
