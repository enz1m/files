// Trash listing: entries, trashinfo scan and admission, deletion.

use super::{
    PermanentDeleteOutcome, admit_shared_trash_uid, current_uid, existing_ancestor,
    permanent_delete_batch_descriptor_bound, permanently_delete, shared_trash_dir_is_valid,
};
use std::fs;
use std::path::{Path, PathBuf};

// One entry currently in the home Trash.
//
// Destructive operations act through the entry's own `retained_root`, so in a
// mixed listing mount-local rows stay operable while home rows refuse; `None` is
// always refused. No `PartialEq`: the retained `Arc<SecureRoot>` has no
// meaningful value equality.
#[derive(Debug, Clone)]
pub(crate) struct TrashEntry {
    // The moved payload, `<trash>/files/NAME`.
    pub(crate) trashed_path: PathBuf,
    // The `.trashinfo` twin, `<trash>/info/NAME.trashinfo`, deleted with the payload.
    pub(crate) info_path: PathBuf,
    // The decoded `Path=` origin, or the trashed path when the info file is missing
    // or malformed.
    pub(crate) original_path: PathBuf,
    // The origin's file name, so `notes.txt.1` in the trash reads as `notes.txt`.
    pub(crate) name: String,
    // The `DeletionDate=` line verbatim, or empty when unknown.
    pub(crate) deletion_date: String,
    // The authority the entry was admitted under; `None` entries are refused by the
    // reducer.
    pub(crate) retained_root: Option<crate::private_data::TrashRootAuthority>,
    // The payload's type, worked out off the UI thread (by name, then by
    // content); empty for a folder.
    pub(crate) mime: String,
}

// One top-level entry captured for a permanent delete of an ordinary selection.
//
// `name` and `is_dir` are snapshotted from the loaded listing when confirmation
// opens; deletion uses only [`path`](Self::path) and never walks the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeleteItem {
    // The selected top-level path; the sole input to deletion.
    pub(crate) path: PathBuf,
    // The lossy-decoded display name, fixed for the open dialog.
    pub(crate) name: String,
    // Whether the entry was a directory when captured; wording only.
    pub(crate) is_dir: bool,
}

// The target captured while the permanent-delete confirmation is up.
//
// Trash deletes are distinct so they also remove the `.trashinfo` twin.
#[derive(Debug, Clone)]
pub(crate) enum DeleteRequest {
    // Files selected in an ordinary directory (`Shift+Delete`).
    Files(Vec<DeleteItem>),
    // One Trash row, or every row for Empty Trash.
    Trash {
        entries: Vec<TrashEntry>,
        empty_all: bool,
    },
}

// Decodes every `%XX` in a URL-escaped `Path=` value back to the original bytes.
//
// Other file managers escape more than `%`, so decoding is not limited to
// [`super::percent_encode_path`]'s output.
fn percent_decode_path(s: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(s).collect();
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

// Maximum retained entries per Trash listing.
pub(crate) const MAX_RETAINED_TRASH_ENTRIES: usize = 4096;

// Maximum directory candidates visited per Trash listing, independent of the
// retained cap so refused candidates cannot extend traversal.
pub(crate) const MAX_CANDIDATES_SCANNED: usize = 8 * 1024;

// Byte cap for the `.trashinfo` twin scanned during listing.
pub(crate) const MAX_LISTED_TRASHINFO_BYTES: usize = 8 * 1024;

// Byte cap for each admitted `Path=` or `DeletionDate=` value.
pub(crate) const MAX_TRASHINFO_FIELD_BYTES: usize = 4096;

// Bounded, path-free outcome of a home-Trash listing scan.
//
// Not `PartialEq`, because [`TrashEntry`] is not.
#[derive(Debug, Clone, Default)]
pub(crate) struct TrashListing {
    // Retained entries, by `deletion_date` then `trashed_path`, both descending.
    // Truncation may precede sorting; see the cap flags.
    pub(crate) entries: Vec<TrashEntry>,
    // The `<trash>/files` directory itself was not readable.
    pub(crate) unavailable: bool,
    // At least one `read_dir` iterator step returned an error.
    pub(crate) iterator_failed: bool,
    // Retention stopped at [`MAX_RETAINED_TRASH_ENTRIES`].
    pub(crate) entry_cap_reached: bool,
    // Traversal stopped at [`MAX_CANDIDATES_SCANNED`].
    pub(crate) candidate_cap_reached: bool,
    // Count of refused `.trashinfo` twins (symlink, non-regular, over cap, altered,
    // malformed). The payload row stays with a fallback name; refused bytes are
    // never modified.
    pub(crate) refused_metadata: usize,
    // Each readable retained payload's kind and size, by trashed path.
    pub(crate) payloads: std::collections::HashMap<PathBuf, TrashPayload>,
}

// What a trashed payload is, for display.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TrashPayload {
    pub(crate) is_dir: bool,
    // A file's size in bytes; `None` for a folder.
    pub(crate) size: Option<u64>,
}

