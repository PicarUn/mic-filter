//! Self-updater backed by GitHub Releases (`PicarUn/mic-filter`).
//!
//! Uses native Windows WinHTTP (OS TLS + system proxy, zero extra crates),
//! streams downloads directly next to the running executable (`MicFilter.exe.new`),
//! verifies the SHA-256 digest against the published `MicFilter.exe.sha256` asset,
//! and applies updates via atomic same-directory rename-swap without UAC or batch scripts.

use eframe::egui;
use serde::Deserialize;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_PAGE_URL: &str = "https://github.com/PicarUn/mic-filter/releases";
const LATEST_API_URL: &str = "https://api.github.com/repos/PicarUn/mic-filter/releases/latest";
const MAX_JSON_BYTES: u64 = 512 * 1024;
const MAX_EXE_BYTES: u64 = 128 * 1024 * 1024;
const MIN_EXE_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub name: String,
    pub notes: String,
    pub html_url: String,
    pub exe_url: String,
    pub exe_size: u64,
    pub sha256_url: Option<String>,
}

#[derive(Clone, Debug)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate { checked_at: Instant },
    Available(ReleaseInfo),
    Downloading { info: ReleaseInfo, downloaded: u64, total: u64 },
    Ready { info: ReleaseInfo, staged_path: PathBuf },
    Error(String),
}

// ---------------------------------------------------------------------------
// SemVer parsing & comparison
// ---------------------------------------------------------------------------
pub fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    // Ignore build metadata / pre-release suffixes when comparing core version
    let core = s.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer_version(remote: &str, current: &str) -> bool {
    match (parse_semver(remote), parse_semver(current)) {
        (Some(r), Some(c)) => r > c,
        _ => false,
    }
}

pub fn parse_sha256_file(text: &str) -> Option<String> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    let token = trimmed.split_whitespace().next()?;
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(token.to_ascii_lowercase())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust FIPS 180-4 SHA-256 (streaming, zero external crates)
// ---------------------------------------------------------------------------
struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for (&wi, &ki) in w.iter().zip(Self::K.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(ki).wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
        self.h[5] = self.h[5].wrapping_add(f);
        self.h[6] = self.h[6].wrapping_add(g);
        self.h[7] = self.h[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64).wrapping_mul(8));
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                self.compress(&blk);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let blk: &[u8; 64] = data[..64].try_into().unwrap();
            self.compress(blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let blk = self.buf;
            self.compress(&blk);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let blk = self.buf;
        self.compress(&blk);

        let mut out = String::with_capacity(64);
        for word in self.h {
            use std::fmt::Write as _;
            let _ = write!(out, "{word:08x}");
        }
        out
    }
}

#[cfg(test)]
fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

// ---------------------------------------------------------------------------
// Path helpers & atomic same-directory executable swap
// ---------------------------------------------------------------------------
pub fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = OsString::from(path.as_os_str());
    s.push(suffix);
    PathBuf::from(s)
}

pub fn staged_exe_path(current_exe: &Path) -> PathBuf {
    append_suffix(current_exe, ".new")
}

pub fn backup_exe_path(current_exe: &Path) -> PathBuf {
    append_suffix(current_exe, ".old")
}

/// Remove any leftover `.old` executable from a previous self-update (and stale `.new` downloads).
pub fn cleanup_old_binary_on_startup() {
    let Ok(cur) = std::env::current_exe() else {
        return;
    };
    let old = backup_exe_path(&cur);
    if old.exists() {
        for _ in 0..8 {
            if fs::remove_file(&old).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
    }
    let partial = staged_exe_path(&cur);
    if partial.exists() {
        let _ = fs::remove_file(&partial);
    }
}

fn verify_pe_header(path: &Path) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| format!("Could not read staged update: {e}"))?;
    let meta = f.metadata().map_err(|e| format!("Could not inspect staged update: {e}"))?;
    if meta.len() < MIN_EXE_BYTES {
        return Err("Downloaded update file is unexpectedly small or incomplete.".into());
    }
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).map_err(|e| format!("Could not read update header: {e}"))?;
    if &magic != b"MZ" {
        return Err("Downloaded file is not a valid Windows executable.".into());
    }
    Ok(())
}

