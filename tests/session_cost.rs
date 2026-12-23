//! Integration tests for the WP4b session-cost helpers in src/session.rs.
//!
//! No tempfile crate is available, so each test builds a unique scratch dir
//! under `std::env::temp_dir()` (process id plus an atomic counter) and
//! removes it again at the end.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use agdog::session::{last_cost_usd, newest_jsonl};

static SCRATCH: AtomicU32 = AtomicU32::new(0);

/// A unique, freshly created scratch dir; the caller removes it last.
fn scratch_dir(tag: &str) -> PathBuf {
    let id = SCRATCH.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "agdog-session-cost-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// A plain user message line, safe to use as filler.
const USER_LINE: &str = r#"{"type":"user","message":{"content":"hello"}}"#;

#[test]
fn last_cost_usd_returns_the_final_cost_state_line() {
    let dir = scratch_dir("last");
    let file = dir.join("t.jsonl");

    // Two cost-state lines around a user line: the last one wins.
    fs::write(
        &file,
        format!(
            "{{\"type\":\"cost-state\",\"totalCostUSD\":0.10}}\n{USER_LINE}\n{{\"type\":\"cost-state\",\"totalCostUSD\":0.25}}\n"
        ),
    )
    .unwrap();

    assert_eq!(last_cost_usd(&file), Some(0.25));

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn last_cost_usd_ignores_cost_state_quoted_inside_text() {
    let dir = scratch_dir("quoted");
    let file = dir.join("t.jsonl");

    // The cost-state characters appear only inside a string of a user line,
    // so the top-level type is never "cost-state" and nothing counts.
    let quoted = r#"{"type":"user","message":{"content":"see \"type\":\"cost-state\",\"totalCostUSD\":9.9"}}"#;
    fs::write(&file, format!("{quoted}\n")).unwrap();

    assert_eq!(last_cost_usd(&file), None);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn last_cost_usd_reads_only_the_final_256_kib() {
    let dir = scratch_dir("tail");

    // ~325 KiB of filler user lines, comfortably over the 300 KiB the task
    // asks for and over the 256 KiB read window.
    let filler = format!(
        r#"{{"type":"user","message":{{"content":"{}"}}}}"#,
        "f".repeat(180)
    );
    assert!(filler.len() > 200);
    let mut filler_block = String::new();
    for _ in 0..1500 {
        filler_block.push_str(&filler);
        filler_block.push('\n');
    }
    assert!(
        filler_block.len() > 300 * 1024,
        "filler must exceed 300 KiB"
    );

    // Cost-state at the very end of a large file: inside the tail window.
    let file = dir.join("tail.jsonl");
    fs::write(
        &file,
        format!("{filler_block}{{\"type\":\"cost-state\",\"totalCostUSD\":1.5}}\n"),
    )
    .unwrap();
    assert_eq!(last_cost_usd(&file), Some(1.5));

    // The only cost-state at the very start, followed by 300 KiB of filler:
    // outside the final-256-KiB window, so it is never seen. That is the
    // contract: only the tail is read.
    let file = dir.join("head.jsonl");
    fs::write(
        &file,
        format!("{{\"type\":\"cost-state\",\"totalCostUSD\":1.5}}\n{filler_block}"),
    )
    .unwrap();
    assert_eq!(last_cost_usd(&file), None);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn newest_jsonl_picks_the_newer_of_two() {
    let dir = scratch_dir("newest");
    let older = dir.join("old.jsonl");
    let newer = dir.join("new.jsonl");

    let now = SystemTime::now();
    let f = fs::File::create(&older).unwrap();
    f.set_modified(now - Duration::from_secs(100)).unwrap();
    let f = fs::File::create(&newer).unwrap();
    f.set_modified(now - Duration::from_secs(5)).unwrap();

    assert_eq!(newest_jsonl(&dir).as_deref(), Some(newer.as_path()));

    // A directory named like a .jsonl must not count, and a missing dir is None.
    fs::create_dir(dir.join("sub.jsonl")).unwrap();
    assert_eq!(newest_jsonl(&dir).as_deref(), Some(newer.as_path()));
    assert_eq!(newest_jsonl(&dir.join("no-such-dir")), None);

    fs::remove_dir_all(&dir).unwrap();
}