// Reads each listed payload's kind for display; unreadable payloads are omitted.
fn read_payloads(listing: &mut TrashListing) {
    for entry in &listing.entries {
        let Ok(meta) = std::fs::symlink_metadata(&entry.trashed_path) else {
            continue;
        };
        let payload = if meta.is_dir() {
            TrashPayload {
                is_dir: true,
                size: None,
            }
        } else {
            TrashPayload {
                is_dir: false,
                size: Some(meta.len()),
            }
        };
        listing.payloads.insert(entry.trashed_path.clone(), payload);
    }
}

// Parsed fields from one admitted `.trashinfo` twin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TrashInfoFields {
    pub(crate) original_path: PathBuf,
    pub(crate) deletion_date: String,
}

// Why a `.trashinfo` scan refused to admit fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TrashInfoScanError {
    // Path is not a regular file (symlink, FIFO, device, dir, socket).
    NotRegular,
    // Descriptor length exceeds [`MAX_LISTED_TRASHINFO_BYTES`].
    OverCap,
    // Body observed longer or shorter than the admitted descriptor length,
    // or the pathname no longer names the held descriptor.
    Altered,
    // A required field is missing or a value exceeds
    // [`MAX_TRASHINFO_FIELD_BYTES`].
    Malformed,
    // Nofollow open, `fstat`, or `read` failed.
    Unavailable,
}

// Bounded nofollow, nonblocking `.trashinfo` scan.
//
// The length is taken from the descriptor before allocating; a body of another
// length is `Altered`, and the pathname is reverified against the descriptor
// after the read so a replacement cannot publish foreign bytes.
fn scan_admitted_trashinfo_with_topdir(
    info_path: &Path,
    topdir: Option<&Path>,
) -> Result<TrashInfoFields, TrashInfoScanError> {
    use enzui_security::platform;
    use std::os::unix::fs::OpenOptionsExt;
    // `O_NONBLOCK` so a FIFO cannot block `open(2)` before the kind check.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | platform::libc_o_nonblock())
        .open(info_path)
        .map_err(|_| TrashInfoScanError::Unavailable)?;
    scan_open_trashinfo(&file, Some(info_path), topdir)
}

// Descriptor-relative variant: opens `info_name` under the retained info-root fd
// with the same caps and checks, without pathname re-resolution.
fn scan_admitted_trashinfo_at_with_topdir(
    info_root: &enzui_security::secure_dir::SecureRoot,
    info_name: &std::ffi::OsStr,
    topdir: Option<&Path>,
) -> Result<TrashInfoFields, TrashInfoScanError> {
    let file = info_root
        .open_entry_read(info_name)
        .map_err(|_| TrashInfoScanError::Unavailable)?;
    scan_open_trashinfo(&file, None, topdir)
}

fn is_safe_relative_trash_path(path: &Path) -> bool {
    let mut has_component = false;
    for component in path.components() {
        match component {
            std::path::Component::Normal(_) => has_component = true,
            _ => return false,
        }
    }
    has_component
}

