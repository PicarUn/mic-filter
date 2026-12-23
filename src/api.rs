//! Opt-in localhost-only JSON/HTTP status & control API (127.0.0.1 only, zero extra dependencies).
//! Designed for Stream Deck, Touch Portal, OBS scripts, and local automation tools.

use serde::Serialize;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_HEADER_BYTES: usize = 8192;
const MAX_PRESET_NAME_BYTES: usize = 128;
const MAX_CMD_QUEUE: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiCmd {
    ToggleMute,
    SetMuted(bool),
    ToggleBypass,
    RestartEngine,
    LoadPreset(String),
}

/// Parse a CLI / IPC command string (`"toggle-mute"`, `"mute"`, `"unmute"`, `"bypass"`,
/// `"restart-engine"`, or `"preset:<name>"`) into an [`ApiCmd`].
pub fn parse_cli_command(raw: &str) -> Option<ApiCmd> {
    let trimmed = raw.trim();
    match trimmed {
        "toggle-mute" => Some(ApiCmd::ToggleMute),
        "mute" => Some(ApiCmd::SetMuted(true)),
        "unmute" => Some(ApiCmd::SetMuted(false)),
        "bypass" => Some(ApiCmd::ToggleBypass),
        "restart-engine" => Some(ApiCmd::RestartEngine),
        _ => trimmed.strip_prefix("preset:").and_then(|name| {
            let clean = name.trim();
            if clean.is_empty() {
                None
            } else {
                Some(ApiCmd::LoadPreset(clean.to_string()))
            }
        }),
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ApiStatusSnapshot {
    pub running: bool,
    pub muted: bool,
    pub bypass: bool,
    pub monitor: bool,
    pub preset: String,
    pub input_clipping: bool,
    pub lufs_momentary: f32,
    pub dsp_load_pct: f32,
    pub isolation: String,
    pub muted_vad: f32,
}

pub struct ApiServer {
    port: u16,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<ApiStatusSnapshot>>,
    cmds: Arc<Mutex<VecDeque<ApiCmd>>>,
    thread: Option<JoinHandle<()>>,
}

impl ApiServer {
    /// Start listening strictly on `127.0.0.1:<port>`. Passing `port = 0` lets the OS pick an
    /// ephemeral loopback port (useful for unit tests).
    pub fn start(port: u16, ctx: Option<eframe::egui::Context>) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("Could not bind 127.0.0.1:{port}: {e}"))?;
        let bound_port = listener
            .local_addr()
            .map_err(|e| format!("Could not query API socket address: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Could not configure API listener: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(ApiStatusSnapshot::default()));
        let cmds = Arc::new(Mutex::new(VecDeque::<ApiCmd>::new()));

        let stop_bg = stop.clone();
        let status_bg = status.clone();
        let cmds_bg = cmds.clone();
        let thread = thread::Builder::new()
            .name("mic-filter-api".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _addr)) => {
                            handle_connection(stream, bound_port, &status_bg, &cmds_bg, ctx.as_ref());
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(15));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })
            .map_err(|e| format!("Could not spawn API thread: {e}"))?;

        Ok(Self {
            port: bound_port,
            stop,
            status,
            cmds,
            thread: Some(thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn update_status(&self, mut snap: ApiStatusSnapshot) {
        if !snap.lufs_momentary.is_finite() {
            snap.lufs_momentary = -70.0;
        }
        if !snap.dsp_load_pct.is_finite() {
            snap.dsp_load_pct = 0.0;
        }
        if !snap.muted_vad.is_finite() {
            snap.muted_vad = 0.0;
        }
        if let Ok(mut guard) = self.status.lock() {
            *guard = snap;
        }
    }

    pub fn poll(&self) -> Vec<ApiCmd> {
        let mut out = Vec::new();
        if let Ok(mut guard) = self.cmds.lock() {
            while let Some(c) = guard.pop_front() {
                out.push(c);
            }
        }
        out
    }
}

impl Drop for ApiServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn is_loopback_host(host: &str, bound_port: u16) -> bool {
    let h = host.trim();
    if h.is_empty() {
        return false;
    }
    let (name, port_opt) = if let Some(rest) = h.strip_prefix('[') {
        let Some((ip, tail)) = rest.split_once(']') else {
            return false;
        };
        let port = match tail {
            "" => None,
            t => t.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()),
        };
        if !tail.is_empty() && port.is_none() {
            return false;
        }
        (ip, port)
    } else if let Some((ip, p)) = h.rsplit_once(':') {
        let Ok(parsed) = p.parse::<u16>() else {
            return false;
        };
        (ip, Some(parsed))
    } else {
        (h, None)
    };
    let host_ok = name.eq_ignore_ascii_case("127.0.0.1")
        || name.eq_ignore_ascii_case("localhost")
        || name == "::1";
    host_ok && port_opt.is_none_or(|p| p == bound_port)
}

fn is_loopback_origin(origin: &str) -> bool {
    let o = origin.trim();
    if o.contains('\r') || o.contains('\n') {
        return false;
    }
    let Some(rest) = o.strip_prefix("http://").or_else(|| o.strip_prefix("HTTP://")) else {
        return false;
    };
    if rest.contains('/') || rest.contains('@') || rest.contains('?') || rest.contains('#') {
        return false;
    }
    let host_part = if let Some(after_lb) = rest.strip_prefix('[') {
        let Some((ip, tail)) = after_lb.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()).is_none() {
            return false;
        }
        ip
    } else if let Some((ip, p)) = rest.rsplit_once(':') {
        if p.parse::<u16>().is_err() {
            return false;
        }
        ip
    } else {
        rest
    };
    host_part.eq_ignore_ascii_case("127.0.0.1")
        || host_part.eq_ignore_ascii_case("localhost")
        || host_part == "::1"
}

fn read_http_headers(stream: &mut TcpStream) -> Result<Vec<u8>, &'static str> {
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut raw = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    loop {
        let now = Instant::now();
        if now >= deadline {
            return if raw.is_empty() { Err("timeout") } else { Ok(raw) };
        }
        let rem = deadline.saturating_duration_since(now).max(Duration::from_millis(1));
        let _ = stream.set_read_timeout(Some(rem));
        match stream.read(&mut chunk) {
            Ok(0) => return if raw.is_empty() { Err("eof") } else { Ok(raw) },
            Ok(n) => {
                let take = n.min(MAX_HEADER_BYTES.saturating_sub(raw.len()));
                raw.extend_from_slice(&chunk[..take]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") || raw.windows(2).any(|w| w == b"\n\n") {
                    return Ok(raw);
                }
                if raw.len() >= MAX_HEADER_BYTES {
                    return Err("too_large");
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return if raw.is_empty() { Err("timeout") } else { Ok(raw) };
            }
            Err(_) => return Err("io"),
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    bound_port: u16,
    status: &Arc<Mutex<ApiStatusSnapshot>>,
    cmds: &Arc<Mutex<VecDeque<ApiCmd>>>,
    ctx: Option<&eframe::egui::Context>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));

    let raw = match read_http_headers(&mut stream) {
        Ok(b) => b,
        Err("too_large") => {
            let _ = write_http(
                &mut stream,
                "431 Request Header Fields Too Large",
                r#"{"ok":false,"error":"headers too large"}"#,
                None,
            );
            let _ = stream.shutdown(Shutdown::Write);
            return;
        }
        Err(_) => return,
    };
    let req = String::from_utf8_lossy(&raw);
    let mut lines = req.lines();
    let Some(req_line) = lines.next() else {
        let _ = write_http(&mut stream, "400 Bad Request", r#"{"ok":false,"error":"empty request"}"#, None);
        let _ = stream.shutdown(Shutdown::Write);
        return;
    };
    let mut parts = req_line.split_whitespace();
    let Some(method) = parts.next() else {
        let _ = write_http(
            &mut stream,
            "400 Bad Request",
            r#"{"ok":false,"error":"malformed request"}"#,
            None,
        );
        let _ = stream.shutdown(Shutdown::Write);
        return;
    };
    let Some(raw_target) = parts.next() else {
        let _ = write_http(&mut stream, "400 Bad Request", r#"{"ok":false,"error":"missing path"}"#, None);
        let _ = stream.shutdown(Shutdown::Write);
        return;
    };
    let version = parts.next().unwrap_or("HTTP/1.0");
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    let mut host_hdr: Option<&str> = None;
    let mut origin_hdr: Option<&str> = None;
    let mut fetch_site_hdr: Option<&str> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let kt = k.trim();
            let vt = v.trim();
            if kt.eq_ignore_ascii_case("Host") {
                host_hdr = Some(vt);
            } else if kt.eq_ignore_ascii_case("Origin") {
                origin_hdr = Some(vt);
            } else if kt.eq_ignore_ascii_case("Sec-Fetch-Site") {
                fetch_site_hdr = Some(vt);
            }
        }
    }

    // DNS rebinding guard: validate Host header (required in HTTP/1.1, validated whenever present)
    if let Some(h) = host_hdr {
        if !is_loopback_host(h, bound_port) {
            let _ = write_http(&mut stream, "403 Forbidden", r#"{"ok":false,"error":"invalid host"}"#, None);
            let _ = stream.shutdown(Shutdown::Write);
            return;
        }
    } else if version.eq_ignore_ascii_case("HTTP/1.1") {
        let _ = write_http(&mut stream, "400 Bad Request", r#"{"ok":false,"error":"missing Host header"}"#, None);
        let _ = stream.shutdown(Shutdown::Write);
        return;
    }

    // Browser CSRF guard: block cross-site Sec-Fetch-Site and non-loopback Origin headers
    if let Some(site) = fetch_site_hdr {
        if !site.eq_ignore_ascii_case("none") && !site.eq_ignore_ascii_case("same-origin") {
            let _ = write_http(&mut stream, "403 Forbidden", r#"{"ok":false,"error":"cross-site request blocked"}"#, None);
            let _ = stream.shutdown(Shutdown::Write);
            return;
        }
    }
    let validated_origin = match origin_hdr {
        Some(o) if is_loopback_origin(o) => Some(o),
        Some(_) => {
            let _ = write_http(&mut stream, "403 Forbidden", r#"{"ok":false,"error":"origin blocked"}"#, None);
            let _ = stream.shutdown(Shutdown::Write);
            return;
        }
        None => None,
    };

    if method.eq_ignore_ascii_case("OPTIONS") {
        let cors = validated_origin
            .map(|o| format!("Access-Control-Allow-Origin: {o}\r\nVary: Origin\r\n"))
            .unwrap_or_default();
        let resp = format!(
            "HTTP/1.1 204 No Content\r\n\
             {cors}\
             Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
             Access-Control-Allow-Headers: Content-Type\r\n\
             Connection: close\r\n\r\n"
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.shutdown(Shutdown::Write);
        return;
    }

    if path == "/status" {
        if !method.eq_ignore_ascii_case("GET") {
            let _ = write_http(
                &mut stream,
                "405 Method Not Allowed",
                r#"{"ok":false,"error":"use GET"}"#,
                validated_origin,
            );
            let _ = stream.shutdown(Shutdown::Write);
            return;
        }
        let snap = status.lock().map(|g| g.clone()).unwrap_or_default();
        let body = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
        let _ = write_http(&mut stream, "200 OK", &body, validated_origin);
        let _ = stream.shutdown(Shutdown::Write);
        return;
    }

    let is_post = method.eq_ignore_ascii_case("POST");
    let parsed_cmd: Option<Result<ApiCmd, &'static str>> = match path {
        "/toggle-mute" => Some(Ok(ApiCmd::ToggleMute)),
        "/mute" => Some(Ok(ApiCmd::SetMuted(true))),
        "/unmute" => Some(Ok(ApiCmd::SetMuted(false))),
        "/bypass" => Some(Ok(ApiCmd::ToggleBypass)),
        "/restart-engine" => Some(Ok(ApiCmd::RestartEngine)),
        _ => path.strip_prefix("/preset/").map(|enc| {
            let decoded = percent_decode(enc).trim().to_string();
            if decoded.is_empty() {
                Err("empty preset name")
            } else if decoded.len() > MAX_PRESET_NAME_BYTES
                || decoded.bytes().any(|b| b < 0x20 || b == 0x7F)
            {
                Err("invalid preset name")
            } else {
                Ok(ApiCmd::LoadPreset(decoded))
            }
        }),
    };

    match parsed_cmd {
        Some(_) if !is_post => {
            let _ = write_http(
                &mut stream,
                "405 Method Not Allowed",
                r#"{"ok":false,"error":"use POST"}"#,
                validated_origin,
            );
        }
        Some(Ok(cmd)) => {
            let queued = if let Ok(mut q) = cmds.lock() {
                if q.len() < MAX_CMD_QUEUE {
                    q.push_back(cmd);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if queued {
                if let Some(c) = ctx {
                    c.request_repaint();
                }
                let _ = write_http(&mut stream, "200 OK", r#"{"ok":true}"#, validated_origin);
            } else {
                let _ = write_http(
                    &mut stream,
                    "503 Service Unavailable",
                    r#"{"ok":false,"error":"command queue full"}"#,
                    validated_origin,
                );
            }
        }
        Some(Err(err)) => {
            let body = format!(r#"{{"ok":false,"error":"{err}"}}"#);
            let _ = write_http(&mut stream, "400 Bad Request", &body, validated_origin);
        }
        None => {
            let _ = write_http(&mut stream, "404 Not Found", r#"{"ok":false,"error":"not found"}"#, validated_origin);
        }
    }
    let _ = stream.shutdown(Shutdown::Write);
}

fn write_http(
    stream: &mut TcpStream,
    status_line: &str,
    json_body: &str,
    cors_origin: Option<&str>,
) -> std::io::Result<()> {
    let cors = cors_origin
        .map(|o| format!("Access-Control-Allow-Origin: {o}\r\nVary: Origin\r\n"))
        .unwrap_or_default();
    let resp = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: application/json\r\n\
         {cors}\
         Cache-Control: no-store\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n\
         {json_body}",
        json_body.len()
    );
    stream.write_all(resp.as_bytes())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_request(port: u16, raw_req: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect loopback api");
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.write_all(raw_req.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn get_status_returns_json_snapshot() {
        let srv = ApiServer::start(0, None).expect("start ephemeral api");
        srv.update_status(ApiStatusSnapshot {
            running: true,
            muted: true,
            bypass: false,
            monitor: true,
            preset: "Broadcast Warm".into(),
            input_clipping: false,
            lufs_momentary: -16.5,
            dsp_load_pct: 4.2,
            isolation: "SharedCommunications".into(),
            muted_vad: 0.72,
        });
        let resp = http_request(
            srv.port(),
            "GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://127.0.0.1\r\n\r\n",
        );
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "unexpected response: {resp}");
        assert!(resp.contains("Access-Control-Allow-Origin: http://127.0.0.1"));
        let body = resp.split("\r\n\r\n").nth(1).unwrap_or("");
        let parsed: serde_json::Value = serde_json::from_str(body).expect("valid json");
        assert_eq!(parsed["running"], true);
        assert_eq!(parsed["muted"], true);
        assert_eq!(parsed["preset"], "Broadcast Warm");
        assert_eq!(parsed["isolation"], "SharedCommunications");
    }

    #[test]
    fn blocks_csrf_dns_rebinding_and_sanitizes_inputs() {
        let srv = ApiServer::start(0, None).expect("start ephemeral api");
        let port = srv.port();

        // Cross-site browser Origin must be rejected with 403
        let r_origin = http_request(
            port,
            &format!("POST /unmute HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\n\r\n"),
        );
        assert!(r_origin.starts_with("HTTP/1.1 403 Forbidden"), "got: {r_origin}");

        // Cross-site Sec-Fetch-Site must be rejected with 403
        let r_sfs = http_request(
            port,
            &format!("POST /unmute HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: cross-site\r\n\r\n"),
        );
        assert!(r_sfs.starts_with("HTTP/1.1 403 Forbidden"), "got: {r_sfs}");

        // DNS rebinding Host must be rejected with 403
        let r_host = http_request(
            port,
            &format!("GET /status HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"),
        );
        assert!(r_host.starts_with("HTTP/1.1 403 Forbidden"), "got: {r_host}");

        // Control chars / overlong preset name must be rejected with 400
        let r_bad_preset = http_request(
            port,
            &format!("POST /preset/foo%0Abar HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        );
        assert!(r_bad_preset.starts_with("HTTP/1.1 400 Bad Request"), "got: {r_bad_preset}");

        assert!(srv.poll().is_empty(), "blocked requests must never enqueue commands");

        // Fragmented TCP write + NaN sanitization
        srv.update_status(ApiStatusSnapshot {
            lufs_momentary: f32::NAN,
            dsp_load_pct: f32::INFINITY,
            muted_vad: f32::NEG_INFINITY,
            ..Default::default()
        });
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.write_all(b"GET /sta").unwrap();
        thread::sleep(Duration::from_millis(10));
        s.write_all(format!("tus HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n").as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200 OK"), "fragmented got: {out}");
        let body = out.split("\r\n\r\n").nth(1).unwrap_or("");
        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
        assert!(parsed["lufs_momentary"].is_number());
        assert!(parsed["dsp_load_pct"].is_number());
        assert!(parsed["muted_vad"].is_number());
    }

    #[test]
    fn post_commands_dispatch_and_reject_get_mutations() {
        let srv = ApiServer::start(0, None).expect("start ephemeral api");
        let port = srv.port();

        let r_get = http_request(port, "GET /mute HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(r_get.starts_with("HTTP/1.1 405 Method Not Allowed"), "got: {r_get}");

        let r1 = http_request(port, "POST /toggle-mute HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(r1.starts_with("HTTP/1.1 200 OK"));

        let r2 = http_request(port, "POST /preset/Broadcast%20Warm HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(r2.starts_with("HTTP/1.1 200 OK"));

        let r3 = http_request(port, "POST /restart-engine HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(r3.starts_with("HTTP/1.1 200 OK"));

        let polled = srv.poll();
        assert_eq!(
            polled,
            vec![
                ApiCmd::ToggleMute,
                ApiCmd::LoadPreset("Broadcast Warm".into()),
                ApiCmd::RestartEngine,
            ]
        );
    }
}
