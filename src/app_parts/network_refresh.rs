// Changes made on a server or by another computer raise no inotify events, so
// a folder on a network filesystem is asked for its modification time.

use std::time::{Duration, Instant};

const SHORTEST_WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
// How long a window that lost the focus is still kept up to date.
const UNFOCUSED_FOR: Duration = Duration::from_secs(60);

pub(crate) struct NetworkRefresh {
    // Unknown until the folder's first check.
    network: Option<bool>,
    asking: bool,
    wait: Duration,
    unfocused: Option<Instant>,
}

impl NetworkRefresh {
    // A window can open without the focus, and then no event says so.
    pub(crate) fn new() -> Self {
        Self {
            network: None,
            asking: false,
            wait: SHORTEST_WAIT,
            unfocused: Some(Instant::now()),
        }
    }

    pub(crate) fn folder_changed(&mut self) {
        self.network = None;
        self.asking = false;
        self.wait = SHORTEST_WAIT;
    }

    pub(crate) fn is_local(&self) -> bool {
        self.network == Some(false)
    }

    pub(crate) fn asked(&mut self) -> Option<bool> {
        self.asking = true;
        self.network
    }

    // Whether the check failed because the server didn't answer.
    pub(crate) fn answered(&mut self, network: bool, took: Duration, failed: bool) -> bool {
        self.asking = false;
        self.network = Some(network);
        let unreachable = network && failed;
        self.wait = if unreachable {
            self.wait * 2
        } else {
            took * 10
        }
        .clamp(SHORTEST_WAIT, LONGEST_WAIT);
        unreachable
    }

    // Whether the folder is to be checked now.
    pub(crate) fn focus(&mut self, focused: bool) -> bool {
        self.unfocused = (!focused).then(Instant::now);
        focused && self.next_check().is_some()
    }

    pub(crate) fn next_check(&self) -> Option<Duration> {
        let seen = self
            .unfocused
            .is_none_or(|since| since.elapsed() < UNFOCUSED_FOR);
        (self.network == Some(true) && !self.asking && seen).then_some(self.wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_a_server_one_question_at_a_time_and_less_often_when_it_is_away() {
        let quick = Duration::from_millis(20);
        let mut refresh = NetworkRefresh::new();
        assert_eq!(refresh.next_check(), None);
        refresh.answered(false, quick, false);
        assert_eq!(refresh.next_check(), None, "local folder");

        refresh.folder_changed();
        assert_eq!(refresh.asked(), None);
        refresh.answered(true, quick, false);
        assert_eq!(refresh.next_check(), Some(SHORTEST_WAIT));
        assert_eq!(refresh.asked(), Some(true));
        assert!(!refresh.focus(true), "already asking");
        assert_eq!(refresh.next_check(), None);

        assert!(refresh.answered(true, quick, true));
        assert_eq!(refresh.next_check(), Some(SHORTEST_WAIT * 2));
        for _ in 0..9 {
            refresh.answered(true, quick, true);
        }
        assert_eq!(refresh.next_check(), Some(LONGEST_WAIT));
        refresh.answered(true, Duration::from_secs(1), false);
        assert_eq!(refresh.next_check(), Some(Duration::from_secs(10)));

        assert!(!refresh.focus(false));
        assert!(refresh.next_check().is_some(), "recently focused");
        refresh.unfocused = Instant::now().checked_sub(UNFOCUSED_FOR);
        assert_eq!(refresh.next_check(), None);
        assert!(refresh.focus(true));
    }
}