// `verify_path` is `Some` for the pathname entry, which must catch a same-length
// replacement; `openat` never re-resolves, so the descriptor entry passes `None`.
pub(super) fn scan_open_trashinfo(
    file: &std::fs::File,
    verify_path: Option<&Path>,
    topdir: Option<&Path>,
) -> Result<TrashInfoFields, TrashInfoScanError> {
    use enzui_security::tempstage as sec_tempstage;
    use std::io::Read;
    let ident =
        crate::journal::InodeIdent::from_file(file).map_err(|_| TrashInfoScanError::Unavailable)?;
    if ident.kind != crate::journal::FileKind::Regular {
        return Err(TrashInfoScanError::NotRegular);
    }
    let admitted_len = file
        .metadata()
        .map_err(|_| TrashInfoScanError::Unavailable)?
        .len();
    if admitted_len > MAX_LISTED_TRASHINFO_BYTES as u64 {
        return Err(TrashInfoScanError::OverCap);
    }
    let admitted_usize = admitted_len as usize;
    if let Some(info_path) = verify_path {
        #[cfg(test)]
        if let Some(action) = scan_fault::take_after_fstat() {
            action(info_path);
        }
        #[cfg(not(test))]
        let _ = info_path;
    }
    let mut bytes = Vec::with_capacity(admitted_usize);
    file.take(admitted_len.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| TrashInfoScanError::Unavailable)?;
    if bytes.len() != admitted_usize {
        return Err(TrashInfoScanError::Altered);
    }
    if let Some(info_path) = verify_path
        && sec_tempstage::verify_path_names_file(file, info_path).is_err()
    {
        return Err(TrashInfoScanError::Altered);
    }

    let mut path_value: Option<String> = None;
    let mut date_value: Option<String> = None;
    for raw_line in bytes.split(|b| *b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if path_value.is_none()
            && let Some(rest) = line.strip_prefix(b"Path=")
        {
            if rest.len() > MAX_TRASHINFO_FIELD_BYTES {
                return Err(TrashInfoScanError::Malformed);
            }
            path_value = Some(String::from_utf8_lossy(rest).into_owned());
        }
        if date_value.is_none()
            && let Some(rest) = line.strip_prefix(b"DeletionDate=")
        {
            if rest.len() > MAX_TRASHINFO_FIELD_BYTES {
                return Err(TrashInfoScanError::Malformed);
            }
            date_value = Some(String::from_utf8_lossy(rest).into_owned());
        }
        if path_value.is_some() && date_value.is_some() {
            break;
        }
    }
    drop(bytes);
    let path_str = path_value.ok_or(TrashInfoScanError::Malformed)?;
    let deletion_date = date_value.unwrap_or_default();
    let decoded = percent_decode_path(&path_str);
    let original_path = if decoded.is_absolute() {
        decoded
    } else if let Some(top) = topdir {
        if !is_safe_relative_trash_path(&decoded) {
            return Err(TrashInfoScanError::Malformed);
        }
        top.join(decoded)
    } else {
        decoded
    };
    Ok(TrashInfoFields {
        original_path,
        deletion_date,
    })
}

// Lists home Trash plus existing mount-local Trash directories on `mount_topdirs`.
#[must_use]
pub(crate) fn list_trash_roots(
    home_data_dir: &Path,
    home_authority: Option<crate::private_data::TrashRootAuthority>,
    mount_topdirs: &[PathBuf],
) -> TrashListing {
    list_trash_roots_with_caps(
        home_data_dir,
        home_authority,
        mount_topdirs,
        MAX_RETAINED_TRASH_ENTRIES,
        MAX_CANDIDATES_SCANNED,
    )
}

// Lists home Trash plus all mounted filesystems' mount-local Trash directories.
#[must_use]
pub(crate) fn list_trash_with_mounts(
    home_data_dir: &Path,
    home_authority: Option<crate::private_data::TrashRootAuthority>,
) -> TrashListing {
    let mount_topdirs = discover_mount_trash_topdirs(home_data_dir);
    list_trash_roots(home_data_dir, home_authority, &mount_topdirs)
}