/// Atomically replace the running executable with `staged_path` (same folder rename-swap).
/// On failure, restores the original executable cleanly.
pub fn swap_executable_in_place(staged_path: &Path) -> Result<PathBuf, String> {
    verify_pe_header(staged_path)?;
    let cur = std::env::current_exe().map_err(|e| format!("Could not locate current executable: {e}"))?;
    let old = backup_exe_path(&cur);
    if old.exists() {
        let _ = fs::remove_file(&old);
    }
    fs::rename(&cur, &old).map_err(|e| format!("Could not move current executable aside: {e}"))?;
    if let Err(e) = fs::rename(staged_path, &cur) {
        let _ = fs::rename(&old, &cur);
        return Err(format!("Could not install new executable: {e}"));
    }
    Ok(cur)
}

/// Swap the running executable with `staged_path` and launch the updated binary immediately.
/// Caller MUST release the single-instance mutex and shut down tray/audio before calling this.
pub fn swap_and_relaunch(staged_path: &Path) -> Result<(), String> {
    let cur = swap_executable_in_place(staged_path)?;
    let old = backup_exe_path(&cur);
    let my_pid = std::process::id().to_string();
    match Command::new(&cur)
        .arg("--wait-pid")
        .arg(&my_pid)
        .arg("--updated-from")
        .arg(CURRENT_VERSION)
        .arg("--show")
        .spawn()
    {
        Ok(_) => Ok(()),
        Err(e) => {
            // Roll back so the user is never left without a working binary
            let _ = fs::rename(&cur, staged_path);
            let _ = fs::rename(&old, &cur);
            Err(format!("Could not start updated Mic Filter: {e}"))
        }
    }
}

// ---------------------------------------------------------------------------
// GitHub Releases API parsing + URL allow-list
// ---------------------------------------------------------------------------
#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn parse_https_url(url: &str) -> Result<(&str, &str), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "Refusing non-HTTPS update URL.".to_string())?;
    let (host, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let host_ok = matches!(
        host,
        "api.github.com"
            | "github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
    );
    if !host_ok {
        return Err(format!("Unexpected update host: {host}"));
    }
    Ok((host, path))
}

fn parse_release_json(json: &[u8]) -> Result<ReleaseInfo, String> {
    let rel: GhRelease = serde_json::from_slice(json).map_err(|e| format!("Invalid GitHub release data: {e}"))?;
    if rel.draft || rel.prerelease {
        return Err("Latest release is not a stable release.".into());
    }
    let version = rel.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    if parse_semver(&version).is_none() {
        return Err(format!("Unrecognized release version tag: {}", rel.tag_name));
    }
    let exe_asset = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("MicFilter.exe"))
        .ok_or_else(|| "Latest GitHub release does not contain MicFilter.exe yet.".to_string())?;
    let _ = parse_https_url(&exe_asset.browser_download_url)?;
    let sha_asset = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("MicFilter.exe.sha256"));
    let sha256_url = match sha_asset {
        Some(a) => {
            let _ = parse_https_url(&a.browser_download_url)?;
            Some(a.browser_download_url.clone())
        }
        None => None,
    };
    let html_url = if rel.html_url.starts_with("https://github.com/") {
        rel.html_url
    } else {
        RELEASES_PAGE_URL.to_string()
    };
    let name = if rel.name.trim().is_empty() {
        format!("Mic Filter v{version}")
    } else {
        rel.name.trim().to_string()
    };
    Ok(ReleaseInfo {
        tag: rel.tag_name.trim().to_string(),
        version,
        name,
        notes: rel.body.trim().to_string(),
        html_url,
        exe_url: exe_asset.browser_download_url.clone(),
        exe_size: exe_asset.size,
        sha256_url,
    })
}

