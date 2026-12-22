// Publication, fixtures, and transfer processes.

use super::*;

#[test]
fn torrent_publication_size_budget_refuses_before_moving_any_entry() {
    let root = TempDir::new("stage-size-budget");
    let (_state, job) = granted_torrent(&root.0, "budget.torrent");
    let mut path = job.destination.clone();
    for _ in 0..=PUBLISH_MAX_DEPTH {
        path.push("d");
        std::fs::create_dir(&path).unwrap();
    }
    std::fs::write(path.join("payload"), b"kept").unwrap();
    assert!(publish_owned_payload(&job).is_err());
    assert_eq!(std::fs::read(path.join("payload")).unwrap(), b"kept");
    assert!(
        !root.0.join("d").exists(),
        "unmeasured payload must not be published"
    );
    assert!(
        job.torrent_shared_stage
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .is_some()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn cancelling_a_running_transfer_reaps_before_reducer_stage_cleanup() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let program = fixture_backend_path();
    assert!(crate::exe_resolver::is_executable_file(&program));
    let dir = TempDir::new("reap-on-drop");
    let (state, job) = granted_torrent(&dir.0, "running.torrent");
    let stage = job.destination.clone();
    let control = job.control.clone();
    let (outcome_tx, outcome_rx) = mpsc::channel();
    let (live_tx, live_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let program = job.backend_program.clone();
        let mut events = Vec::new();
        let outcome = run_aria2_torrent_with_program(
            &job,
            &program,
            |event| events.push(event),
            |_: TorrentTelemetry| {
                let _ = live_tx.send(());
            },
        );
        let _ = outcome_tx.send((job, events, outcome));
    });

    // Only cancel once the backend is provably running.
    live_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the running fixture must emit a live sample before cancel");

    let start = Instant::now();
    control.cancel();
    let (job, events, outcome) = outcome_rx.recv_timeout(Duration::from_secs(5)).expect(
        "cancel must terminate the held-open backend promptly — a timeout \
         means the process group was NOT reaped and would orphan on exit",
    );
    let elapsed = start.elapsed();
    worker.join().unwrap();

    assert!(
        matches!(outcome, TransferOutcome::Cancelled { .. }),
        "a cancelled transfer must report Cancelled, got {outcome:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "reap-on-cancel took {elapsed:?}; the backend was waited out, not killed"
    );
    assert!(
        stage.exists(),
        "worker completion does not discard the cleanup capability"
    );
    let app = settle_torrent(state, &job, events, outcome);
    assert!(
        !stage.exists(),
        "the reducer must clean this owned attempt stage"
    );
    assert!(!app.model.shared.downloads.has_unresolved_cleanup(job.id));
}
