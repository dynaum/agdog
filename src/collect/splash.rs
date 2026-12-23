//! Live probe of a Splash server's `/status` and `/metrics` endpoints.
//!
//! This module only ever talks to 127.0.0.1 (the loopback interface); it
//! never connects to any other host.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

/// Live numbers from one Splash server's /status and /metrics.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SplashStats {
    pub active: u32,             // metrics splash_frontend_active
    pub waiting: u32,            // metrics splash_frontend_waiting
    pub decoding: u32,           // metrics splash_scheduler_decoding
    pub prefilling: u32,         // metrics splash_scheduler_prefilling
    pub decode_tps: f32,         // metrics splash_decode_tokens_per_second
    pub prefill_tps: f32,        // metrics splash_prefill_tokens_per_second
    pub ttft_p50_ms: f32,        // metrics splash_ttft_p50_milliseconds
    pub kv_bytes: u64, // metrics splash_memory_account_bytes{account="kv",measure="current"}
    pub fixed_bytes: u64, // same, account="fixed"
    pub experts_bytes: u64, // same, account="experts"
    pub memory_pressure: String, // status .memory_pressure ("" if absent)
    pub thermal_state: String, // status .thermal_state ("" if absent)
    pub max_context: u64, // status .maximum_context_tokens (0 if absent)
}

impl SplashStats {
    /// True when the server is doing work: decoding + prefilling + active > 0.
    pub fn busy(&self) -> bool {
        self.decoding + self.prefilling + self.active > 0
    }

    /// Requests the server is actually serving: `max(active, decoding + prefilling)`.
    /// `splash_frontend_active` can read 0 while the engine is still decoding.
    pub fn in_flight(&self) -> u32 {
        self.active.max(self.decoding + self.prefilling)
    }
}

/// Fill the metrics fields from Prometheus text. Unknown lines, comments and
/// bad numbers are skipped.
pub fn apply_metrics(stats: &mut SplashStats, text: &str) {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Lines look like `name value` or `name{label="a",other="b"} value`.
        let Some((head, value_str)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let (name, labels) = match head.find('{') {
            Some(start) => match head[start + 1..].find('}') {
                Some(end) => (&head[..start], Some(&head[start + 1..start + 1 + end])),
                None => continue,
            },
            None => (head, None),
        };
        // Ignore histogram lines and anything the contract does not list.
        if name.ends_with("_bucket") || name.ends_with("_sum") || name.ends_with("_count") {
            continue;
        }
        let value: f64 = match value_str.trim().parse::<f64>() {
            Ok(v) if v.is_finite() => v,
            _ => continue,
        };
        match name {
            "splash_frontend_active" => {
                if let Some(v) = to_u32(value) {
                    stats.active = v;
                }
            }
            "splash_frontend_waiting" => {
                if let Some(v) = to_u32(value) {
                    stats.waiting = v;
                }
            }
            "splash_scheduler_decoding" => {
                if let Some(v) = to_u32(value) {
                    stats.decoding = v;
                }
            }
            "splash_scheduler_prefilling" => {
                if let Some(v) = to_u32(value) {
                    stats.prefilling = v;
                }
            }
            "splash_decode_tokens_per_second" => stats.decode_tps = value as f32,
            "splash_prefill_tokens_per_second" => stats.prefill_tps = value as f32,
            "splash_ttft_p50_milliseconds" => stats.ttft_p50_ms = value as f32,
            "splash_memory_account_bytes" => {
                // Match both labels, not a fixed string: label order may differ.
                let Some(labels) = labels else { continue };
                if label_value(labels, "measure") != Some("current") {
                    continue;
                }
                match label_value(labels, "account") {
                    Some("kv") => {
                        if let Some(v) = to_u64(value) {
                            stats.kv_bytes = v;
                        }
                    }
                    Some("fixed") => {
                        if let Some(v) = to_u64(value) {
                            stats.fixed_bytes = v;
                        }
                    }
                    Some("experts") => {
                        if let Some(v) = to_u64(value) {
                            stats.experts_bytes = v;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Fill the status fields from /status JSON (serde_json::Value). Returns false
/// if the JSON does not parse.
pub fn apply_status(stats: &mut SplashStats, json: &str) -> bool {
    let value: serde_json::Value = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(_) => return false,
    };
    stats.memory_pressure = value
        .get("memory_pressure")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    stats.thermal_state = value
        .get("thermal_state")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    stats.max_context = value
        .get("maximum_context_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    true
}

/// GET http://127.0.0.1:{port}{path} with a hand-written HTTP/1.1 request
/// over std::net::TcpStream (connect, read and write timeouts = `timeout`,
/// header `Connection: close`). Returns the body of a 200 response, None
/// otherwise. Loopback only: never another host. Handles
/// `Transfer-Encoding: chunked`.
pub fn http_get(port: u16, path: &str, timeout: Duration) -> Option<String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;

    // Split headers from body at the first blank line.
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&raw[..sep]);
    let mut lines = head.lines();
    let status_line = lines.next()?;
    let mut parts = status_line.split_whitespace();
    parts.next()?; // protocol version
    let code: u16 = parts.next()?.parse().ok()?;
    if code != 200 {
        return None;
    }
    let mut chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("transfer-encoding")
            && value.trim().eq_ignore_ascii_case("chunked")
        {
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse().ok();
        }
    }
    let body = &raw[sep..];
    if chunked {
        Some(String::from_utf8_lossy(&decode_chunked(body)?).into_owned())
    } else if let Some(len) = content_length {
        Some(String::from_utf8_lossy(&body[..body.len().min(len)]).into_owned())
    } else {
        Some(String::from_utf8_lossy(body).into_owned())
    }
}

/// Both endpoints with a 300 ms timeout each. None when /metrics fails.
pub fn probe(port: u16) -> Option<SplashStats> {
    let timeout = Duration::from_millis(300);
    let metrics = http_get(port, "/metrics", timeout)?;
    let mut stats = SplashStats::default();
    apply_metrics(&mut stats, &metrics);
    if let Some(status) = http_get(port, "/status", timeout) {
        let _ = apply_status(&mut stats, &status);
    }
    Some(stats)
}

/// Value of one label in a Prometheus label list like `a="1",b="2"`.
fn label_value<'a>(labels: &'a str, key: &str) -> Option<&'a str> {
    for pair in labels.split(',') {
        if let Some((k, v)) = pair.split_once('=') {
            if k.trim() == key {
                return Some(v.trim().trim_matches('"'));
            }
        }
    }
    None
}

fn to_u32(value: f64) -> Option<u32> {
    if (0.0..=u32::MAX as f64).contains(&value) {
        Some(value as u32)
    } else {
        None
    }
}

fn to_u64(value: f64) -> Option<u64> {
    if (0.0..=u64::MAX as f64).contains(&value) {
        Some(value as u64)
    } else {
        None
    }
}

/// Decode a chunked HTTP body: `<hex-size>\r\n<chunk>\r\n` repeated, ending
/// with a zero-size chunk.
fn decode_chunked(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let end = data.windows(2).position(|w| w == b"\r\n")?;
        let size_line = std::str::from_utf8(&data[..end]).ok()?;
        let size = usize::from_str_radix(size_line.trim(), 16).ok()?;
        data = &data[end + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return None;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Some(out)
}
