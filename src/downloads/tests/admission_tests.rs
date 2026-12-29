// Admission: portal grants, enqueue, staging, and torrents.

use super::*;

#[test]
fn no_download_is_admitted_or_written_before_a_portal_grant() {
    use enzui_core::portal::PortalResponse;
    use enzui_core::portal::backend::BackendReply;

    let root = TempDir::new("portal-grant-1916");
    let selected = root.0.join("chosen by user.iso");
    let mut backend = MockBackend::new();
    backend.script(BackendReply {
        response: PortalResponse::Success,
        uris: vec![format!("file://{}", selected.display()).replace(' ', "%20")],
    });
    let mut state = ready();
    state.set_destination_backend(Box::new(backend));

    let requested = state
        .request_destination("https://example.invalid/not-the-filename.iso")
        .expect("native picker starts");
    assert_eq!(state.len(), 0, "requesting is not queue admission");
    assert!(!selected.exists(), "opening a picker must not write");
    assert!(state.promote().is_empty(), "no grant means no worker");

    let decisions = state.pump_destinations();
    assert_eq!(decisions.len(), 1);
    assert_eq!(granted_id(&decisions[0]), Some(requested));
    assert!(
        selected.is_file(),
        "the granted name is atomically reserved"
    );
    assert_eq!(state.len(), 1, "the grant admits exactly one queue row");
    let jobs = state.promote();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].destination, selected);
}

#[test]
fn preexisting_unowned_staging_directory_is_never_claimed_or_deleted() {
    let root = TempDir::new("unowned-stage");
    let mut state = ready();
    let mut backend = MockBackend::new();
    backend.script(enzui_core::portal::backend::BackendReply {
        response: enzui_core::portal::PortalResponse::Success,
        uris: vec![format!("file://{}", root.0.display())],
    });
    state.set_destination_backend(Box::new(backend));
    let id = state
        .request_destination("magnet:?xt=urn:btih:abc&dn=../../Documents")
        .unwrap();
    let controlled = root.0.join(".files-app-transfers");
    enzui_core::secure_dir::ensure_private_dir(&controlled).unwrap();
    let session = controlled.join(&state.staging_namespace);
    enzui_core::secure_dir::ensure_private_dir(&session).unwrap();
    let stage = session.join(format!("torrent-{}", id.0));
    enzui_core::secure_dir::ensure_private_dir(&stage).unwrap();
    std::fs::write(stage.join("user-file"), b"must survive").unwrap();
    assert!(
        matches!(state.pump_destinations().as_slice(), [DestinationDecision::Refused(refused, _)] if *refused == id)
    );
    assert_eq!(state.len(), 0);
    assert!(state.promote().is_empty());
    assert!(state.stage_cleanup_job(id, Attempt::FIRST).is_none());
    drop(state);
    assert_eq!(
        std::fs::read(stage.join("user-file")).unwrap(),
        b"must survive"
    );
    assert!(stage.exists());
}

#[cfg(unix)]
#[test]
fn redirected_session_is_rejected_without_writing_outside_the_root() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new("redirect-root");
    let outside = TempDir::new("redirect-outside");
    std::fs::set_permissions(
        &outside.0,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let mut state = ready();
    let mut backend = MockBackend::new();
    backend.script(enzui_core::portal::backend::BackendReply {
        response: enzui_core::portal::PortalResponse::Success,
        uris: vec![format!("file://{}", root.0.display())],
    });
    state.set_destination_backend(Box::new(backend));
    let id = state
        .request_destination("magnet:?xt=urn:btih:abc&dn=safe")
        .unwrap();
    let controlled = root.0.join(".files-app-transfers");
    enzui_core::secure_dir::ensure_private_dir(&controlled).unwrap();
    symlink(&outside.0, controlled.join(&state.staging_namespace)).unwrap();
    assert!(
        matches!(state.pump_destinations().as_slice(), [DestinationDecision::Refused(refused, _)] if *refused == id)
    );
    assert_eq!(state.len(), 0);
    assert!(state.promote().is_empty());
    assert_eq!(std::fs::read_dir(&outside.0).unwrap().count(), 0);
}

