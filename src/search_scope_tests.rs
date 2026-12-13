// Search looks in subfolders by default, streams bounded walks, and explains
// an empty result.

use crate::message::Msg;
use crate::model::{FileEntry, SearchFilterType, SearchScope};
use crate::view::{SearchEmpty, WidenSearch, search_empty};
use std::path::Path;

fn walk(root: &Path, needle: &str, include_hidden: bool) -> (Vec<FileEntry>, usize) {
    let mut hits = Vec::new();
    let mut batches = 0;
    crate::services::recursive_search(root, needle, include_hidden, &|| false, &mut |batch| {
        batches += 1;
        hits.extend(batch);
        true
    });
    (hits, batches)
}

fn names(hits: &[FileEntry]) -> Vec<String> {
    let mut names: Vec<_> = hits.iter().map(|hit| hit.name.clone()).collect();
    names.sort();
    names
}

fn english<T>(f: impl FnOnce() -> T) -> T {
    crate::i18n::for_locale("en-US".parse().unwrap()).scope(f)
}

#[test]
fn the_walk_does_not_follow_symlink_loops_and_stops_at_its_cap() {
    let home = tempfile::tempdir().unwrap();
    let loop_dir = home.path().join("loop");
    std::fs::create_dir(&loop_dir).unwrap();
    std::os::unix::fs::symlink(home.path(), loop_dir.join("back")).unwrap();
    std::os::unix::fs::symlink(".", loop_dir.join("self")).unwrap();
    std::fs::write(loop_dir.join("match.txt"), b"m").unwrap();
    let (hits, _) = walk(home.path(), "match", false);
    assert_eq!(names(&hits), ["match.txt"]);
    // The links themselves match by name, once each.
    let (hits, _) = walk(home.path(), "back", false);
    assert_eq!(names(&hits), ["back"]);

    let many = home.path().join("many");
    std::fs::create_dir(&many).unwrap();
    for index in 0..crate::services::MAX_SEARCH_HITS + 10 {
        std::fs::write(many.join(format!("hit-{index}")), b"").unwrap();
    }
    let (hits, batches) = walk(home.path(), "hit-", false);
    assert_eq!(hits.len(), crate::services::MAX_SEARCH_HITS);
    assert!(batches > 1, "hits arrive in more than one batch");

    // A cancelled walk, or one whose receiver left, reports nothing more.
    let mut reported = 0;
    crate::services::recursive_search(home.path(), "hit-", false, &|| true, &mut |batch| {
        reported += batch.len();
        true
    });
    assert_eq!(reported, 0);
    let mut calls = 0;
    crate::services::recursive_search(home.path(), "hit-", false, &|| false, &mut |_| {
        calls += 1;
        false
    });
    assert_eq!(calls, 1);
}