// ---------------------------------------------------------------------------
// Native Windows HTTPS transport via WinHTTP (zero extra dependencies)
// ---------------------------------------------------------------------------
#[cfg(windows)]
mod http {
    use super::{parse_https_url, CURRENT_VERSION};
    use std::ffi::c_void;
    use std::ptr::null;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
        WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_QUERY_STATUS_CODE,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    pub fn get_stream(
        url: &str,
        extra_headers: Option<&str>,
        max_bytes: u64,
        cancel: &AtomicBool,
        mut on_chunk: impl FnMut(&[u8], u64, u64) -> Result<(), String>,
    ) -> Result<(), String> {
        let (host, path) = parse_https_url(url)?;
        unsafe {
            let ua = wide(&format!("MicFilter/{CURRENT_VERSION}"));
            let session = Handle(WinHttpOpen(ua.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0));
            if session.0.is_null() {
                return Err(format!("Could not open Windows HTTP session (err {}).", GetLastError()));
            }
            let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
            let _ = WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                &policy as *const _ as *const _,
                std::mem::size_of::<u32>() as u32,
            );

            let whost = wide(host);
            let conn = Handle(WinHttpConnect(session.0, whost.as_ptr(), 443, 0));
            if conn.0.is_null() {
                return Err(format!("Could not connect to {host} (err {}).", GetLastError()));
            }

            let wverb = wide("GET");
            let wpath = wide(path);
            let req = Handle(WinHttpOpenRequest(
                conn.0,
                wverb.as_ptr(),
                wpath.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ));
            if req.0.is_null() {
                return Err(format!("Could not prepare HTTPS request (err {}).", GetLastError()));
            }

            let (hdr_ptr, hdr_len) = match extra_headers {
                Some(h) => {
                    let w = wide(h);
                    (Some(w), (h.encode_utf16().count()) as u32)
                }
                None => (None, 0),
            };
            let ok = WinHttpSendRequest(
                req.0,
                hdr_ptr.as_ref().map_or(null(), |v| v.as_ptr()),
                hdr_len,
                null(),
                0,
                0,
                0,
            );
            if ok == 0 {
                return Err("Could not reach GitHub (check your internet connection).".into());
            }
            if WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0 {
                return Err("No response from GitHub (connection timed out or interrupted).".into());
            }

            let mut status: u32 = 0;
            let mut status_len = std::mem::size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                &mut status as *mut _ as *mut _,
                &mut status_len,
                std::ptr::null_mut(),
            );
            if status == 403 || status == 429 {
                return Err("GitHub API rate limit reached — please try again in a few minutes.".into());
            }
            if status == 404 {
                return Err("No published release found on GitHub yet.".into());
            }
            if status != 200 {
                return Err(format!("GitHub returned HTTP {status}."));
            }

            let mut content_len: u64 = 0;
            let mut cl_size = std::mem::size_of::<u64>() as u32;
            let has_cl = WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
                null(),
                &mut content_len as *mut _ as *mut _,
                &mut cl_size,
                std::ptr::null_mut(),
            ) != 0;
            let total = if has_cl { content_len } else { 0 };
            if total > max_bytes {
                return Err("Update file exceeds safe size limit.".into());
            }

            let mut downloaded: u64 = 0;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err("Update canceled.".into());
                }
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(req.0, &mut avail) == 0 {
                    return Err("Download interrupted while reading response.".into());
                }
                if avail == 0 {
                    break;
                }
                let to_read = (avail as usize).min(buf.len()) as u32;
                let mut read: u32 = 0;
                if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), to_read, &mut read) == 0 {
                    return Err("Download interrupted while receiving data.".into());
                }
                if read == 0 {
                    break;
                }
                downloaded = downloaded.saturating_add(read as u64);
                if downloaded > max_bytes {
                    return Err("Update file exceeded safe size limit.".into());
                }
                on_chunk(&buf[..read as usize], downloaded, total)?;
            }
            super::validate_download_length(downloaded, total)?;
            Ok(())
        }
    }
}

