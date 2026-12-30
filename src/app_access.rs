// Lets a sandboxed app keep the file it is opened with.
//
// Flatpak's own forwarding hands over a document that ends with the session,
// so an app that lists the file could not open it after the next sign-in.

use gio::prelude::*;
use rustix::fs::{self, Access, Mode, OFlags, ResolveFlags};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(3);
const NAME: &str = "org.freedesktop.portal.Documents";

const REUSE_EXISTING: u32 = 1;
const PERSISTENT: u32 = 1 << 1;
const AS_NEEDED_BY_APP: u32 = 1 << 2;

// The Flatpak app a desktop file starts.
pub(crate) fn sandboxed_app(desktop_file: &Path) -> Option<String> {
    let entry = gio_unix::DesktopAppInfo::from_filename(desktop_file)?;
    entry.string("X-Flatpak").map(Into::into)
}

// The desktop file `gio open` starts for `path`.
pub(crate) fn default_desktop_file(path: &Path) -> Option<PathBuf> {
    gio::File::for_path(path)
        .query_default_handler(gio::Cancellable::NONE)
        .ok()?
        .downcast::<gio_unix::DesktopAppInfo>()
        .ok()?
        .filename()
}

// Keep the selected inode alive through handler lookup and export.
pub(crate) struct Target {
    pub(crate) path: PathBuf,
    file: File,
}

impl Target {
    pub(crate) fn select(original: &Path) -> std::io::Result<Self> {
        let selected = original.metadata()?;
        let path = original.canonicalize()?;
        let file = File::from(fs::openat2(
            fs::CWD,
            &path,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?);
        if !selected.is_file() || !same_file(&selected, &file.metadata()?) {
            return Err(changed());
        }
        Ok(Self { path, file })
    }

    pub(crate) fn verify(&self) -> std::io::Result<()> {
        if same_file(&self.file.metadata()?, &self.path.symlink_metadata()?) {
            Ok(())
        } else {
            Err(changed())
        }
    }
}

fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    b.is_file() && a.dev() == b.dev() && a.ino() == b.ino()
}

fn changed() -> std::io::Error {
    std::io::Error::other(crate::i18n::tr("file changed during read"))
}

pub(crate) fn lasting(app: &str, paths: &[Target]) -> std::io::Result<Vec<PathBuf>> {
    for target in paths {
        target.verify()?;
    }
    let documents = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()
        .and_then(|runtime| {
            runtime.block_on(async {
                tokio::time::timeout(TIMEOUT, documents(app, paths))
                    .await
                    .ok()?
                    .ok()
            })
        })
        .unwrap_or_default();
    paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let document = documents.get(index).cloned().flatten();
            path.verify()?;
            Ok(document.unwrap_or_else(|| path.path.clone()))
        })
        .collect()
}

async fn documents(app: &str, paths: &[Target]) -> zbus::Result<Vec<Option<PathBuf>>> {
    let bus = zbus::Connection::session().await?;
    let portal = zbus::Proxy::new(&bus, NAME, "/org/freedesktop/portal/documents", NAME).await?;
    let mut mount: Vec<u8> = portal.call("GetMountPoint", &()).await?;
    mount.retain(|byte| *byte != 0);
    let mount = PathBuf::from(OsString::from_vec(mount));
    let mut result = Vec::with_capacity(paths.len());
    for path in paths {
        result.push(document(&portal, &mount, app, path).await.ok().flatten());
    }
    Ok(result)
}

async fn document(
    portal: &zbus::Proxy<'_>,
    mount: &Path,
    app: &str,
    target: &Target,
) -> zbus::Result<Option<PathBuf>> {
    let Some(name) = target.path.file_name() else {
        return Ok(None);
    };
    let file = &target.file;
    let mut access = vec!["read"];
    // rustix 1.1.6 rejects AT_EMPTY_PATH for accessat. This procfs link
    // names the held descriptor even if the original path was replaced.
    let retained = format!("/proc/self/fd/{}", file.as_raw_fd());
    if fs::access(retained, Access::WRITE_OK).is_ok() {
        access.push("write");
    }
    let (ids, _): (Vec<String>, HashMap<String, zbus::zvariant::OwnedValue>) = portal
        .call(
            "AddFull",
            &(
                vec![zbus::zvariant::Fd::from(file)],
                REUSE_EXISTING | PERSISTENT | AS_NEEDED_BY_APP,
                app,
                access,
            ),
        )
        .await?;
    Ok(ids
        .first()
        .filter(|id| !id.is_empty())
        .map(|id| mount.join(id).join(name))
        .filter(|document| document.exists()))
}
