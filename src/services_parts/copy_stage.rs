use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use enzui_security::secure_dir::SecureRoot;
use rustix::fs::{CWD, FlockOperation, Mode, OFlags, flock, openat};

use super::publish::{create_private_dir, fsync_dir, remove_copied_stage};

#[derive(serde::Serialize, serde::Deserialize)]
struct StageRecord {
    parent: Vec<u8>,
    parent_id: (u64, u64),
    stage_id: (u64, u64),
}

fn identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

fn journal() -> Option<&'static SecureRoot> {
    static ROOT: OnceLock<Option<SecureRoot>> = OnceLock::new();
    ROOT.get_or_init(|| SecureRoot::open(&dirs::state_dir()?.join("enzim-files/copy-stages")).ok())
        .as_ref()
}

// Runs at the start and whenever a drive is mounted: a drive pulled out during a
// copy still holds the unfinished part when it comes back.
pub(crate) fn recover_copy_stages() {
    if let Some(root) = journal() {
        recover(root, None);
    }
}

fn directory(path: &Path) -> io::Result<File> {
    openat(
        CWD,
        path,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(io::Error::from)
}

pub(crate) fn is_stage_path(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(is_stage_name)
}

fn is_stage_name(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".files-app-stage.")
}

// FAT and exFAT number files anew whenever the drive is connected, and a share
// gets another device number.
fn renumbers_files(directory: &File) -> bool {
    const EXFAT_SUPER_MAGIC: rustix::fs::FsWord = 0x2011_bab0;
    rustix::fs::fstatfs(directory).is_ok_and(|fs| {
        fs.f_type == libc::MSDOS_SUPER_MAGIC as rustix::fs::FsWord
            || fs.f_type == EXFAT_SUPER_MAGIC
            || matches!(fs.f_type as u32, 0xff53_4d42 | 0xfe53_4d42)
    })
}

fn cleanup(parent: &File, name: &OsStr, stage_id: Option<(u64, u64)>) -> io::Result<()> {
    let path = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd())).join(name);
    match path.symlink_metadata() {
        Ok(metadata)
            if metadata.is_dir() && stage_id.is_none_or(|id| identity(&metadata) == id) =>
        {
            if name
                .as_encoded_bytes()
                .starts_with(b".files-app-stage.batch.")
            {
                // A share can acquire unrelated entries even inside a private stage.
                std::fs::remove_dir(&path)
            } else {
                remove_copied_stage(&path)
            }
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

// Only a private receipt authorizes recovery, and a live copy holds its lock.
pub(super) fn visit(parent: &Path) {
    if let Some(root) = journal() {
        recover(root, Some(parent));
    }
}

fn recover(root: &SecureRoot, visit: Option<&Path>) {
    let Ok(entries) = root.entry_names() else {
        return;
    };
    for entry in entries {
        let name = &entry.name;
        if !is_stage_name(name)
            || (visit.is_some()
                && !name
                    .as_encoded_bytes()
                    .starts_with(b".files-app-stage.batch."))
        {
            continue;
        }
        let Ok(file) = root.open_entry_read(name) else {
            continue;
        };
        let Ok(metadata) = file.metadata() else {
            continue;
        };
        if !metadata.is_file() || flock(&file, FlockOperation::NonBlockingLockExclusive).is_err() {
            continue;
        }
        let mut bytes = Vec::new();
        if (&file)
            .take(3 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        let mut lines = bytes.splitn(2, |b| *b == b'\n');
        let Ok(record) = serde_json::from_slice::<StageRecord>(lines.next().unwrap_or_default())
        else {
            continue;
        };
        let path = PathBuf::from(OsString::from_vec(record.parent));
        if !path.is_absolute() || visit.is_some_and(|p| p != path) {
            continue;
        }
        let Ok(parent) = directory(&path) else {
            continue;
        };
        if let Some(plan) = lines.next()
            && (!name
                .as_encoded_bytes()
                .starts_with(b".files-app-stage.batch.")
                || !parent
                    .metadata()
                    .is_ok_and(|m| m.ino() == record.parent_id.1)
                || super::publish::replacements::recover(&parent, name, record.stage_id.1, plan)
                    .is_err())
        {
            continue;
        }
        // The recorded name is unique to its copy, so it stands in for a lost number.
        let renumbered = renumbers_files(&parent);
        if (renumbered
            || parent
                .metadata()
                .is_ok_and(|metadata| identity(&metadata) == record.parent_id))
            && cleanup(&parent, name, (!renumbered).then_some(record.stage_id)).is_ok()
        {
            let _ = root.unlink_entry_if_identity(name, identity(&metadata));
        }
    }
}

struct Receipt<'a> {
    root: &'a SecureRoot,
    file: File,
}

impl<'a> Receipt<'a> {
    fn write(root: &'a SecureRoot, name: &OsStr, record: &StageRecord) -> io::Result<Self> {
        let mut file = root.create_entry_private(name)?;
        let result = (|| {
            flock(&file, FlockOperation::LockExclusive)?;
            file.write_all(&serde_json::to_vec(record)?)?;
            file.sync_all()?;
            fsync_dir(root.path())
        })();
        if let Err(err) = result {
            let _ = root.unlink_entry(name);
            return Err(err);
        }
        Ok(Self { root, file })
    }

    fn remove(&self, name: &OsStr) {
        if let Ok(metadata) = self.file.metadata() {
            let _ = self
                .root
                .unlink_entry_if_identity(name, identity(&metadata));
        }
    }
}

pub(crate) struct CopyStage {
    entry: PathBuf,
    owner: Option<StageOwner>,
}

struct StageOwner {
    parent: File,
    name: OsString,
    stage_id: (u64, u64),
    receipt: Option<Receipt<'static>>,
    pending: bool,
    owned: Vec<(PathBuf, u64)>,
}

impl CopyStage {
    pub(super) fn create(path: PathBuf) -> io::Result<Self> {
        let root = journal();
        let parent_path = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        let name = path
            .file_name()
            .ok_or(io::ErrorKind::InvalidInput)?
            .to_os_string();
        let parent = directory(&parent_path)?;
        let local = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd())).join(&name);
        create_private_dir(&local)?;
        let stage_id = identity(&local.symlink_metadata()?);
        let receipt = root.and_then(|root| {
            let record = StageRecord {
                parent: parent_path.as_os_str().as_encoded_bytes().to_vec(),
                parent_id: identity(&parent.metadata().ok()?),
                stage_id,
            };
            Receipt::write(root, &name, &record).ok()
        });
        Ok(Self {
            entry: local.join("entry"),
            owner: Some(StageOwner {
                parent,
                name,
                stage_id,
                receipt,
                pending: false,
                owned: Vec::new(),
            }),
        })
    }

    pub(super) fn track(&mut self, path: PathBuf, file: &File) -> io::Result<u64> {
        let ino = file.metadata()?.ino();
        let owner = self.owner.as_mut().ok_or(io::ErrorKind::Unsupported)?;
        owner.owned.push((path, ino));
        Ok(ino)
    }

    // A second line protects the stage from ordinary cleanup, including by
    // older Files versions which expect a single JSON value.
    pub(super) fn protect(&mut self, plan: &[u8]) -> io::Result<()> {
        let owner = self.owner.as_mut().ok_or(io::ErrorKind::Unsupported)?;
        let file = &mut owner
            .receipt
            .as_mut()
            .ok_or(io::ErrorKind::Unsupported)?
            .file;
        file.write_all(b"\n")?;
        file.write_all(plan)?;
        file.sync_all()?;
        owner.pending = true;
        Ok(())
    }

    pub(super) fn release(&mut self, published: usize) {
        if let Some(owner) = self.owner.as_mut() {
            // Numbered files follow the markers in creation order.
            owner.owned.retain(|(path, _)| {
                !path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .and_then(|n| n.parse::<usize>().ok())
                    .is_some_and(|i| i < published)
            });
            owner.pending = false;
        }
    }

    pub(super) fn verify_destination_parent(&self, dst: &Path) -> io::Result<()> {
        if let Some(owner) = &self.owner {
            let path = dst
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            if identity(&path.metadata()?) != identity(&owner.parent.metadata()?) {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
        }
        Ok(())
    }

    pub(super) fn for_override(entry: PathBuf) -> Self {
        Self { entry, owner: None }
    }
}

impl std::ops::Deref for CopyStage {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.entry
    }
}

