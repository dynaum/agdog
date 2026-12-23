//! Integration tests for the WP3a transcript freshness helpers in src/session.rs.
//!
//! No tempfile crate is available, so each test builds a unique scratch dir
//! under `std::env::temp_dir()` (process id plus an atomic counter) and
//! removes it again at the end.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use agdog::session::{
    is_fresh, last_entry_time, newest_jsonl_mtime, parse_utc_timestamp, session_active,
};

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

/// A realistic tail of an idle session's transcript: metadata lines without a
/// `timestamp` interleaved with the newest real entry.
const IDLE_TAIL: &str = "{\"type\":\"system\",\"subtype\":\"local_command\",\"timestamp\":\"2026-12-20T19:47:33.442Z\",\"uuid\":\"a\",\"sessionId\":\"s\"}\n\
{\"type\":\"data-flow-records\",\"v\":1,\"sessionId\":\"s\",\"records\":[]}\n\
{\"type\":\"bridge-session\",\"sessionId\":\"s\",\"bridgeSessionId\":\"b\",\"lastSequenceNum\":12}\n\
{\"type\":\"system\",\"subtype\":\"bridge_status\",\"timestamp\":\"2026-12-20T19:47:34.419Z\",\"uuid\":\"b\",\"sessionId\":\"s\"}\n\
{\"type\":\"custom-title\",\"customTitle\":\"stocks\",\"sessionId\":\"s\"}\n\
{\"type\":\"agent-name\",\"agentName\":\"stocks\",\"sessionId\":\"s\"}\n";

/// One transcript entry line with the given timestamp string.
fn entry_line(ts: &str) -> String {
    format!("{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"uuid\":\"u\",\"sessionId\":\"s\"}}")
}

/// Days-from-civil inverse of Hinnant's algorithm: 1970-01-01 + `days` as (y, m, d).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Format `t` as `YYYY-MM-DDTHH:MM:SS.fffZ` (UTC), like a Claude timestamp.
fn rfc3339_utc(t: SystemTime) -> String {
    let d = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after epoch");
    let days = d.as_secs() / 86_400;
    let rem = d.as_secs() % 86_400;
    let (y, m, day) = civil_from_days(days as i64);
    format!(
        "{y:04}-{m:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        d.subsec_millis()
    )
}

#[test]
fn parse_utc_timestamp_canonical_forms_and_rejections() {
    let got = parse_utc_timestamp("2026-12-20T19:47:34.419Z").expect("canonical form parses");
    assert_eq!(
        got,
        SystemTime::UNIX_EPOCH + Duration::new(1_797_796_054, 419_000_000),
        "must match to the millisecond"
    );
    assert_eq!(
        parse_utc_timestamp("1970-01-01T00:00:00Z"),
        Some(SystemTime::UNIX_EPOCH)
    );
    // Leap day parses.
    assert!(parse_utc_timestamp("2024-02-29T12:00:00Z").is_some());
    // A non-Z offset is not what Claude writes.
    assert_eq!(parse_utc_timestamp("2026-12-20T19:47:34+02:00"), None);
    // Month 13 is out of range.
    assert_eq!(parse_utc_timestamp("2026-13-01T00:00:00Z"), None);
    assert_eq!(parse_utc_timestamp("garbage"), None);
}

#[test]
fn parse_utc_timestamp_returns_none_for_non_ascii_input() {
    // These would slice inside a multi-byte character and panic without an
    // ASCII check up front.
    assert_eq!(
        parse_utc_timestamp("2026-12-20T19:47:3é.000Z"),
        None,
        "2-byte char in the seconds field"
    );
    assert_eq!(
        parse_utc_timestamp("2026-12-20T19:47:34.4é9Z"),
        None,
        "2-byte char in the fraction"
    );
    assert_eq!(
        parse_utc_timestamp("éééééééééééééééééééééé"),
        None,
        "all multi-byte"
    );
}

#[test]
fn last_entry_time_ignores_lines_without_a_timestamp() {
    let dir = scratch_dir("entry-time");
    let path = dir.join("t.jsonl");
    fs::write(&path, IDLE_TAIL).unwrap();

    let got = last_entry_time(&path).expect("the tail has timestamped lines");
    assert_eq!(
        got,
        parse_utc_timestamp("2026-12-20T19:47:34.419Z").expect("parses"),
        "must return the newest timestamped entry, not the metadata lines"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn session_active_needs_a_fresh_entry_not_just_a_fresh_mtime() {
    let home = scratch_dir("home");
    let cwd = "/tmp/agdog-wp3c";
    let proj = home
        .join(".claude")
        .join("projects")
        .join("-tmp-agdog-wp3c");
    fs::create_dir_all(&proj).unwrap();
    let transcript = proj.join("t.jsonl");

    let saved_home = std::env::var_os("HOME");
    // SAFETY: test-only process; no other test in this file reads HOME.
    unsafe { std::env::set_var("HOME", &home) };

    let now = SystemTime::now();

    // Fresh mtime (just written) but the newest entry is 2 days old: an idle
    // session Claude keeps rewriting metadata in. NOT active.
    let stale = rfc3339_utc(now - Duration::from_secs(2 * 86_400));
    fs::write(&transcript, format!("{IDLE_TAIL}{}\n", entry_line(&stale))).unwrap();
    assert!(
        !session_active(cwd, now),
        "a 2-day-old newest entry must not count as active"
    );

    // Last line has a timestamp 3 s ago: genuinely active.
    let fresh = rfc3339_utc(now - Duration::from_secs(3));
    fs::write(&transcript, format!("{IDLE_TAIL}{}\n", entry_line(&fresh))).unwrap();
    assert!(
        session_active(cwd, now),
        "a 3-second-old entry must count as active"
    );

    match saved_home {
        Some(h) => unsafe { std::env::set_var("HOME", h) },
        None => unsafe { std::env::remove_var("HOME") },
    }
    fs::remove_dir_all(&home).unwrap();
}
