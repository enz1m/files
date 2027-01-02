use super::*;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

fn lost_access(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(
            libc::EAGAIN
                | libc::EROFS
                | libc::EACCES
                | libc::EPERM
                | libc::EIO
                | libc::ESTALE
                | libc::EREMCHG
                | libc::ETIMEDOUT
                | libc::ENOTCONN
                | libc::EHOSTDOWN
                | libc::EHOSTUNREACH
                | libc::ENETDOWN
                | libc::ENETUNREACH
                | libc::ECONNRESET
        )
    )
}

// Only one writer checks the share while the rest wait.
fn recover<T>(
    progress: &CopyProgress<'_>,
    mut error: io::Error,
    mut start: Instant,
    mut check: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let share = &progress.share;
    loop {
        progress.check()?;
        if share.paused() {
            start = Instant::now();
        } else if let Ok(_guard) = share.probe.try_lock() {
            share.writing.store(true, Relaxed);
            if start.elapsed() >= Duration::from_secs(180) {
                *share.error() = Some(transfer_error(error));
                progress.wait(true);
                while share.paused() {
                    progress.check()?;
                    std::thread::sleep(Duration::from_millis(100));
                }
                start = Instant::now();
                progress.wait(true);
            } else {
                progress.wait(true);
                for _ in 0..30 {
                    progress.check()?;
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            progress.check()?;
            match check() {
                Err(next) if lost_access(&next) => error = next,
                result => {
                    share.writing.store(false, Relaxed);
                    progress.wait(false);
                    return result;
                }
            }
            continue;
        }
        progress.wait(true);
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(super) fn create(dst: &Path, progress: &CopyProgress<'_>) -> io::Result<std::fs::File> {
    match new_copy_file(dst) {
        Ok(file) => {
            progress.share.accepted.store(true, Relaxed);
            Ok(file)
        }
        Err(error)
            if progress.share.network.load(Relaxed)
                && progress.share.accepted.load(Relaxed)
                && lost_access(&error) =>
        {
            recover(progress, error, Instant::now(), || new_copy_file(dst))
        }
        result => result,
    }
}

pub(super) fn interrupted_write(progress: &CopyProgress<'_>, error: &io::Error) -> bool {
    progress.share.network.load(Relaxed) && lost_access(error)
}

// Keep the handle if access disappears between creating and removing the probe.
fn check_write(path: &Path, probe: &mut Option<std::fs::File>) -> io::Result<()> {
    let file = match probe {
        Some(file) => file,
        None => probe.insert(new_copy_file(path)?),
    };
    enzui_security::tempstage::remove_if_path_names_file(path, file)?;
    *probe = None;
    Ok(())
}

pub(super) fn wait_for_access(progress: &CopyProgress<'_>, dst: &Path) -> io::Result<bool> {
    let probe = marker_sibling(dst, "files-write")?;
    let mut held = None;
    let mut check = || check_write(&probe, &mut held);
    // A source read can also return EIO. Wait only if the destination
    // itself refused a write.
    match check() {
        Err(error) if lost_access(&error) => recover(progress, error, Instant::now(), check)?,
        _ => return Ok(false),
    }
    Ok(true)
}

#[test]
fn an_expired_wait_checks_again_only_on_retry() {
    use std::cell::Cell;
    let cancelled = Cell::new(false);
    let cancel = || cancelled.get();
    let mut tick = || {};
    let mut progress = CopyProgress::new(Some(&cancel), &mut tick);
    let share = std::sync::Arc::clone(&progress.share);
    for code in [
        libc::EAGAIN,
        libc::EHOSTDOWN,
        libc::ETIMEDOUT,
        libc::ENOTCONN,
    ] {
        assert!(lost_access(&io::Error::from_raw_os_error(code)));
    }
    assert!(!lost_access(&io::Error::from_raw_os_error(libc::ENOSPC)));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("probe");
    let mut held = Some(new_copy_file(&path).unwrap());
    std::fs::rename(&path, dir.path().join("mine")).unwrap();
    std::fs::write(&path, b"other").unwrap();
    assert!(check_write(&path, &mut held).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"other");
    std::fs::rename(dir.path().join("mine"), &path).unwrap();
    check_write(&path, &mut held).unwrap();
    assert!(!path.exists());
    let expired = || Instant::now() - Duration::from_secs(181);
    let denied = || io::Error::from_raw_os_error(libc::EACCES);
    let probes = Cell::new(0);
    let check = || {
        probes.set(probes.get() + 1);
        Ok(())
    };
    let retry = |waiting| {
        if waiting && share.paused() {
            assert_eq!(probes.get(), 0);
            share.error.lock().unwrap().take();
        }
    };
    progress.waiting = Some(&retry);
    recover(&progress, denied(), expired(), check).unwrap();
    assert_eq!(probes.get(), 1);
    let stop = |_| cancelled.set(share.paused());
    progress.waiting = Some(&stop);
    let err = recover(&progress, denied(), expired(), check).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(probes.get(), 1);
}