fn validate_download_length(downloaded: u64, expected_len: u64) -> Result<(), String> {
    if downloaded == 0 {
        return Err("Received an empty response from the server.".into());
    }
    if expected_len > 0 && downloaded != expected_len {
        return Err(format!(
            "Download incomplete ({downloaded} of {expected_len} bytes received) — please try again."
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
mod http {
    use std::sync::atomic::AtomicBool;
    pub fn get_stream(
        _url: &str,
        _extra_headers: Option<&str>,
        _max_bytes: u64,
        _cancel: &AtomicBool,
        _on_chunk: impl FnMut(&[u8], u64, u64) -> Result<(), String>,
    ) -> Result<(), String> {
        Err("Auto-update is only supported on Windows.".into())
    }
}

fn fetch_bytes(url: &str, headers: Option<&str>, max_bytes: u64, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    http::get_stream(url, headers, max_bytes, cancel, |chunk, _, _| {
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

fn fetch_latest_release(cancel: &AtomicBool) -> Result<ReleaseInfo, String> {
    let bytes = fetch_bytes(
        LATEST_API_URL,
        Some("Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"),
        MAX_JSON_BYTES,
        cancel,
    )?;
    parse_release_json(&bytes)
}

fn download_and_verify(
    info: &ReleaseInfo,
    cancel: &AtomicBool,
    shared: &Arc<Mutex<UpdateState>>,
    ctx: &egui::Context,
) -> Result<PathBuf, String> {
    // 1. Fetch expected SHA-256 checksum if published on this release
    let expected_sha = if let Some(ref sha_url) = info.sha256_url {
        let bytes = fetch_bytes(sha_url, None, 4096, cancel)?;
        let txt = String::from_utf8_lossy(&bytes);
        let parsed = parse_sha256_file(&txt)
            .ok_or_else(|| "Published MicFilter.exe.sha256 file has an invalid format.".to_string())?;
        Some(parsed)
    } else {
        None
    };

    // 2. Stream MicFilter.exe directly into `<current_exe>.new` (same directory, never %TEMP%)
    let cur = std::env::current_exe().map_err(|e| format!("Could not locate current executable: {e}"))?;
    let staged = staged_exe_path(&cur);
    let mut file = File::create(&staged).map_err(|e| format!("Could not create staged update file: {e}"))?;
    let mut hasher = Sha256::new();
    let fallback_total = info.exe_size;
    let mut last_ui_push: Option<Instant> = None;
    let mut actual_bytes: u64 = 0;

    let dl_res = http::get_stream(&info.exe_url, None, MAX_EXE_BYTES, cancel, |chunk, downloaded, total| {
        file.write_all(chunk).map_err(|e| format!("Disk write error: {e}"))?;
        hasher.update(chunk);
        actual_bytes = downloaded;
        let eff_total = if total > 0 { total } else { fallback_total };
        let due = last_ui_push.is_none_or(|t| t.elapsed() >= Duration::from_millis(80));
        if due || (eff_total > 0 && downloaded >= eff_total) {
            last_ui_push = Some(Instant::now());
            if let Ok(mut g) = shared.lock() {
                *g = UpdateState::Downloading {
                    info: info.clone(),
                    downloaded,
                    total: eff_total,
                };
            }
            ctx.request_repaint();
        }
        Ok(())
    });
    let _ = file.flush();
    drop(file);

    if let Err(e) = dl_res {
        let _ = fs::remove_file(&staged);
        return Err(e);
    }

    if let Err(e) = validate_download_length(actual_bytes, info.exe_size) {
        let _ = fs::remove_file(&staged);
        return Err(e);
    }

    // 3. Verify PE header & SHA-256 integrity before marking ready
    if let Err(e) = verify_pe_header(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(e);
    }
    if let Some(expected) = expected_sha {
        let actual = hasher.finalize_hex();
        if actual != expected {
            let _ = fs::remove_file(&staged);
            return Err("Update checksum mismatch (SHA-256 verification failed).".into());
        }
    }

    Ok(staged)
}

// ---------------------------------------------------------------------------
// Background Update Manager (non-blocking for UI & audio)
// ---------------------------------------------------------------------------
pub struct UpdateManager {
    ctx: egui::Context,
    state: Arc<Mutex<UpdateState>>,
    cancel: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    last_check: Option<Instant>,
}

impl UpdateManager {
    pub fn new(ctx: egui::Context) -> Self {
        Self {
            ctx,
            state: Arc::new(Mutex::new(UpdateState::Idle)),
            cancel: Arc::new(AtomicBool::new(false)),
            busy: Arc::new(AtomicBool::new(false)),
            last_check: None,
        }
    }

    pub fn snapshot(&self) -> UpdateState {
        self.state.lock().map(|g| g.clone()).unwrap_or(UpdateState::Idle)
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    pub fn staged_ready(&self) -> Option<(ReleaseInfo, PathBuf)> {
        match self.snapshot() {
            UpdateState::Ready { info, staged_path } if staged_path.exists() => Some((info, staged_path)),
            _ => None,
        }
    }

    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn check_now(&mut self, silent: bool, auto_download: bool, skip_version: &str) {
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        if !silent && self.last_check.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            self.busy.store(false, Ordering::Release);
            return;
        }
        self.last_check = Some(Instant::now());
        self.cancel.store(false, Ordering::Release);
        let existing_ready = self.staged_ready();
        if let Ok(mut g) = self.state.lock() {
            *g = UpdateState::Checking;
        }
        let state = self.state.clone();
        let cancel = self.cancel.clone();
        let busy = self.busy.clone();
        let ctx = self.ctx.clone();
        let skip = skip_version.to_string();

        let spawn_res = std::thread::Builder::new().name("mic-filter-upd".into()).spawn(move || {
            let final_state = match fetch_latest_release(&cancel) {
                Ok(info) => {
                    if !is_newer_version(&info.version, CURRENT_VERSION) {
                        UpdateState::UpToDate { checked_at: Instant::now() }
                    } else if let Some((ref ready_info, ref ready_path)) = existing_ready {
                        if ready_info.version == info.version && ready_path.exists() {
                            UpdateState::Ready { info, staged_path: ready_path.clone() }
                        } else if silent && !skip.is_empty() && skip == info.version {
                            UpdateState::Idle
                        } else if auto_download {
                            if let Ok(mut g) = state.lock() {
                                *g = UpdateState::Downloading {
                                    info: info.clone(),
                                    downloaded: 0,
                                    total: info.exe_size,
                                };
                            }
                            ctx.request_repaint();
                            match download_and_verify(&info, &cancel, &state, &ctx) {
                                Ok(staged_path) => UpdateState::Ready { info, staged_path },
                                Err(e) => {
                                    if silent {
                                        UpdateState::Available(info)
                                    } else {
                                        UpdateState::Error(e)
                                    }
                                }
                            }
                        } else {
                            UpdateState::Available(info)
                        }
                    } else if silent && !skip.is_empty() && skip == info.version {
                        UpdateState::Idle
                    } else if auto_download {
                        if let Ok(mut g) = state.lock() {
                            *g = UpdateState::Downloading {
                                info: info.clone(),
                                downloaded: 0,
                                total: info.exe_size,
                            };
                        }
                        ctx.request_repaint();
                        match download_and_verify(&info, &cancel, &state, &ctx) {
                            Ok(staged_path) => UpdateState::Ready { info, staged_path },
                            Err(e) => {
                                if silent {
                                    // Keep the update available for manual download if background fetch fails
                                    UpdateState::Available(info)
                                } else {
                                    UpdateState::Error(e)
                                }
                            }
                        }
                    } else {
                        UpdateState::Available(info)
                    }
                }
                Err(e) => {
                    if silent {
                        UpdateState::Idle
                    } else {
                        UpdateState::Error(e)
                    }
                }
            };
            if let Ok(mut g) = state.lock() {
                *g = final_state;
            }
            busy.store(false, Ordering::Release);
            ctx.request_repaint();
        });
        if let Err(e) = spawn_res {
            if let Ok(mut g) = self.state.lock() {
                *g = if silent {
                    UpdateState::Idle
                } else {
                    UpdateState::Error(format!("Could not start update check thread: {e}"))
                };
            }
            self.busy.store(false, Ordering::Release);
            self.ctx.request_repaint();
        }
    }

    pub fn download(&mut self, info: ReleaseInfo) {
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        self.cancel.store(false, Ordering::Release);
        if let Ok(mut g) = self.state.lock() {
            *g = UpdateState::Downloading {
                info: info.clone(),
                downloaded: 0,
                total: info.exe_size,
            };
        }
        let state = self.state.clone();
        let cancel = self.cancel.clone();
        let busy = self.busy.clone();
        let ctx = self.ctx.clone();

        let spawn_res = std::thread::Builder::new().name("mic-filter-upd-dl".into()).spawn(move || {
            let next = match download_and_verify(&info, &cancel, &state, &ctx) {
                Ok(staged_path) => UpdateState::Ready { info, staged_path },
                Err(e) => {
                    if cancel.load(Ordering::Acquire) {
                        UpdateState::Available(info)
                    } else {
                        UpdateState::Error(e)
                    }
                }
            };
            if let Ok(mut g) = state.lock() {
                *g = next;
            }
            busy.store(false, Ordering::Release);
            ctx.request_repaint();
        });
        if let Err(e) = spawn_res {
            if let Ok(mut g) = self.state.lock() {
                *g = UpdateState::Error(format!("Could not start download thread: {e}"));
            }
            self.busy.store(false, Ordering::Release);
            self.ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison() {
        assert_eq!(parse_semver("v1.0.0"), Some((1, 0, 0)));
        assert_eq!(parse_semver("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver("V2.4"), Some((2, 4, 0)));
        assert_eq!(parse_semver("v1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("not-a-ver"), None);
        assert!(is_newer_version("v1.1.0", "1.0.0"));
        assert!(is_newer_version("1.0.1", "1.0.0"));
        assert!(is_newer_version("2.0.0", "1.9.9"));
        assert!(!is_newer_version("v1.0.0", "1.0.0"));
        assert!(!is_newer_version("v1.0.0", "1.1.0"));
    }

    #[test]
    fn download_length_validation_catches_empty_and_truncated_streams() {
        assert!(validate_download_length(0, 0).is_err());
        assert!(validate_download_length(0, 1024).is_err());
        assert!(validate_download_length(512, 1024).is_err());
        assert!(validate_download_length(2048, 1024).is_err());
        assert!(validate_download_length(1024, 1024).is_ok());
        assert!(validate_download_length(1024, 0).is_ok()); // chunked transfer without Content-Length
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Streaming chunked update must match one-shot
        let msg = b"The quick brown fox jumps over the lazy dog 0123456789 repeated!".repeat(17);
        let mut s = Sha256::new();
        for chunk in msg.chunks(13) {
            s.update(chunk);
        }
        assert_eq!(s.finalize_hex(), sha256_hex(&msg));
    }

    #[test]
    fn sha256_file_and_release_json_parsing() {
        let valid_hash = "02fed6ac6cc56fd211b36168e0314acaaae10522001a84aa2e44a3906bc47d2a";
        assert_eq!(
            parse_sha256_file(&format!("\u{feff}{valid_hash}  MicFilter.exe\r\n")),
            Some(valid_hash.to_string())
        );
        assert_eq!(parse_sha256_file("short"), None);

        let sample = br#"{
            "tag_name": "v1.2.0",
            "name": "Mic Filter v1.2.0",
            "body": "- Added auto-updater",
            "html_url": "https://github.com/PicarUn/mic-filter/releases/tag/v1.2.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "MicFilter.exe",
                    "browser_download_url": "https://github.com/PicarUn/mic-filter/releases/download/v1.2.0/MicFilter.exe",
                    "size": 10700000
                },
                {
                    "name": "MicFilter.exe.sha256",
                    "browser_download_url": "https://github.com/PicarUn/mic-filter/releases/download/v1.2.0/MicFilter.exe.sha256",
                    "size": 79
                }
            ]
        }"#;
        let rel = parse_release_json(sample).unwrap();
        assert_eq!(rel.version, "1.2.0");
        assert_eq!(rel.tag, "v1.2.0");
        assert!(rel.sha256_url.is_some());
        assert!(parse_https_url("http://github.com/foo").is_err());
        assert!(parse_https_url("https://evil.example.com/MicFilter.exe").is_err());
        assert_eq!(
            staged_exe_path(Path::new("C:\\Apps\\MicFilter.exe")),
            PathBuf::from("C:\\Apps\\MicFilter.exe.new")
        );
        assert_eq!(
            backup_exe_path(Path::new("C:\\Apps\\MicFilter.exe")),
            PathBuf::from("C:\\Apps\\MicFilter.exe.old")
        );
    }

    #[test]
    #[ignore = "hits live GitHub Releases API over WinHTTP"]
    fn live_github_release_and_sha256_fetch() {
        let cancel = AtomicBool::new(false);
        let rel = fetch_latest_release(&cancel).expect("fetch latest GitHub release");
        println!("Fetched release: {} ({}) size={}", rel.tag, rel.version, rel.exe_size);
        assert!(parse_semver(&rel.version).is_some());
        if let Some(ref sha_url) = rel.sha256_url {
            let bytes = fetch_bytes(sha_url, None, 4096, &cancel).expect("fetch sha256 asset across redirect");
            let txt = String::from_utf8_lossy(&bytes);
            let parsed = parse_sha256_file(&txt).expect("valid 64-hex sha256");
            println!("Fetched SHA-256 via redirect: {parsed}");
            assert_eq!(parsed.len(), 64);
        }
    }
}