fn list_trash_roots_with_caps(
    home_data_dir: &Path,
    home_authority: Option<crate::private_data::TrashRootAuthority>,
    mount_topdirs: &[PathBuf],
    entry_cap: usize,
    candidate_cap: usize,
) -> TrashListing {
    let trash = home_data_dir.join("Trash");
    let files = trash.join("files");
    let info = trash.join("info");
    let mut listing = TrashListing::default();
    let mut candidates_scanned: usize = 0;

    if let Some(authority) = home_authority.as_ref() {
        scan_admitted_trash_root_into(
            authority,
            &files,
            &info,
            None,
            entry_cap,
            candidate_cap,
            &mut candidates_scanned,
            &mut listing,
        );
    } else {
        scan_pathname_trash_root_into(
            &files,
            &info,
            None,
            entry_cap,
            candidate_cap,
            &mut candidates_scanned,
            &mut listing,
        );
    }

    let uid = current_uid();
    for topdir in mount_topdirs {
        if listing.entry_cap_reached || listing.candidate_cap_reached {
            break;
        }
        let mut admitted_roots = Vec::with_capacity(2);
        if let Some(shared) = admit_shared_trash_uid(topdir, uid, None, false) {
            admitted_roots.push(shared);
        }
        let user_trash = topdir.join(format!(".Trash-{uid}"));
        if let Some(authority) = try_admit_existing_trash_root(&user_trash, false) {
            admitted_roots.push((user_trash, authority));
        }
        for (trash_dir, authority) in admitted_roots {
            if listing.entry_cap_reached || listing.candidate_cap_reached {
                break;
            }
            let mount_files = trash_dir.join("files");
            let mount_info = trash_dir.join("info");
            scan_admitted_trash_root_into(
                &authority,
                &mount_files,
                &mount_info,
                Some(topdir),
                entry_cap,
                candidate_cap,
                &mut candidates_scanned,
                &mut listing,
            );
        }
    }

    for entry in &mut listing.entries {
        entry.mime = crate::services::file_mime(&entry.trashed_path, &entry.name);
    }
    // Total order: date descending, then trashed path descending.
    listing.entries.sort_by(|a, b| {
        b.deletion_date
            .cmp(&a.deletion_date)
            .then_with(|| b.trashed_path.cmp(&a.trashed_path))
    });
    read_payloads(&mut listing);
    listing
}

fn scan_pathname_trash_root_into(
    files: &Path,
    info: &Path,
    topdir: Option<&Path>,
    entry_cap: usize,
    candidate_cap: usize,
    candidates_scanned: &mut usize,
    listing: &mut TrashListing,
) {
    let Ok(dir) = fs::read_dir(files) else {
        listing.unavailable = true;
        return;
    };
    for entry in dir {
        if *candidates_scanned >= candidate_cap {
            listing.candidate_cap_reached = true;
            break;
        }
        *candidates_scanned = candidates_scanned.saturating_add(1);
        let Ok(dent) = entry else {
            listing.iterator_failed = true;
            continue;
        };
        if listing.entries.len() >= entry_cap {
            listing.entry_cap_reached = true;
            break;
        }
        let trashed_path = dent.path();
        let Some(stem) = trashed_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
        else {
            continue;
        };
        let info_path = info.join(format!("{stem}.trashinfo"));
        match scan_admitted_trashinfo_with_topdir(&info_path, topdir) {
            Ok(fields) => {
                let name = fields
                    .original_path
                    .file_name()
                    .map_or_else(|| stem.clone(), |s| s.to_string_lossy().into_owned());
                listing.entries.push(TrashEntry {
                    trashed_path,
                    info_path,
                    original_path: fields.original_path,
                    name,
                    deletion_date: fields.deletion_date,
                    retained_root: None,
                    mime: String::new(),
                });
            }
            Err(_) => {
                listing.refused_metadata = listing.refused_metadata.saturating_add(1);
                listing.entries.push(TrashEntry {
                    trashed_path: trashed_path.clone(),
                    info_path,
                    original_path: trashed_path,
                    name: stem,
                    deletion_date: String::new(),
                    retained_root: None,
                    mime: String::new(),
                });
            }
        }
    }
}

