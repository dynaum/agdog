//! Integration tests for the WP3a transcript freshness helpers in src/session.rs.
//!
//! No tempfile crate is available, so each test builds a unique scratch dir
//! under `std::env::temp_dir()` (process id plus an atomic counter) and
//! removes it again at the end.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use agdog::session::{is_fresh, newest_jsonl_mtime};

static SCRATCH: AtomicU32 = AtomicU32::new(0);

/// A unique, freshly created scratch dir; the caller removes it last.
fn scratch_dir(tag: &str) -> PathBuf {
    let id = SCRATCH.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("agdog-session-{tag}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

#[test]
fn newest_jsonl_mtime_missing_dir_or_no_jsonl_is_none() {
    let dir = scratch_dir("missing");

    // A dir that does not exist at all.
    assert_eq!(newest_jsonl_mtime(&dir.join("no-such-dir")), None);

    // A dir that exists but holds no .jsonl file.
    fs::write(dir.join("notes.txt"), b"hello").unwrap();
    assert_eq!(newest_jsonl_mtime(&dir), None);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn newest_jsonl_mtime_returns_the_newer_of_two() {
    let dir = scratch_dir("newest");
    let older = dir.join("old.jsonl");
    let newer = dir.join("new.jsonl");

    let now = SystemTime::now();
    let old_t = now - Duration::from_secs(100);
    let new_t = now - Duration::from_secs(5);

    let f = fs::File::create(&older).unwrap();
    f.set_modified(old_t).unwrap();
    let f = fs::File::create(&newer).unwrap();
    f.set_modified(new_t).unwrap();

    let got = newest_jsonl_mtime(&dir).expect("a .jsonl file exists");

    // Filesystems may truncate mtime resolution; allow a couple of seconds
    // of slack, but require a clear win over the older file.
    assert!(
        got >= new_t - Duration::from_secs(2) && got <= new_t + Duration::from_secs(2),
        "got {got:?}, expected ~{new_t:?}"
    );
    let gap = got.duration_since(old_t).unwrap();
    assert!(
        gap >= Duration::from_secs(90),
        "gap {gap:?} too small for the newer file"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn newest_jsonl_mtime_ignores_subdirectories() {
    let dir = scratch_dir("nested");
    let nested = dir.join("nested");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("deep.jsonl"), b"{}").unwrap();

    // A .jsonl only inside a subfolder must not count: the scan is not recursive.
    assert_eq!(newest_jsonl_mtime(&dir), None);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn is_fresh_respects_window_and_future() {
    let now = SystemTime::now();
    let window = Duration::from_secs(30);

    // 5 s old is comfortably inside a 30 s window.
    assert!(is_fresh(now - Duration::from_secs(5), now, window));
    // 31 s old is outside the window.
    assert!(!is_fresh(now - Duration::from_secs(31), now, window));
    // A future mtime (clock skew) counts as fresh.
    assert!(is_fresh(now + Duration::from_secs(10), now, window));
}