impl Drop for StageOwner {
    fn drop(&mut self) {
        if self.pending {
            return;
        }
        if !self.owned.is_empty() {
            let path = PathBuf::from(format!("/proc/self/fd/{}", self.parent.as_raw_fd()))
                .join(&self.name);
            let Ok(handle) = directory(&path) else { return };
            if !handle
                .metadata()
                .is_ok_and(|m| identity(&m) == self.stage_id)
            {
                return;
            }
            let dir = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
            for (file, ino) in &self.owned {
                let Some(name) = file.file_name() else {
                    continue;
                };
                let path = dir.join(name);
                if path
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.ino() == *ino)
                {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        if cleanup(&self.parent, &self.name, Some(self.stage_id)).is_ok()
            && let Some(receipt) = &self.receipt
        {
            receipt.remove(&self.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_removes_only_unlocked_recorded_stages_with_matching_identity() {
        let root = tempfile::tempdir().unwrap();
        let authority = SecureRoot::open(&root.path().join("receipts")).unwrap();
        let parent = root.path().canonicalize().unwrap();
        let parent_id = identity(&parent.metadata().unwrap());
        let stale = OsStr::new(".files-app-stage.stale");
        let live = OsStr::new(".files-app-stage.live");
        let substituted = OsStr::new(".files-app-stage.substituted");
        let unrecorded = OsStr::new(".files-app-stage.unrecorded");

        let register = |name| {
            let path = parent.join(name);
            create_private_dir(&path).unwrap();
            std::fs::write(path.join("entry"), b"staged").unwrap();
            Receipt::write(
                &authority,
                name,
                &StageRecord {
                    parent: parent.as_os_str().as_encoded_bytes().to_vec(),
                    parent_id,
                    stage_id: identity(&path.symlink_metadata().unwrap()),
                },
            )
            .unwrap()
        };
        drop(register(stale));
        let active = register(live);
        drop(register(substituted));
        std::fs::rename(parent.join(substituted), parent.join("moved")).unwrap();
        create_private_dir(&parent.join(substituted)).unwrap();
        create_private_dir(&parent.join(unrecorded)).unwrap();

        recover(&authority, None);

        assert!(!parent.join(stale).exists());
        assert_eq!(
            std::fs::read(parent.join(live).join("entry")).unwrap(),
            b"staged"
        );
        assert!(parent.join(substituted).is_dir());
        assert!(parent.join(unrecorded).is_dir());
        assert_eq!(
            std::fs::read(parent.join("moved/entry")).unwrap(),
            b"staged"
        );
        drop(active);
    }
}