// Enumerates via `getdents` on the retained `files/` fd and reads each info twin
// through the retained `info/` fd, so a pathname substitution cannot redirect
// either. The produced path strings are display-only; operations use the fds.
#[allow(
    clippy::too_many_arguments,
    reason = "shared caps and output accumulator across home and mount-local roots"
)]
fn scan_admitted_trash_root_into(
    authority: &crate::private_data::TrashRootAuthority,
    files_path_display: &Path,
    info_path_display: &Path,
    topdir: Option<&Path>,
    entry_cap: usize,
    candidate_cap: usize,
    candidates_scanned: &mut usize,
    listing: &mut TrashListing,
) {
    let files_root = authority.files_root();
    let info_root = authority.info_root();
    let Ok(names) = files_root.entry_names() else {
        listing.iterator_failed = true;
        return;
    };
    for stat in names {
        if *candidates_scanned >= candidate_cap {
            listing.candidate_cap_reached = true;
            break;
        }
        *candidates_scanned = candidates_scanned.saturating_add(1);
        if listing.entries.len() >= entry_cap {
            listing.entry_cap_reached = true;
            break;
        }
        let stem_os = stat.name.clone();
        let stem = stem_os.to_string_lossy().into_owned();
        let info_name = std::ffi::OsString::from(format!("{stem}.trashinfo"));
        let trashed_path = files_path_display.join(&stem_os);
        let info_path = info_path_display.join(&info_name);
        match scan_admitted_trashinfo_at_with_topdir(&info_root, &info_name, topdir) {
            Ok(fields) => {
                let name = fields
                    .original_path
                    .file_name()
                    .map_or_else(|| stem.clone(), |s| s.to_string_lossy().into_owned());
                listing.entries.push(TrashEntry {
                    trashed_path,
                    info_path,
                    original_path: fields.original_path,
                    name,
                    deletion_date: fields.deletion_date,
                    retained_root: Some(authority.clone()),
                    mime: String::new(),
                });
            }
            Err(_) => {
                listing.refused_metadata = listing.refused_metadata.saturating_add(1);
                listing.entries.push(TrashEntry {
                    trashed_path: trashed_path.clone(),
                    info_path,
                    original_path: trashed_path,
                    name: stem,
                    deletion_date: String::new(),
                    retained_root: Some(authority.clone()),
                    mime: String::new(),
                });
            }
        }
    }
}

fn is_non_trash_mount(mount: &str, fstype: &str) -> bool {
    if matches!(
        fstype,
        "proc"
            | "sysfs"
            | "devtmpfs"
            | "devpts"
            | "securityfs"
            | "efivarfs"
            | "cgroup"
            | "cgroup2"
            | "pstore"
            | "bpf"
            | "autofs"
            | "hugetlbfs"
            | "tracefs"
            | "debugfs"
            | "configfs"
            | "mqueue"
            | "fusectl"
            | "binfmt_misc"
            | "nsfs"
            | "rpc_pipefs"
            | "fuse.portal"
            | "fuse.gvfsd-fuse"
            | "squashfs"
            | "ramfs"
            | "sockfs"
            | "pipefs"
            | "anon_inodefs"
            | "selinuxfs"
    ) || lacks_trash(fstype)
    {
        return true;
    }
    mount == "/proc"
        || mount.starts_with("/proc/")
        || mount == "/sys"
        || mount.starts_with("/sys/")
        || mount == "/dev"
        || mount.starts_with("/dev/")
        || mount.starts_with("/run/credentials")
        || mount.starts_with("/run/systemd")
}

// Mounts whose server can stop answering and block every call on them.
fn is_network_mount(fstype: &str) -> bool {
    matches!(
        fstype,
        "cifs" | "smb3" | "nfs" | "nfs4" | "sshfs" | "fuse.sshfs"
    )
}

// Filesystems that give a moved file a new inode number, so the Trash could
// not tell its own items from others.
fn lacks_trash(fstype: &str) -> bool {
    matches!(
        fstype,
        "fuse.rclone" | "webdav" | "davfs" | "fuse" | "fuse.davfs2"
    )
}

// Whether items at `path` can only be deleted for good. Asks the mount table
// alone, so a server that does not answer cannot block it.
pub(crate) fn is_without_trash(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string("/proc/mounts") else {
        return false;
    };
    raw.lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace().skip(1);
            let mount = PathBuf::from(crate::services::decode_mount_field(cols.next()?));
            Some((mount, cols.next()?))
        })
        .filter(|(mount, _)| path.starts_with(mount))
        // The last of the mounts on one directory is the visible one.
        .max_by_key(|(mount, _)| mount.components().count())
        .is_some_and(|(_, fstype)| lacks_trash(fstype))
}

// How long the Trash waits for a network location before leaving it out.
const NETWORK_TRASH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

