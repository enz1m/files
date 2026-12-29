// Properties dialog and recursive search.

use super::*;

// Reads the Properties snapshot for `path`.
//
// A directory's `size_text` is an em dash; the reducer runs
// [`recursive_folder_size`] on a background thread.
pub(crate) fn build_properties(path: &Path) -> Result<PropertiesInfo, String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let md = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    let is_symlink = md.file_type().is_symlink();
    let target_md = if is_symlink {
        std::fs::metadata(path).ok()
    } else {
        None
    };
    let is_dir = md.is_dir() || target_md.as_ref().is_some_and(std::fs::Metadata::is_dir);

    let (kind_label, icon, size_bytes, mime_type) = if is_dir {
        (
            crate::i18n::tr("Folder").to_owned(),
            "folder".to_owned(),
            0,
            "inode/directory".to_owned(),
        )
    } else if is_symlink {
        (
            crate::i18n::tr("Link").to_owned(),
            "link".to_owned(),
            md.len(),
            "inode/symlink".to_owned(),
        )
    } else {
        // The same type the listing shows: by name, then by content.
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mime = super::file_mime(path, &name);
        (
            EntryKind::File.label(&mime),
            "file".to_owned(),
            md.len(),
            mime,
        )
    };

    let link_target = if is_symlink {
        std::fs::read_link(path)
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };

    let size_text = if is_dir {
        "\u{2014}".to_owned()
    } else {
        format_bytes(size_bytes)
    };

    let modified_text = md.modified().ok().map(format_time).unwrap_or_default();
    let accessed_text = md.accessed().ok().map(format_time).unwrap_or_default();

    let owner = lookup_user(md.uid());
    let group = lookup_group(md.gid());

    let content_summary = if is_dir {
        summarize_directory(path)
    } else {
        String::new()
    };

    let name = path.file_name().and_then(|n| n.to_str()).map_or_else(
        || path.display().to_string(),
        std::borrow::ToOwned::to_owned,
    );

    let mut info = PropertiesInfo {
        path: path.to_path_buf(),
        local: true,
        editable: (md.is_file() || md.is_dir()) && md.uid() == crate::trash::current_uid(),
        special: md.mode() & 0o7000 != 0
            || !matches!(
                rustix::fs::lgetxattr(path, "system.posix_acl_access", &mut [0u8; 1][..]),
                Err(rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP)
            ),
        selection: Vec::new(),
        name,
        kind_label,
        icon,
        size_bytes,
        size_text,
        modified: md.modified().ok(),
        modified_text,
        accessed_text,
        owner,
        group,
        is_symlink,
        link_target,
        content_summary,
        mime_type,
        recursive_size_text: String::new(),
        owner_read: false,
        owner_write: false,
        owner_exec: false,
        group_read: false,
        group_write: false,
        group_exec: false,
        other_read: false,
        other_write: false,
        other_exec: false,
        // Placeholder; `set_mode_bits` sets it below.
        baseline_mode: 0,
    };
    // Also stamps `baseline_mode`, so `Model::permissions_dirty` starts clean.
    info.set_mode_bits(md.permissions().mode());
    Ok(info)
}

// Applies the nine permission bits in `info` to `info.path` with `chmod(2)`,
// preserving setuid, setgid and sticky.
pub(crate) fn apply_permissions(info: &PropertiesInfo) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = info.mode_bits();
    let cur = std::fs::symlink_metadata(&info.path)
        .map_err(|e| e.to_string())?
        .permissions()
        .mode();
    let full = (cur & 0o7000) | mode;
    std::fs::set_permissions(&info.path, std::fs::Permissions::from_mode(full))
        .map_err(|e| e.to_string())
}

// Direct-children summary, "X files, Y folders" without a zero part, from one
// `read_dir`.
pub(super) fn summarize_directory(path: &Path) -> String {
    let mut files = 0usize;
    let mut dirs = 0usize;
    if let Ok(rd) = std::fs::read_dir(path) {
        for dent in rd.flatten() {
            if dent.file_type().is_ok_and(|ft| ft.is_dir()) {
                dirs += 1;
            } else {
                files += 1;
            }
        }
    }
    let files_text = crate::i18n::count("files-file-count", files as u64);
    let folders_text = crate::i18n::count("files-folder-count", dirs as u64);
    match (files, dirs) {
        (_, 0) => files_text,
        (0, _) => folders_text,
        _ => crate::i18n::format(
            "files-folder-contents",
            &[("files", files_text), ("folders", folders_text)],
        ),
    }
}

// Recursively sums the size and count of everything under `path`, excluding the
// root, as `(total_bytes, item_count)`.
//
// Uses [`crate::folder_size::walk`], which does not follow symlinks. Slow on deep
// trees; run it off the reducer.
pub(crate) fn recursive_folder_size(path: &Path) -> (u64, usize) {
    let never = std::sync::atomic::AtomicBool::new(false);
    let tally = crate::folder_size::walk(path, &never, |_| {}).unwrap_or_default();
    (
        tally.bytes,
        usize::try_from(tally.items).unwrap_or(usize::MAX),
    )
}

// The most hits one recursive search reports; the walk stops there.
pub(crate) const MAX_SEARCH_HITS: usize = 5000;
// Hits are handed over in batches of this size, or sooner once
// `SEARCH_BATCH_INTERVAL` has passed, so the first matches show while the
// walk continues.
const SEARCH_BATCH: usize = 64;
const SEARCH_BATCH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);