#[test]
fn portal_selected_existing_file_is_not_claimed_or_overwritten() {
    use enzui_core::portal::PortalResponse;
    use enzui_core::portal::backend::BackendReply;

    let root = std::env::temp_dir().join(format!("files-http-owned-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let existing = root.join("report.pdf");
    std::fs::write(&existing, b"user content").unwrap();
    let uri = format!("file://{}", existing.display());
    let mut backend = MockBackend::new();
    backend.script(BackendReply {
        response: PortalResponse::Success,
        uris: vec![uri],
    });

    let mut state = ready();
    state.set_destination_backend(Box::new(backend));
    state
        .request_destination("https://example.invalid/report.pdf")
        .unwrap();
    let decisions = state.pump_destinations();

    assert!(matches!(
        decisions.as_slice(),
        [DestinationDecision::Refused(_, _)]
    ));
    assert_eq!(state.len(), 0, "a failed reservation is never enqueued");
    assert_eq!(std::fs::read(&existing).unwrap(), b"user content");
    assert!(state.promote().is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn failed_download_cleanup_refuses_a_replacement_and_retry_requires_a_free_name() {
    use enzui_core::portal::{PortalResponse, backend::BackendReply};
    let root = TempDir::new("download-reservation");
    let path = root.0.join("report.txt");
    let mut backend = MockBackend::new();
    backend.script(BackendReply {
        response: PortalResponse::Success,
        uris: vec![format!("file://{}", path.display())],
    });
    let mut state = ready();
    state.set_destination_backend(Box::new(backend));
    let id = state
        .request_destination("https://example.invalid/report.txt")
        .unwrap();
    state.pump_destinations();
    let job = state.paused_cleanup_job(id).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "replacement").unwrap();
    let _ = job.http_reservation.unwrap().remove_if_reserved();
    state.finish_paused_cleanup(id, job.attempt);
    assert!(!state.reserve_retry(id));
    assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
    std::fs::remove_file(&path).unwrap();
    assert!(state.reserve_retry(id));
    assert_eq!(std::fs::metadata(path).unwrap().len(), 0);
}

#[test]
fn a_corrected_address_replaces_the_failed_download_and_its_message() {
    use crate::{Msg, file_clipboard_tests::dispatch};

    let root = TempDir::new("corrected-address");
    let mut backend = MockBackend::new();
    for name in ["old.txt", "new.txt"] {
        backend.script(BackendReply {
            response: PortalResponse::Success,
            uris: vec![format!("file://{}", root.0.join(name).display())],
        });
    }
    let mut state = ready();
    state.set_destination_backend(Box::new(backend));
    let failed = state
        .request_destination("https://example.invalid/old.txt")
        .unwrap();
    state.pump_destinations();
    let job = state.promote().pop().unwrap();
    let mut app = settle_torrent(
        state,
        &job,
        vec![DownloadEvent::failed(job.id, job.attempt, "refused")],
        TransferOutcome::Failed {
            error: TransferError::Transport {
                category: TransportCategory::Other,
                detail: "refused".into(),
            },
            bytes_on_disk: 0,
        },
    );
    assert!(app.transfer_failure_toast.is_some());

    dispatch(&mut app, Msg::EditDownloadAddress(failed));
    dispatch(&mut app, Msg::EnqueueDownload);
    // The app dialog closes as soon as the native picker opens.
    app.model.shared.downloads.add = None;
    // The returned task would start a real transfer.
    let _ = app.update(Msg::DownloadPortalTick);

    assert_eq!(app.model.shared.downloads.len(), 1);
    assert!(app.model.shared.downloads.banner_error().is_none());
    assert!(app.transfer_failure_toast.is_none());
}
