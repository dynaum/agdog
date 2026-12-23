//! WP3a · Transcript freshness: tells whether a Claude Code session for a
//! working directory is still actively writing its JSONL transcript.

use std::path::Path;
use std::time::{Duration, SystemTime};

/// Seconds a transcript may stay unwritten and still count as an active session.
pub const FRESH_SECS: u64 = 30;

/// Newest modification time among `*.jsonl` files directly in `dir` (not recursive).
/// None when the dir is missing or has no .jsonl file.
pub fn newest_jsonl_mtime(dir: &Path) -> Option<SystemTime> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .filter_map(|m| m.modified().ok())
        .max()
}

/// True when `mtime` is no older than `window` before `now`. A future mtime counts as fresh.
pub fn is_fresh(mtime: SystemTime, now: SystemTime, window: Duration) -> bool {
    match mtime.duration_since(now) {
        Ok(_) => true,
        Err(err) => err.duration() <= window,
    }
}

/// True when the Claude transcript dir for `cwd` holds a .jsonl written within FRESH_SECS of `now`.
pub fn session_active(cwd: &str, now: SystemTime) -> bool {
    crate::subagent::transcript_dir(cwd).is_some_and(|dir| {
        newest_jsonl_mtime(&dir)
            .is_some_and(|mtime| is_fresh(mtime, now, Duration::from_secs(FRESH_SECS)))
    })
}
