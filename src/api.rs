//! Opt-in localhost-only JSON/HTTP status & control API (127.0.0.1 only, zero extra dependencies).
//! Designed for Stream Deck, Touch Portal, OBS scripts, and local automation tools.

use serde::Serialize;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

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
                            handle_connection(stream, &status_bg, &cmds_bg, ctx.as_ref());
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

    pub fn update_status(&self, snap: ApiStatusSnapshot) {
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

fn handle_connection(
    mut stream: TcpStream,
    status: &Arc<Mutex<ApiStatusSnapshot>>,
    cmds: &Arc<Mutex<VecDeque<ApiCmd>>>,
    ctx: Option<&eframe::egui::Context>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));

    let mut buf = [0u8; 2048];
    let n = match stream.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let Some(req_line) = req.lines().next() else {
        let _ = write_http(&mut stream, "400 Bad Request", r#"{"ok":false,"error":"empty request"}"#);
        return;
    };
    let mut parts = req_line.split_whitespace();
    let Some(method) = parts.next() else {
        let _ = write_http(&mut stream, "400 Bad Request", r#"{"ok":false,"error":"malformed request"}"#);
        return;
    };
    let Some(raw_target) = parts.next() else {
        let _ = write_http(&mut stream, "400 Bad Request", r#"{"ok":false,"error":"missing path"}"#);
        return;
    };
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    if method.eq_ignore_ascii_case("OPTIONS") {
        let resp = "HTTP/1.1 204 No Content\r\n\
            Access-Control-Allow-Origin: http://127.0.0.1\r\n\
            Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
            Access-Control-Allow-Headers: Content-Type\r\n\
            Connection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    if path == "/status" {
        if !method.eq_ignore_ascii_case("GET") {
            let _ = write_http(&mut stream, "405 Method Not Allowed", r#"{"ok":false,"error":"use GET"}"#);
            return;
        }
        let snap = status.lock().map(|g| g.clone()).unwrap_or_default();
        let body = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
        let _ = write_http(&mut stream, "200 OK", &body);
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
            } else {
                Ok(ApiCmd::LoadPreset(decoded))
            }
        }),
    };

    match parsed_cmd {
        Some(_) if !is_post => {
            let _ = write_http(&mut stream, "405 Method Not Allowed", r#"{"ok":false,"error":"use POST"}"#);
        }
        Some(Ok(cmd)) => {
            if let Ok(mut q) = cmds.lock() {
                if q.len() < 64 {
                    q.push_back(cmd);
                }
            }
            if let Some(c) = ctx {
                c.request_repaint();
            }
            let _ = write_http(&mut stream, "200 OK", r#"{"ok":true}"#);
        }
        Some(Err(err)) => {
            let body = format!(r#"{{"ok":false,"error":"{err}"}}"#);
            let _ = write_http(&mut stream, "400 Bad Request", &body);
        }
        None => {
            let _ = write_http(&mut stream, "404 Not Found", r#"{"ok":false,"error":"not found"}"#);
        }
    }
}

fn write_http(stream: &mut TcpStream, status_line: &str, json_body: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: application/json\r\n\
         Access-Control-Allow-Origin: http://127.0.0.1\r\n\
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
        let resp = http_request(srv.port(), "GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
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
