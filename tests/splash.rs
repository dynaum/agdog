//! Integration tests for the WP4a Splash probe in src/collect/splash.rs.
//!
//! Fixtures are real captures from a running Splash 1.9.1 server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use agdog::collect::splash::{SplashStats, apply_metrics, apply_status, http_get};

const METRICS_FIXTURE: &str = include_str!("fixtures/splash/metrics.txt");
const STATUS_FIXTURE: &str = include_str!("fixtures/splash/status.json");

#[test]
fn apply_metrics_decodes_fixture() {
    let mut stats = SplashStats::default();
    apply_metrics(&mut stats, METRICS_FIXTURE);
    assert!(
        (stats.decode_tps - 47.61).abs() < 0.01,
        "decode_tps {}",
        stats.decode_tps
    );
    assert!(
        (stats.prefill_tps - 731.34).abs() < 0.01,
        "prefill_tps {}",
        stats.prefill_tps
    );
    assert_eq!(stats.active, 0);
    assert_eq!(stats.waiting, 0);
    assert_eq!(stats.kv_bytes, 180_879_360);
    assert_eq!(stats.fixed_bytes, 5_455_364_096);
    // current, not cap or floor.
    assert_eq!(stats.experts_bytes, 16_355_435_792);
}

#[test]
fn apply_status_decodes_fixture() {
    let mut stats = SplashStats::default();
    assert!(apply_status(&mut stats, STATUS_FIXTURE));
    assert_eq!(stats.memory_pressure, "warning");
    assert_eq!(stats.thermal_state, "fair");
    assert_eq!(stats.max_context, 131072);
}

#[test]
fn apply_status_rejects_bad_json() {
    let mut stats = SplashStats::default();
    assert!(!apply_status(&mut stats, "not json {"));
    assert!(!apply_status(&mut stats, ""));
}

#[test]
fn busy_reflects_work() {
    let mut stats = SplashStats::default();
    apply_metrics(&mut stats, METRICS_FIXTURE);
    assert!(!stats.busy());
    stats.decoding = 1;
    assert!(stats.busy());
}

#[test]
fn in_flight_uses_max_of_active_and_scheduler_work() {
    // splash_frontend_active reads 0 while the engine decodes: in_flight must not.
    let stats = SplashStats {
        decoding: 1,
        ..Default::default()
    };
    assert_eq!(stats.in_flight(), 1);

    // Active wins when it is larger.
    let stats = SplashStats {
        active: 3,
        decoding: 1,
        ..Default::default()
    };
    assert_eq!(stats.in_flight(), 3);

    // A quiet server reports nothing in flight.
    assert_eq!(SplashStats::default().in_flight(), 0);
}

#[test]
fn apply_metrics_matches_labels_in_any_order() {
    let mut stats = SplashStats::default();
    apply_metrics(
        &mut stats,
        "splash_memory_account_bytes{measure=\"current\",account=\"kv\"} 7\n",
    );
    assert_eq!(stats.kv_bytes, 7);
}

/// Spawn a one-shot TCP server on 127.0.0.1:0 that answers with `response`.
fn spawn_server(response: Vec<u8>) -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("local_addr").port();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf); // drain the request
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }
    });
    (port, handle)
}

#[test]
fn http_get_returns_body_of_200() {
    let body = b"splash_decode_tokens_per_second 1.5\n";
    let mut response = b"HTTP/1.1 200 OK\r\nContent-Length: ".to_vec();
    response.extend_from_slice(body.len().to_string().as_bytes());
    response.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
    response.extend_from_slice(body);
    let (port, handle) = spawn_server(response);
    let got = http_get(port, "/metrics", Duration::from_secs(2));
    handle.join().unwrap();
    assert_eq!(got.as_deref(), Some(std::str::from_utf8(body).unwrap()));
}

#[test]
fn http_get_handles_chunked() {
    let response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n".to_vec();
    let (port, handle) = spawn_server(response);
    let got = http_get(port, "/metrics", Duration::from_secs(2));
    handle.join().unwrap();
    assert_eq!(got.as_deref(), Some("hello"));
}

#[test]
fn http_get_returns_none_on_404() {
    let (port, handle) = spawn_server(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    );
    assert!(http_get(port, "/nope", Duration::from_secs(2)).is_none());
    handle.join().unwrap();
}

#[test]
fn http_get_returns_none_quickly_on_closed_port() {
    // Bind, note the port, then drop: nothing listens there anymore.
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("local_addr")
        .port();
    let start = Instant::now();
    // Use the timeout `probe` really uses (300 ms): on Windows a TCP connect to a
    // closed loopback port is retried until the connect timeout instead of being
    // refused at once, so the bound is the timeout, not an instant refusal.
    assert!(http_get(port, "/metrics", Duration::from_millis(300)).is_none());
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "took {:?}",
        start.elapsed()
    );
}