// The mount a path is on, without following a final symlink or triggering an
// automount. `None` on kernels without `STATX_MNT_ID`.
fn mount_id(path: &Path) -> Option<u64> {
    use rustix::fs::{AtFlags, StatxFlags};
    let stat = rustix::fs::statx(
        rustix::fs::CWD,
        path,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
        StatxFlags::MNT_ID,
    )
    .ok()?;
    (StatxFlags::from_bits_retain(stat.stx_mask) & StatxFlags::MNT_ID == StatxFlags::MNT_ID)
        .then_some(stat.stx_mnt_id)
}

// Walks the subtree under `root` breadth-first, handing every entry whose name
// contains `needle` (case-insensitively) to `emit` in batches; the
// `SearchScope::Everywhere` walk. Returns how many hits it reported.
//
// Symlinks are matched by name but never followed, so link cycles cannot
// loop. The walk stays on `root`'s mount: a filesystem mounted below it
// (`/proc` under `/`, a share or a USB drive under `$HOME`) is matched by name
// but not entered, while Btrfs subvolumes of the same mount are. Hidden
// entries are skipped, and hidden folders not entered, unless
// `include_hidden`. Stops after [`MAX_SEARCH_HITS`], once `cancelled` turns
// true, or when `emit` returns false. An empty `needle` reports nothing. Must
// run off the reducer.
pub(crate) fn recursive_search(
    root: &Path,
    needle: &str,
    include_hidden: bool,
    cancelled: &dyn Fn() -> bool,
    emit: &mut dyn FnMut(Vec<FileEntry>) -> bool,
) -> usize {
    use std::os::unix::fs::MetadataExt;
    let needle = needle.to_lowercase();
    if needle.is_empty() {
        return 0;
    }
    let root_mount = mount_id(root);
    let root_device = root.metadata().map(|metadata| metadata.dev()).ok();
    let same_mount = |path: &Path, md: &std::fs::Metadata| match root_mount {
        Some(root_mount) => mount_id(path) == Some(root_mount),
        None => root_device.is_none_or(|device| md.dev() == device),
    };
    let mut reported = 0;
    let mut batch: Vec<FileEntry> = Vec::new();
    let mut batch_limit = SEARCH_BATCH;
    let mut last_emit = std::time::Instant::now();
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    'walk: while let Some(dir) = queue.pop_front() {
        if cancelled() {
            return reported;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for dent in rd.flatten() {
            if cancelled() {
                return reported;
            }
            let filename = dent.file_name();
            let name = filename.to_string_lossy();
            if !include_hidden && name.starts_with('.') {
                continue;
            }
            let matches = name.to_lowercase().contains(&needle);
            if matches || dent.file_type().map_or(true, |kind| kind.is_dir()) {
                let path = dent.path();
                let Ok(md) = path.symlink_metadata() else {
                    continue;
                };
                if md.file_type().is_dir() && same_mount(&path, &md) {
                    queue.push_back(path.clone());
                }
                if matches && let Ok(entry) = entry_with_metadata(path, md) {
                    batch.push(entry);
                    reported += 1;
                    if reported >= MAX_SEARCH_HITS {
                        break 'walk;
                    }
                }
            }
            if !batch.is_empty()
                && (batch.len() >= batch_limit || last_emit.elapsed() >= SEARCH_BATCH_INTERVAL)
            {
                if !emit(std::mem::take(&mut batch)) {
                    return reported;
                }
                // Keep the first response small and amortise rebuilding the index.
                batch_limit = (batch_limit * 2).min(MAX_SEARCH_HITS);
                last_emit = std::time::Instant::now();
            }
        }
    }
    if !batch.is_empty() && !cancelled() {
        emit(batch);
    }
    reported
}

#[allow(unsafe_code, reason = "libc getpwuid_r FFI")]
fn lookup_user(uid: u32) -> String {
    use std::ffi::CStr;
    let mut buf = [0i8; 1024];
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::zeroed();
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: owned buffers of the correct sizes; `result` is checked before
    // `pwd` is read, and `getpwuid_r` is thread-safe.
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            pwd.as_mut_ptr(),
            buf.as_mut_ptr() as *mut _,
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() {
        return uid.to_string();
    }
    // SAFETY: successful getpwuid_r initialized pwd and its output pointers.
    let pwd = unsafe { pwd.assume_init() };
    // SAFETY: pw_name is NUL-terminated within the still-live lookup buffer.
    let name = unsafe { CStr::from_ptr(pwd.pw_name) };
    name.to_string_lossy().into_owned()
}

#[allow(unsafe_code, reason = "libc getgrgid_r FFI")]
fn lookup_group(gid: u32) -> String {
    use std::ffi::CStr;
    let mut buf = [0i8; 1024];
    let mut grp = std::mem::MaybeUninit::<libc::group>::zeroed();
    let mut result: *mut libc::group = std::ptr::null_mut();
    // SAFETY: as `lookup_user`.
    let rc = unsafe {
        libc::getgrgid_r(
            gid,
            grp.as_mut_ptr(),
            buf.as_mut_ptr() as *mut _,
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() {
        return gid.to_string();
    }
    // SAFETY: successful getgrgid_r initialized grp and its output pointers.
    let grp = unsafe { grp.assume_init() };
    // SAFETY: gr_name is NUL-terminated within the still-live lookup buffer.
    let name = unsafe { CStr::from_ptr(grp.gr_name) };
    name.to_string_lossy().into_owned()
}