// [`mount_trash`] on its own thread, given up after `NETWORK_TRASH_TIMEOUT`.
// A mount that still holds an earlier thread is not asked again.
fn network_mount_trash(mount: &Path, uid: u32) -> Option<(u64, bool)> {
    use std::time::Instant;
    static ASKED: std::sync::Mutex<Vec<(PathBuf, Instant)>> = std::sync::Mutex::new(Vec::new());
    let asked = || {
        ASKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    let question = (mount.to_path_buf(), Instant::now());
    {
        let mut asked = asked();
        if asked
            .iter()
            .any(|(path, since)| path == mount && since.elapsed() > NETWORK_TRASH_TIMEOUT)
        {
            return None;
        }
        asked.push(question.clone());
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let asking = question.clone();
    let started = std::thread::Builder::new()
        .name("files-trash-probe".to_owned())
        .spawn(move || {
            let found = mount_trash(&asking.0, uid);
            asked().retain(|other| *other != asking);
            let _ = sender.send(found);
        });
    if started.is_err() {
        asked().retain(|other| *other != question);
        return None;
    }
    receiver.recv_timeout(NETWORK_TRASH_TIMEOUT).ok().flatten()
}

// The device of a mount, and whether it holds a Trash directory for `uid`.
fn mount_trash(mount: &Path, uid: u32) -> Option<(u64, bool)> {
    use std::os::unix::fs::MetadataExt;
    let is_dir = |path: PathBuf| fs::symlink_metadata(path).is_ok_and(|md| md.is_dir());
    let dev = fs::metadata(mount).ok()?.dev();
    let found = is_dir(mount.join(format!(".Trash-{uid}")))
        || (shared_trash_dir_is_valid(mount, Some(dev))
            && is_dir(mount.join(".Trash").join(uid.to_string())));
    Some((dev, found))
}

// Discover mounted filesystems distinct from `home_data_dir`'s `st_dev` that
// currently hold an existing mount-local Trash directory for this user.
pub(crate) fn discover_mount_trash_topdirs(home_data_dir: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let Ok(raw) = fs::read_to_string("/proc/mounts") else {
        return Vec::new();
    };
    let uid = current_uid();
    let mut seen_devs = std::collections::HashSet::new();
    if let Some(home_dev) = existing_ancestor(home_data_dir)
        .and_then(|home_ref| fs::metadata(&home_ref).ok())
        .map(|meta| meta.dev())
    {
        seen_devs.insert(home_dev);
    }

    let mut topdirs = Vec::new();
    for line in raw.lines() {
        let mut cols = line.split_whitespace();
        let Some(_source) = cols.next() else { continue };
        let Some(raw_mount) = cols.next() else {
            continue;
        };
        let Some(fstype) = cols.next() else { continue };
        let mount = crate::services::decode_mount_field(raw_mount);
        if is_non_trash_mount(&mount, fstype) {
            continue;
        }
        let mount_path = PathBuf::from(&mount);
        let found = if is_network_mount(fstype) {
            network_mount_trash(&mount_path, uid)
        } else {
            mount_trash(&mount_path, uid)
        };
        let Some((dev, has_trash)) = found else {
            continue;
        };
        if seen_devs.insert(dev) && has_trash {
            topdirs.push(mount_path);
        }
    }
    topdirs
}

// The admitted entries for delete-flow and test callers.
//
// Tries descriptor-bound admission of `<home_data_dir>/Trash`; a hostile root
// (wrong owner, group/world writable, symlinked leaf) falls back to the pathname
// scan, which reports the admission error.
#[cfg(test)]
#[must_use]
pub(crate) fn list_trash(home_data_dir: &Path) -> Vec<TrashEntry> {
    let authority = try_admit_trash_root(&home_data_dir.join("Trash"), true).ok();
    list_trash_roots(home_data_dir, authority, &[]).entries
}

pub(super) fn try_admit_trash_root(
    trash_path: &Path,
    is_home: bool,
) -> Result<crate::private_data::TrashRootAuthority, enzui_security::secure_dir::SecureDirRefusal> {
    let trash = enzui_security::secure_dir::SecureRoot::open(trash_path)?;
    let handles = crate::private_data::TrashRootHandles::from_trash(std::sync::Arc::new(trash))?;
    Ok(if is_home {
        crate::private_data::TrashRootAuthority::Home(handles)
    } else {
        crate::private_data::TrashRootAuthority::MountLocal(handles)
    })
}

// Admits an existing Trash directory without creating missing directories.
pub(crate) fn try_admit_existing_trash_root(
    trash_path: &Path,
    is_home: bool,
) -> Option<crate::private_data::TrashRootAuthority> {
    for dir in [
        trash_path.to_path_buf(),
        trash_path.join("files"),
        trash_path.join("info"),
    ] {
        let md = fs::symlink_metadata(&dir).ok()?;
        if !md.file_type().is_dir() {
            return None;
        }
    }
    let trash = enzui_security::secure_dir::SecureRoot::open(trash_path).ok()?;
    let handles =
        crate::private_data::TrashRootHandles::open_existing(std::sync::Arc::new(trash)).ok()?;
    Some(if is_home {
        crate::private_data::TrashRootAuthority::Home(handles)
    } else {
        crate::private_data::TrashRootAuthority::MountLocal(handles)
    })
}

// Permanently deletes captured Trash entries and their `.trashinfo` twins.
//
// Called only after the confirmation resolves. Entries with `retained_root` use
// [`permanent_delete_batch_descriptor_bound`] (`unlinkat`) so a substituted
// `<trash>` cannot redirect; entries without it use pathname unlink.
pub(crate) fn delete_trash_entries(entries: &[TrashEntry]) -> PermanentDeleteOutcome {
    let (authorized, legacy): (Vec<_>, Vec<_>) = entries
        .iter()
        .cloned()
        .partition(|entry| entry.retained_root.is_some());

    let mut out = permanent_delete_batch_descriptor_bound(&authorized);
    for entry in &legacy {
        match permanently_delete(&entry.trashed_path) {
            Ok(()) => {
                // A failed twin removal does not fail the payload delete.
                let _ = fs::remove_file(&entry.info_path);
                out.deleted.push(entry.trashed_path.clone());
            }
            Err(msg) => out.failed.push((entry.trashed_path.clone(), msg)),
        }
    }
    out
}

// Days an item stays in the home Trash once automatic emptying is on.
pub(crate) const AUTO_EMPTY_DAYS: i64 = 30;

// Entries whose `DeletionDate` lies more than `days` days before `now` (Unix
// seconds). Entries with an unknown or unreadable date, or without a retained
// root, are kept.
fn expired_entries(entries: &[TrashEntry], now: i64, days: i64) -> Vec<TrashEntry> {
    let local = glib::TimeZone::local();
    let cutoff = now.saturating_sub(days.saturating_mul(86_400));
    entries
        .iter()
        .filter(|entry| {
            entry.retained_root.is_some()
                && glib::DateTime::from_iso8601(&entry.deletion_date, Some(&local))
                    .is_ok_and(|date| date.to_unix() < cutoff)
        })
        .cloned()
        .collect()
}

// Permanently deletes home Trash items deleted more than [`AUTO_EMPTY_DAYS`]
// ago. Mount-local Trash directories are left alone.
pub(crate) fn empty_expired(home_data_dir: &Path) -> PermanentDeleteOutcome {
    let Some(authority) = try_admit_existing_trash_root(&home_data_dir.join("Trash"), true) else {
        return PermanentDeleteOutcome::default();
    };
    let Ok(now) = glib::DateTime::now_utc().map(|date| date.to_unix()) else {
        return PermanentDeleteOutcome::default();
    };
    let entries = list_trash_roots(home_data_dir, Some(authority), &[]).entries;
    delete_trash_entries(&expired_entries(&entries, now, AUTO_EMPTY_DAYS))
}

// Test seam firing between `fstat` and `read`; empty in product builds.
#[cfg(test)]
pub(crate) mod scan_fault {
    use std::cell::RefCell;
    use std::path::Path;

    type PathAction = Box<dyn FnOnce(&Path)>;

    thread_local! {
        static AFTER_FSTAT: RefCell<Option<PathAction>> = const { RefCell::new(None) };
    }

    pub(super) fn take_after_fstat() -> Option<PathAction> {
        AFTER_FSTAT.with(|s| s.borrow_mut().take())
    }

    pub(crate) fn clear() {
        AFTER_FSTAT.with(|s| *s.borrow_mut() = None);
    }
}
