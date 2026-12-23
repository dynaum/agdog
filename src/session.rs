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

/// How much of a transcript's tail `last_entry_time` reads.
const ENTRY_TAIL_BYTES: u64 = 64 * 1024;

/// Days in each month of a (possibly leap) year, indexed by month 1..=12.
fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

/// Days from 1970-01-01 for a proleptic Gregorian date (Hinnant's algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = if month > 2 {
        month as i64 - 3
    } else {
        month as i64 + 9
    };
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parse an RFC 3339 UTC timestamp as Claude Code writes it:
/// `YYYY-MM-DDTHH:MM:SS[.fraction]Z`. None for any other form (offsets other
/// than Z, missing parts, out-of-range fields).
pub fn parse_utc_timestamp(s: &str) -> Option<SystemTime> {
    // This function slices by byte index: any multi-byte character would panic,
    // and a panic kills the monitor. Reject non-ASCII up front.
    if !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    // Exactly 4-2-2 'T' 2:2:2, a trailing 'Z', nothing else.
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    if b[b.len() - 1] != b'Z' {
        return None;
    }
    // After the fixed 19-byte header: either a '.' + fraction + 'Z', or just 'Z'.
    let frac = if b[19] == b'.' {
        Some(&s[20..b.len() - 1])
    } else if b.len() == 20 {
        None
    } else {
        return None;
    };
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let end = range.end;
        let part = &s[range.start..end];
        if part.len() != end - range.start || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let year = num(0..4)?;
    let month = num(5..7)?;
    let day = num(8..10)?;
    let hour = num(11..13)?;
    let minute = num(14..16)?;
    let second = num(17..19)?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month as u32) as i64
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut nanos = 0u32;
    if let Some(f) = frac {
        if f.is_empty() || !f.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        // Keep at most nine fraction digits (nanosecond resolution).
        let mut scale = 10u32;
        for (i, c) in f.bytes().enumerate() {
            if i == 9 {
                break;
            }
            nanos += (c - b'0') as u32 * (1_000_000_000 / scale);
            scale *= 10;
        }
    }
    let days = days_from_civil(year, month as u32, day as u32);
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    let secs = u64::try_from(secs).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::new(secs, nanos))
}

/// Latest top-level `"timestamp"` string among the JSON lines in the final
/// 64 KiB of `path` (skipping the first, possibly cut, line of that window).
/// Lines that are not JSON objects or have no parseable timestamp are skipped.
pub fn last_entry_time(path: &Path) -> Option<SystemTime> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(ENTRY_TAIL_BYTES);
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
        if let Some(ts) = v.get("timestamp").and_then(|t| t.as_str())
            && let Some(t) = parse_utc_timestamp(ts)
        {
            last = Some(match last {
                Some(prev) if prev >= t => prev,
                _ => t,
            });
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

/// True when the newest Claude transcript for `cwd` is actively written:
/// its file mtime is fresh (cheap early exit) AND its newest real entry
/// (`last_entry_time`) is within FRESH_SECS of `now`. Metadata lines Claude
/// rewrites while idle have no timestamp, so the entry time alone decides.
pub fn session_active(cwd: &str, now: SystemTime) -> bool {
    let window = Duration::from_secs(FRESH_SECS);
    crate::subagent::transcript_dir(cwd).is_some_and(|dir| {
        newest_jsonl(&dir).is_some_and(|path| {
            std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .is_some_and(|mtime| is_fresh(mtime, now, window))
                && last_entry_time(&path).is_some_and(|t| is_fresh(t, now, window))
        })
    })
}
