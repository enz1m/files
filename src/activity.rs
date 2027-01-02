use enzui_core::operation_activity::{
    Activity, ActivityCenter, ActivityControl, ActivityKey, ActivityKind, ActivityProgress,
    Generation, ProviderId, PublishOutcome, TerminalOutcome,
};

pub(crate) const FILES: ProviderId = ProviderId("files");
pub(crate) const RESTORE_TRASH: ActivityKind = ActivityKind::Other("Restoring");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FileActivity {
    pub(crate) key: ActivityKey,
    pub(crate) generation: Generation,
}

pub(crate) fn start(
    center: &mut ActivityCenter,
    next_id: &mut u64,
    kind: ActivityKind,
    label: impl Into<String>,
    items: usize,
    now_ms: u64,
) -> FileActivity {
    let activity = FileActivity {
        key: ActivityKey::new(FILES.0, *next_id),
        generation: Generation::FIRST,
    };
    *next_id = (*next_id).saturating_add(1);
    let outcome = center.publish(
        Activity::new(activity.key, kind, label)
            .generation(activity.generation)
            .progress(ActivityProgress::Items {
                done: 0,
                total: Some(items as u64),
            }),
        now_ms,
    );
    debug_assert!(
        matches!(outcome, PublishOutcome::Added),
        "new operation key must publish exactly one activity"
    );
    activity
}

pub(crate) fn finish(
    center: &mut ActivityCenter,
    activity: FileActivity,
    completed_items: u64,
    outcome: TerminalOutcome,
    detail: impl Into<String>,
    now_ms: u64,
) -> PublishOutcome {
    // The center does not force failed or cancelled rows to 100%, so partial work
    // stays truthful while the row lingers.
    if let Some(row) = center.get(activity.key).cloned() {
        let progress = match row.progress {
            ActivityProgress::Items { total, .. } => ActivityProgress::Items {
                done: completed_items,
                total,
            },
            other => other,
        };
        let _ = center.publish(row.detail(detail).progress(progress), now_ms);
    }
    center.finish(activity.key, activity.generation, outcome, now_ms)
}

pub(crate) fn offer_cancel(center: &mut ActivityCenter, activity: FileActivity, now_ms: u64) {
    if let Some(row) = center.get(activity.key).cloned() {
        let _ = center.publish(row.controls([ActivityControl::Cancel]), now_ms);
    }
}

pub(crate) type PasteUpdates = iced::futures::channel::mpsc::UnboundedSender<Option<f32>>;

#[derive(Default)]
pub(crate) struct ShareWait {
    pub(crate) read_timeout: std::sync::atomic::AtomicBool,
    pub(crate) network: std::sync::atomic::AtomicBool,
    pub(crate) accepted: std::sync::atomic::AtomicBool,
    pub(crate) probe: std::sync::Mutex<()>,
    pub(crate) writing: std::sync::atomic::AtomicBool,
    pub(crate) error: std::sync::Mutex<Option<String>>,
    pub(crate) folder: String,
}

impl ShareWait {
    pub(crate) fn error(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn paused(&self) -> bool {
        self.error().is_some()
    }

    pub(crate) fn show(&self, center: &mut ActivityCenter, key: ActivityKey, now: u64) {
        use ActivityControl::{Cancel, Retry};
        let Some(mut row) = center.get(key).cloned() else {
            return;
        };
        let error = self.error().clone();
        let paused = error.is_some();
        let folder = ("folder", self.folder.clone());
        row.detail = if let Some(error) = error {
            Some(crate::i18n::format(
                "files-share-check",
                &[folder, ("error", error)],
            ))
        } else if self.writing.load(std::sync::atomic::Ordering::Relaxed) {
            Some(crate::i18n::format("files-share-wait", &[folder]))
        } else {
            None
        };
        row.controls = if paused {
            vec![Retry, Cancel]
        } else {
            vec![Cancel]
        };
        let _ = center.publish(row, now);
    }
}
