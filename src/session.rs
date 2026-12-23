//! WP3a · Transcript freshness: tells whether a Claude Code session for a
//! working directory is still actively writing its JSONL transcript.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Seconds a transcript may stay unwritten and still count as an active session.
pub const FRESH_SECS: u64 = 30;

/// The newest `*.jsonl` file directly in `dir` (not recursive) with its mtime.
/// None when the dir is missing or has no .jsonl file.
fn newest_jsonl_entry(dir: &Path) -> Option<(PathBuf, SystemTime)> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|e| e.metadata().ok().map(|m| (e.path(), m)))
        .filter(|(_, m)| m.is_file())
        .filter_map(|(path, m)| m.modified().ok().map(|t| (path, t)))
        .max_by_key(|(_, t)| *t)
}

/// Newest modification time among `*.jsonl` files directly in `dir` (not recursive).
/// None when the dir is missing or has no .jsonl file.
pub fn newest_jsonl_mtime(dir: &Path) -> Option<SystemTime> {
    newest_jsonl_entry(dir).map(|(_, t)| t)
}

/// Path of the newest `*.jsonl` directly in `dir`.
pub fn newest_jsonl(dir: &Path) -> Option<PathBuf> {
    newest_jsonl_entry(dir).map(|(path, _)| path)
}

/// How much of a transcript's tail `last_cost_usd` reads.
const COST_TAIL_BYTES: u64 = 256 * 1024;

/// `totalCostUSD` of the LAST line whose top-level `"type"` is `"cost-state"`,
/// reading at most the final 256 KiB of the file (skipping the first, possibly
/// cut, line of that window). Lines that are not JSON objects are skipped.
/// None when there is no such line.
pub fn last_cost_usd(path: &Path) -> Option<f64> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(COST_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if start > 0 {
        // The window may begin mid-line; that fragment is not valid JSON.
        lines.next();
    }
    let mut last = None;
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("type").and_then(|t| t.as_str()) == Some("cost-state") {
            last = v.get("totalCostUSD").and_then(|c| c.as_f64());
        }
    }
    last
}

/// `last_cost_usd` of the newest transcript for `cwd` (via `crate::subagent::transcript_dir`).
pub fn session_cost_usd(cwd: &str) -> Option<f64> {
    let dir = crate::subagent::transcript_dir(cwd)?;
    let newest = newest_jsonl(&dir)?;
    last_cost_usd(&newest)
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
