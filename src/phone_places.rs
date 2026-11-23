//! Phone: the desktop sidebar (bookmarks, places, drives, network) as its own page

use std::sync::atomic::{AtomicBool, Ordering};

static OPEN: AtomicBool = AtomicBool::new(false);

pub(crate) fn open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

pub(crate) fn set_open(on: bool) {
    OPEN.store(on, Ordering::Relaxed);
}
