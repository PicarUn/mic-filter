//! Self-updater backed by GitHub Releases (`PicarUn/mic-filter`).
//!
//! Uses native Windows WinHTTP (OS TLS + system proxy, zero extra crates),
//! streams downloads directly next to the running executable (`MicFilter.exe.new`),
//! verifies the SHA-256 digest against the published `MicFilter.exe.sha256` asset,
//! and applies updates via atomic same-directory rename-swap without UAC or batch scripts.

use eframe::egui;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_PAGE_URL: &str = "https://github.com/PicarUn/mic-filter/releases";
const LATEST_API_URL: &str = "https://api.github.com/repos/PicarUn/mic-filter/releases/latest";
const ETAG_CACHE_FILENAME: &str = "update_etag.json";
const MAX_ETAG_BYTES: usize = 256;
const MAX_JSON_BYTES: u64 = 512 * 1024;
const MAX_EXE_BYTES: u64 = 128 * 1024 * 1024;
const MIN_EXE_BYTES: u64 = 512 * 1024;

/// Default interval between background tray update checks for long-running sessions.
#[allow(dead_code)]
pub const PERIODIC_CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub name: String,
    pub notes: String,
    pub html_url: String,
    pub exe_url: String,
    pub exe_size: u64,
    pub sha256_url: String,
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

fn is_prerelease_tag(raw: &str) -> bool {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let without_build = s.split('+').next().unwrap_or(s);
    without_build.contains('-')
}

pub fn is_newer_version(remote: &str, current: &str) -> bool {
    match (parse_semver(remote), parse_semver(current)) {
        (Some(r), Some(c)) => {
            let r_stable = !is_prerelease_tag(remote);
            let c_stable = !is_prerelease_tag(current);
            (r, r_stable) > (c, c_stable)
        }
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

pub fn partial_exe_path(current_exe: &Path) -> PathBuf {
    append_suffix(current_exe, ".part")
}

pub fn backup_exe_path(current_exe: &Path) -> PathBuf {
    append_suffix(current_exe, ".old")
}

/// Fallback staging directory used when the install directory (e.g. `Program Files`) is read-only.
pub fn fallback_updates_dir() -> PathBuf {
    crate::settings::data_dir().join("updates")
}

fn sanitize_version_for_filename(version: &str) -> String {
    let cleaned: String = version
        .trim()
        .trim_start_matches(['v', 'V'])
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let trimmed = cleaned.trim_matches(['.', '-']);
    if trimmed.is_empty() {
        "update".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Staging file path inside `updates_dir` when the executable's install folder is not writable.
pub fn fallback_staged_exe_path(updates_dir: &Path, version: &str) -> PathBuf {
    updates_dir.join(format!("MicFilter-v{}.exe", sanitize_version_for_filename(version)))
}

fn probe_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(".mic_filter_write_probe_{}_{seq}.tmp", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Returns `true` if the running executable's directory permits writing staged updates in place.
#[allow(dead_code)]
pub fn is_install_dir_writable() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(probe_dir_writable))
        .unwrap_or(false)
}

fn same_parent_dir(a: &Path, b: &Path) -> bool {
    let (Some(pa), Some(pb)) = (a.parent(), b.parent()) else {
        return false;
    };
    if pa == pb {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(pa), fs::canonicalize(pb)) {
        return ca == cb;
    }
    #[cfg(windows)]
    {
        pa.to_string_lossy().eq_ignore_ascii_case(&pb.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Returns `true` if `staged_path` was placed in the fallback updates folder instead of beside `current_exe`.
#[allow(dead_code)]
pub fn is_fallback_staged_path(staged_path: &Path) -> bool {
    std::env::current_exe()
        .ok()
        .is_some_and(|cur| !same_parent_dir(staged_path, &cur))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StagingTarget {
    part_path: PathBuf,
    staged_path: PathBuf,
    in_place: bool,
}

fn select_staging_target(cur_exe: &Path, fallback_dir: &Path, version: &str) -> Result<StagingTarget, String> {
    if cur_exe.parent().is_some_and(probe_dir_writable) {
        return Ok(StagingTarget {
            part_path: partial_exe_path(cur_exe),
            staged_path: staged_exe_path(cur_exe),
            in_place: true,
        });
    }
    make_fallback_staging_target(fallback_dir, version)
}

fn make_fallback_staging_target(fallback_dir: &Path, version: &str) -> Result<StagingTarget, String> {
    fs::create_dir_all(fallback_dir).map_err(|e| {
        format!(
            "Install folder is read-only and fallback update folder '{}' could not be created: {e}",
            fallback_dir.display()
        )
    })?;
    let staged_path = fallback_staged_exe_path(fallback_dir, version);
    let part_path = append_suffix(&staged_path, ".part");
    Ok(StagingTarget { part_path, staged_path, in_place: false })
}

fn format_readonly_install_error(cur_exe: &Path, staged_path: &Path) -> String {
    let dir_display = cur_exe
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| cur_exe.display().to_string());
    format!(
        "Install folder '{dir_display}' is read-only and requires Administrator rights to replace MicFilter.exe. \
         The SHA-256 verified update is saved at '{}' — copy it over MicFilter.exe as Administrator, \
         or download from {RELEASES_PAGE_URL}.",
        staged_path.display()
    )
}

fn cleanup_stale_partial_files_in(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("part")) {
            let _ = fs::remove_file(&path);
        }
    }
}

fn cleanup_binary_artifacts_for(current_exe: &Path, fallback_dir: Option<&Path>, remove_backup: bool) -> bool {
    let mut removed_backup = false;
    if remove_backup {
        let old = backup_exe_path(current_exe);
        if old.exists() {
            for _ in 0..8 {
                if fs::remove_file(&old).is_ok() {
                    removed_backup = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(120));
            }
        }
    }
    for leftover in [staged_exe_path(current_exe), partial_exe_path(current_exe)] {
        if leftover.exists() {
            let _ = fs::remove_file(&leftover);
        }
    }
    if let Some(dir) = fallback_dir {
        cleanup_stale_partial_files_in(dir);
    }
    removed_backup
}

static HEALTHY_CLEANUP_DONE: AtomicBool = AtomicBool::new(false);

/// Remove any leftover `.old` executable from a previous self-update (and stale `.new`/`.part` downloads).
/// Kept for compatibility; callers migrating to deferred rollback cleanup should call
/// [`cleanup_stale_downloads_on_startup`] early and [`cleanup_old_binary_after_healthy_start`]
/// once GUI + audio initialization succeeds.
#[allow(dead_code)]
pub fn cleanup_old_binary_on_startup() {
    let Ok(cur) = std::env::current_exe() else {
        return;
    };
    let fb = fallback_updates_dir();
    let _ = cleanup_binary_artifacts_for(&cur, Some(&fb), true);
}

/// Remove only stale `.new`/`.part` partial downloads on early startup while preserving
/// `MicFilter.exe.old` for rollback until [`cleanup_old_binary_after_healthy_start`] is called.
#[allow(dead_code)]
pub fn cleanup_stale_downloads_on_startup() {
    let Ok(cur) = std::env::current_exe() else {
        return;
    };
    let fb = fallback_updates_dir();
    let _ = cleanup_binary_artifacts_for(&cur, Some(&fb), false);
}

fn cleanup_old_backup_only(current_exe: &Path, spawn_retry_on_lock: bool) -> bool {
    let old = backup_exe_path(current_exe);
    if !old.exists() {
        return false;
    }
    match fs::remove_file(&old) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(_) => {
            if spawn_retry_on_lock {
                let _ = std::thread::Builder::new().name("mic-filter-old-rm".into()).spawn(move || {
                    for _ in 0..8 {
                        std::thread::sleep(Duration::from_millis(150));
                        match fs::remove_file(&old) {
                            Ok(()) => break,
                            Err(e) if e.kind() == ErrorKind::NotFound => break,
                            Err(_) => {}
                        }
                    }
                });
            }
            false
        }
    }
}

/// Delete the `MicFilter.exe.old` rollback backup once GUI + audio startup has succeeded.
/// Never touches `.new`/`.part` files so an already-started background download is never disturbed,
/// and offloads transient AV/sharing-lock retries to a background thread so the UI never stalls.
/// Safe to call repeatedly; performs cleanup at most once per process lifetime.
#[allow(dead_code)]
pub fn cleanup_old_binary_after_healthy_start() -> bool {
    if HEALTHY_CLEANUP_DONE.swap(true, Ordering::AcqRel) {
        return false;
    }
    let Ok(cur) = std::env::current_exe() else {
        return false;
    };
    cleanup_old_backup_only(&cur, true)
}

/// Returns `true` if a `MicFilter.exe.old` rollback backup currently exists beside the running executable.
#[allow(dead_code)]
pub fn has_rollback_backup() -> bool {
    std::env::current_exe()
        .ok()
        .is_some_and(|cur| backup_exe_path(&cur).exists())
}

fn verify_pe_header(path: &Path) -> Result<(), String> {
    use std::io::{Seek, SeekFrom};
    let mut f = File::open(path).map_err(|e| format!("Could not read staged update: {e}"))?;
    let meta = f.metadata().map_err(|e| format!("Could not inspect staged update: {e}"))?;
    let len = meta.len();
    if len < MIN_EXE_BYTES {
        return Err("Downloaded update file is unexpectedly small or incomplete.".into());
    }
    if len > MAX_EXE_BYTES {
        return Err("Downloaded update file exceeds maximum allowed size.".into());
    }
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos).map_err(|e| format!("Could not read update header: {e}"))?;
    if &dos[0..2] != b"MZ" {
        return Err("Downloaded file is not a valid Windows executable.".into());
    }
    let pe_off = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]) as u64;
    if pe_off < 64 || pe_off.saturating_add(6) > len {
        return Err("Downloaded executable has an invalid PE header offset.".into());
    }
    f.seek(SeekFrom::Start(pe_off))
        .map_err(|e| format!("Could not seek to PE header: {e}"))?;
    let mut pe_hdr = [0u8; 6];
    f.read_exact(&mut pe_hdr)
        .map_err(|e| format!("Could not read PE signature: {e}"))?;
    if &pe_hdr[0..4] != b"PE\0\0" {
        return Err("Downloaded file does not contain a valid PE signature.".into());
    }
    #[cfg(target_arch = "x86_64")]
    {
        let machine = u16::from_le_bytes([pe_hdr[4], pe_hdr[5]]);
        if machine != 0x8664 {
            return Err(format!(
                "Downloaded executable architecture (0x{machine:04X}) does not match x64 Windows."
            ));
        }
    }
    Ok(())
}

fn retry_fs_op<F>(mut op: F) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
{
    let mut last_err = None;
    for attempt in 0..5 {
        match op() {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("filesystem operation failed")))
}

fn swap_in_place_same_dir(cur: &Path, staged_path: &Path, user_staged_ref: &Path) -> Result<PathBuf, String> {
    let old = backup_exe_path(cur);
    if old.exists() {
        let _ = retry_fs_op(|| {
            if !old.exists() {
                return Ok(());
            }
            fs::remove_file(&old)
        });
    }
    retry_fs_op(|| fs::rename(cur, &old)).map_err(|e| {
        if e.kind() == ErrorKind::PermissionDenied {
            format_readonly_install_error(cur, user_staged_ref)
        } else {
            format!("Could not move current executable aside: {e}")
        }
    })?;
    if let Err(e) = retry_fs_op(|| fs::rename(staged_path, cur)) {
        let _ = retry_fs_op(|| fs::rename(&old, cur));
        return Err(if e.kind() == ErrorKind::PermissionDenied {
            format_readonly_install_error(cur, user_staged_ref)
        } else {
            format!("Could not install new executable: {e}")
        });
    }
    Ok(cur.to_path_buf())
}

fn swap_executable_in_place_impl(
    cur: &Path,
    staged_path: &Path,
    remove_fallback_on_success: bool,
) -> Result<PathBuf, String> {
    verify_pe_header(staged_path)?;
    if same_parent_dir(staged_path, cur) {
        return swap_in_place_same_dir(cur, staged_path, staged_path);
    }

    // Staged in fallback directory (e.g. `%LOCALAPPDATA%\Mic Filter\updates`):
    // if the install directory is not writable right now, return a clear actionable message
    // without disturbing the running binary or verified staged copy.
    if !cur.parent().is_some_and(probe_dir_writable) {
        return Err(format_readonly_install_error(cur, staged_path));
    }

    // Install directory is writable (e.g. elevated run): copy into the executable's folder
    // so the final swap remains an atomic same-volume rename.
    let local_staged = staged_exe_path(cur);
    fs::copy(staged_path, &local_staged).map_err(|e| {
        let _ = fs::remove_file(&local_staged);
        if e.kind() == ErrorKind::PermissionDenied {
            format_readonly_install_error(cur, staged_path)
        } else {
            format!("Could not copy staged update into install folder: {e}")
        }
    })?;
    if let Err(e) = verify_pe_header(&local_staged) {
        let _ = fs::remove_file(&local_staged);
        return Err(e);
    }
    match swap_in_place_same_dir(cur, &local_staged, staged_path) {
        Ok(path) => {
            if remove_fallback_on_success {
                let _ = fs::remove_file(staged_path);
            }
            Ok(path)
        }
        Err(e) => {
            let _ = fs::remove_file(&local_staged);
            Err(e)
        }
    }
}

fn swap_executable_in_place_for(cur: &Path, staged_path: &Path) -> Result<PathBuf, String> {
    swap_executable_in_place_impl(cur, staged_path, true)
}

/// Atomically replace the running executable with `staged_path` (same folder rename-swap).
/// Retries briefly to ride out transient Windows Defender sharing locks and rolls back cleanly on failure.
/// If `staged_path` was staged in the fallback folder because the install directory is read-only,
/// returns an actionable error pointing to the verified staged file instead of raw `Access Denied`.
#[allow(dead_code)]
pub fn swap_executable_in_place(staged_path: &Path) -> Result<PathBuf, String> {
    let cur = std::env::current_exe().map_err(|e| format!("Could not locate current executable: {e}"))?;
    swap_executable_in_place_for(&cur, staged_path)
}

/// Swap the running executable with `staged_path` and launch the updated binary immediately.
/// Caller MUST release the single-instance mutex and shut down tray/audio before calling this.
pub fn swap_and_relaunch(staged_path: &Path) -> Result<(), String> {
    let cur_exe = std::env::current_exe().map_err(|e| format!("Could not locate current executable: {e}"))?;
    let is_fallback = !same_parent_dir(staged_path, &cur_exe);
    let cur = swap_executable_in_place_impl(&cur_exe, staged_path, false)?;
    let old = backup_exe_path(&cur);
    let my_pid = std::process::id().to_string();

    let mut last_err = None;
    for attempt in 0..4 {
        match Command::new(&cur)
            .arg("--wait-pid")
            .arg(&my_pid)
            .arg("--updated-from")
            .arg(CURRENT_VERSION)
            .arg("--show")
            .spawn()
        {
            Ok(_) => {
                if is_fallback {
                    let _ = fs::remove_file(staged_path);
                }
                return Ok(());
            }
            Err(e) => {
                last_err = Some(e);
                if attempt < 3 {
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
        }
    }

    // Roll back with retries so the user is never left without a working binary.
    let rollback_dst = if !is_fallback {
        staged_path.to_path_buf()
    } else {
        staged_exe_path(&cur)
    };
    let moved_new_aside = !cur.exists() || retry_fs_op(|| fs::rename(&cur, &rollback_dst)).is_ok();
    if moved_new_aside && old.exists() {
        let _ = retry_fs_op(|| fs::rename(&old, &cur));
    }
    let e = last_err.unwrap_or_else(|| std::io::Error::other("spawn failed"));
    Err(format!("Could not start updated Mic Filter: {e}"))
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
    #[serde(default)]
    state: String,
}

fn parse_https_url(url: &str) -> Result<(&str, &str), String> {
    if url.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err("Refusing update URL containing control characters.".into());
    }
    let rest = if url.len() >= 8 && url.is_char_boundary(8) && url[..8].eq_ignore_ascii_case("https://") {
        &url[8..]
    } else {
        return Err("Refusing non-HTTPS update URL.".into());
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    let host_ok = [
        "api.github.com",
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "github-releases.githubusercontent.com",
    ]
    .iter()
    .any(|allowed| host.eq_ignore_ascii_case(allowed));
    if !host_ok {
        return Err(format!("Unexpected update host: {authority}"));
    }
    Ok((host, path))
}

fn resolve_redirect_url(current_host: &str, location: &str) -> Result<String, String> {
    let loc = location.trim();
    let resolved = if let Some(rest) = loc.strip_prefix("//") {
        format!("https://{rest}")
    } else if loc.starts_with('/') {
        format!("https://{current_host}{loc}")
    } else {
        loc.to_string()
    };
    let _ = parse_https_url(&resolved)?;
    Ok(resolved)
}

fn asset_ready(a: &GhAsset) -> bool {
    a.state.is_empty() || a.state.eq_ignore_ascii_case("uploaded")
}

fn parse_release_json(json: &[u8]) -> Result<ReleaseInfo, String> {
    let rel: GhRelease = serde_json::from_slice(json).map_err(|e| format!("Invalid GitHub release data: {e}"))?;
    if rel.draft || rel.prerelease || is_prerelease_tag(&rel.tag_name) {
        return Err("Latest release is not a stable release.".into());
    }
    let version = rel.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    if parse_semver(&version).is_none() {
        return Err(format!("Unrecognized release version tag: {}", rel.tag_name));
    }
    let exe_asset = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("MicFilter.exe") && asset_ready(a))
        .ok_or_else(|| "Latest GitHub release does not contain MicFilter.exe yet.".to_string())?;
    if exe_asset.size > MAX_EXE_BYTES || (exe_asset.size > 0 && exe_asset.size < MIN_EXE_BYTES) {
        return Err("Published MicFilter.exe asset has an unexpected file size.".into());
    }
    let _ = parse_https_url(&exe_asset.browser_download_url)?;
    let sha_asset = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("MicFilter.exe.sha256") && asset_ready(a))
        .ok_or_else(|| "Latest GitHub release does not contain MicFilter.exe.sha256 yet.".to_string())?;
    let _ = parse_https_url(&sha_asset.browser_download_url)?;
    let sha256_url = sha_asset.browser_download_url.clone();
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
// ETag conditional request cache (`update_etag.json`)
// ---------------------------------------------------------------------------
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct EtagCache {
    etag: String,
    release: ReleaseInfo,
}

fn etag_cache_path() -> PathBuf {
    crate::settings::data_dir().join(ETAG_CACHE_FILENAME)
}

fn sanitize_etag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ETAG_BYTES {
        return None;
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return None;
    }
    Some(trimmed.to_string())
}

fn validate_cached_release(info: &ReleaseInfo) -> bool {
    if info.tag.trim().is_empty() || is_prerelease_tag(&info.tag) {
        return false;
    }
    if parse_semver(&info.version).is_none() {
        return false;
    }
    if info.exe_size > MAX_EXE_BYTES || (info.exe_size > 0 && info.exe_size < MIN_EXE_BYTES) {
        return false;
    }
    if parse_https_url(&info.exe_url).is_err() || parse_https_url(&info.sha256_url).is_err() {
        return false;
    }
    info.html_url.starts_with("https://github.com/")
}

fn load_etag_cache_from(path: &Path) -> Option<EtagCache> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_JSON_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let mut cache: EtagCache = serde_json::from_slice(&bytes).ok()?;
    cache.etag = sanitize_etag(&cache.etag)?;
    if !validate_cached_release(&cache.release) {
        return None;
    }
    Some(cache)
}

fn save_etag_cache_to(path: &Path, cache: &EtagCache) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(cache).map_err(std::io::Error::other)?;
    let tmp_path = append_suffix(path, ".tmp");
    let write_res: std::io::Result<()> = (|| {
        let mut f = File::create(&tmp_path)?;
        f.write_all(&json)?;
        f.sync_all()
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = retry_fs_op(|| fs::rename(&tmp_path, path)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

fn build_latest_release_headers(cached_etag: Option<&str>) -> String {
    let mut headers = String::from("Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n");
    if let Some(etag) = cached_etag.and_then(sanitize_etag) {
        headers.push_str("If-None-Match: ");
        headers.push_str(&etag);
        headers.push_str("\r\n");
    }
    headers
}

// ---------------------------------------------------------------------------
// Native Windows HTTPS transport via WinHTTP (zero extra dependencies)
// ---------------------------------------------------------------------------
#[derive(Clone, Debug, PartialEq, Eq)]
enum StreamOutcome {
    Ok { etag: Option<String> },
    NotModified,
}

#[cfg(windows)]
mod http {
    use super::{parse_https_url, resolve_redirect_url, StreamOutcome, CURRENT_VERSION};
    use std::ffi::c_void;
    use std::ptr::null;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
        WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_SECURE_PROTOCOLS,
        WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_ETAG, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64,
        WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
    };

    /// Shared handle slot that lets `UpdateManager::cancel()` abort an in-flight synchronous
    /// WinHTTP call immediately while guaranteeing `WinHttpCloseHandle` is invoked at most once.
    pub(super) struct CancelSlot {
        handle: Mutex<isize>,
    }

    impl CancelSlot {
        pub(super) fn new() -> Self {
            Self { handle: Mutex::new(0) }
        }

        pub(super) fn abort(&self) {
            if let Ok(mut g) = self.handle.lock() {
                let raw = std::mem::replace(&mut *g, 0);
                if raw != 0 {
                    unsafe {
                        WinHttpCloseHandle(raw as *mut c_void);
                    }
                }
            }
        }
    }

    struct SessionGuard<'a> {
        slot: &'a CancelSlot,
    }

    impl<'a> SessionGuard<'a> {
        fn new(slot: &'a CancelSlot, h: *mut c_void) -> Self {
            if let Ok(mut g) = slot.handle.lock() {
                let prev = std::mem::replace(&mut *g, h as isize);
                if prev != 0 {
                    unsafe {
                        WinHttpCloseHandle(prev as *mut c_void);
                    }
                }
            }
            Self { slot }
        }
    }

    impl Drop for SessionGuard<'_> {
        fn drop(&mut self) {
            self.slot.abort();
        }
    }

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

    unsafe fn query_header_string(req: *mut c_void, query_flag: u32) -> Option<String> {
        let mut byte_len: u32 = 0;
        let _ = WinHttpQueryHeaders(
            req,
            query_flag,
            null(),
            std::ptr::null_mut(),
            &mut byte_len,
            std::ptr::null_mut(),
        );
        if byte_len == 0 || byte_len > 16 * 1024 {
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2) + 1];
        if WinHttpQueryHeaders(
            req,
            query_flag,
            null(),
            buf.as_mut_ptr().cast(),
            &mut byte_len,
            std::ptr::null_mut(),
        ) == 0
        {
            return None;
        }
        let n = (byte_len as usize / 2).min(buf.len());
        let end = buf[..n].iter().position(|&c| c == 0).unwrap_or(n);
        let value = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        (!value.is_empty()).then_some(value)
    }

    pub(super) fn get_stream(
        url: &str,
        extra_headers: Option<&str>,
        max_bytes: u64,
        cancel: &AtomicBool,
        cancel_slot: &CancelSlot,
        mut on_chunk: impl FnMut(&[u8], u64, u64) -> Result<(), String>,
    ) -> Result<StreamOutcome, String> {
        if cancel.load(Ordering::Acquire) {
            return Err("Update canceled.".into());
        }
        let (init_host, _) = parse_https_url(url)?;
        let initial_host = init_host.to_string();
        let total_deadline = Instant::now()
            + if max_bytes <= 1024 * 1024 {
                Duration::from_secs(30)
            } else {
                Duration::from_secs(300)
            };

        unsafe {
            let ua = wide(&format!("MicFilter/{CURRENT_VERSION}"));
            let session_raw = WinHttpOpen(ua.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0);
            if session_raw.is_null() {
                return Err(format!("Could not open Windows HTTP session (err {}).", GetLastError()));
            }
            let _session_guard = SessionGuard::new(cancel_slot, session_raw);
            if cancel.load(Ordering::Acquire) {
                return Err("Update canceled.".into());
            }
            let _ = WinHttpSetTimeouts(session_raw, 10_000, 10_000, 15_000, 15_000);

            // Best-effort restrict to TLS 1.2+ (fall back to TLS 1.2 if older Windows rejects TLS 1.3 flag).
            let tls_12_13 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
            if WinHttpSetOption(
                session_raw,
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                &tls_12_13 as *const _ as *const _,
                std::mem::size_of::<u32>() as u32,
            ) == 0
            {
                let tls_12 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
                let _ = WinHttpSetOption(
                    session_raw,
                    WINHTTP_OPTION_SECURE_PROTOCOLS,
                    &tls_12 as *const _ as *const _,
                    std::mem::size_of::<u32>() as u32,
                );
            }

            // Disable automatic redirects so every redirect hop is explicitly checked against `parse_https_url`.
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            if WinHttpSetOption(
                session_raw,
                WINHTTP_OPTION_REDIRECT_POLICY,
                &policy as *const _ as *const _,
                std::mem::size_of::<u32>() as u32,
            ) == 0
            {
                return Err(format!("Could not configure HTTP redirect policy (err {}).", GetLastError()));
            }

            let mut current_url = url.to_string();
            for _hop in 0..=5 {
                if cancel.load(Ordering::Acquire) {
                    return Err("Update canceled.".into());
                }
                if Instant::now() > total_deadline {
                    return Err("Update request timed out.".into());
                }
                let (host, path) = parse_https_url(&current_url)?;
                let send_headers = if host.eq_ignore_ascii_case(&initial_host) {
                    extra_headers
                } else {
                    None
                };

                let whost = wide(host);
                let conn = Handle(WinHttpConnect(session_raw, whost.as_ptr(), 443, 0));
                if conn.0.is_null() {
                    if cancel.load(Ordering::Acquire) {
                        return Err("Update canceled.".into());
                    }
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
                    if cancel.load(Ordering::Acquire) {
                        return Err("Update canceled.".into());
                    }
                    return Err(format!("Could not prepare HTTPS request (err {}).", GetLastError()));
                }

                let (hdr_ptr, hdr_len) = match send_headers {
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
                    if cancel.load(Ordering::Acquire) {
                        return Err("Update canceled.".into());
                    }
                    return Err(format!(
                        "Could not reach update server (check your internet connection; err {}).",
                        GetLastError()
                    ));
                }
                if cancel.load(Ordering::Acquire) {
                    return Err("Update canceled.".into());
                }
                if WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0 {
                    if cancel.load(Ordering::Acquire) {
                        return Err("Update canceled.".into());
                    }
                    return Err(format!(
                        "No response from update server (connection timed out or interrupted; err {}).",
                        GetLastError()
                    ));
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

                if matches!(status, 301 | 302 | 303 | 307 | 308) {
                    let loc = query_header_string(req.0, WINHTTP_QUERY_LOCATION)
                        .ok_or_else(|| format!("Update server returned HTTP {status} without a Location header."))?;
                    current_url = resolve_redirect_url(host, &loc)?;
                    continue;
                }

                if status == 304 {
                    return Ok(StreamOutcome::NotModified);
                }
                if status == 403 || status == 429 {
                    return Err("GitHub rate limit or access restriction reached — please try again in a few minutes.".into());
                }
                if status == 404 {
                    return Err("Requested update resource was not found on GitHub.".into());
                }
                if status != 200 {
                    return Err(format!("Update server returned HTTP {status}."));
                }

                let etag = query_header_string(req.0, WINHTTP_QUERY_ETAG);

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
                    if Instant::now() > total_deadline {
                        return Err("Download timed out before completing.".into());
                    }
                    let mut avail: u32 = 0;
                    if WinHttpQueryDataAvailable(req.0, &mut avail) == 0 {
                        if cancel.load(Ordering::Acquire) {
                            return Err("Update canceled.".into());
                        }
                        return Err(format!("Download interrupted while reading response (err {}).", GetLastError()));
                    }
                    if avail == 0 {
                        break;
                    }
                    let to_read = (avail as usize).min(buf.len()) as u32;
                    let mut read: u32 = 0;
                    if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), to_read, &mut read) == 0 {
                        if cancel.load(Ordering::Acquire) {
                            return Err("Update canceled.".into());
                        }
                        return Err(format!("Download interrupted while receiving data (err {}).", GetLastError()));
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
                return Ok(StreamOutcome::Ok { etag });
            }
            Err("Too many HTTP redirects while downloading update.".into())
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
    use super::StreamOutcome;
    use std::sync::atomic::AtomicBool;
    pub(super) struct CancelSlot;
    impl CancelSlot {
        pub(super) fn new() -> Self {
            Self
        }
        pub(super) fn abort(&self) {}
    }
    pub(super) fn get_stream(
        _url: &str,
        _extra_headers: Option<&str>,
        _max_bytes: u64,
        _cancel: &AtomicBool,
        _cancel_slot: &CancelSlot,
        _on_chunk: impl FnMut(&[u8], u64, u64) -> Result<(), String>,
    ) -> Result<StreamOutcome, String> {
        Err("Auto-update is only supported on Windows.".into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FetchOutcome {
    Ok { body: Vec<u8>, etag: Option<String> },
    NotModified,
}

fn fetch_bytes_with_etag(
    url: &str,
    headers: Option<&str>,
    max_bytes: u64,
    cancel: &AtomicBool,
    cancel_slot: &http::CancelSlot,
) -> Result<FetchOutcome, String> {
    let mut out = Vec::new();
    match http::get_stream(url, headers, max_bytes, cancel, cancel_slot, |chunk, _, _| {
        out.extend_from_slice(chunk);
        Ok(())
    })? {
        StreamOutcome::Ok { etag } => Ok(FetchOutcome::Ok { body: out, etag }),
        StreamOutcome::NotModified => Ok(FetchOutcome::NotModified),
    }
}

fn fetch_bytes(
    url: &str,
    headers: Option<&str>,
    max_bytes: u64,
    cancel: &AtomicBool,
    cancel_slot: &http::CancelSlot,
) -> Result<Vec<u8>, String> {
    match fetch_bytes_with_etag(url, headers, max_bytes, cancel, cancel_slot)? {
        FetchOutcome::Ok { body, .. } => Ok(body),
        FetchOutcome::NotModified => Err("Update server returned HTTP 304 unexpectedly.".into()),
    }
}

fn resolve_conditional_fetch(
    outcome: FetchOutcome,
    cached: Option<EtagCache>,
) -> Result<(ReleaseInfo, Option<EtagCache>), String> {
    match outcome {
        FetchOutcome::NotModified => match cached {
            Some(c) => Ok((c.release, None)),
            None => Err("Update server returned HTTP 304 without cached release data.".into()),
        },
        FetchOutcome::Ok { body, etag } => {
            let release = parse_release_json(&body)?;
            let updated_cache = etag
                .as_deref()
                .and_then(sanitize_etag)
                .map(|clean_etag| EtagCache { etag: clean_etag, release: release.clone() });
            Ok((release, updated_cache))
        }
    }
}

fn apply_etag_cache_update(cache_path: &Path, was_not_modified: bool, updated_cache: Option<&EtagCache>) {
    if let Some(new_cache) = updated_cache {
        let _ = save_etag_cache_to(cache_path, new_cache);
    } else if !was_not_modified {
        // Server returned 200 OK without a valid ETag — remove any stale cached ETag.
        let _ = fs::remove_file(cache_path);
    }
}

fn fetch_latest_release_with_cache(
    cache_path: &Path,
    cancel: &AtomicBool,
    cancel_slot: &http::CancelSlot,
) -> Result<ReleaseInfo, String> {
    let cached = load_etag_cache_from(cache_path);
    let headers = build_latest_release_headers(cached.as_ref().map(|c| c.etag.as_str()));
    let outcome = fetch_bytes_with_etag(LATEST_API_URL, Some(&headers), MAX_JSON_BYTES, cancel, cancel_slot)?;
    let was_not_modified = matches!(outcome, FetchOutcome::NotModified);
    let (release, updated_cache) = resolve_conditional_fetch(outcome, cached)?;
    apply_etag_cache_update(cache_path, was_not_modified, updated_cache.as_ref());
    Ok(release)
}

fn fetch_latest_release(cancel: &AtomicBool, cancel_slot: &http::CancelSlot) -> Result<ReleaseInfo, String> {
    fetch_latest_release_with_cache(&etag_cache_path(), cancel, cancel_slot)
}

fn download_and_verify(
    info: &ReleaseInfo,
    cancel: &AtomicBool,
    cancel_slot: &http::CancelSlot,
    shared: &Arc<Mutex<UpdateState>>,
    ctx: &egui::Context,
) -> Result<PathBuf, String> {
    // 1. Always fetch and require expected SHA-256 checksum
    let sha_bytes = fetch_bytes(&info.sha256_url, None, 4096, cancel, cancel_slot)?;
    let sha_txt = String::from_utf8_lossy(&sha_bytes);
    let expected_sha = parse_sha256_file(&sha_txt)
        .ok_or_else(|| "Published MicFilter.exe.sha256 file has an invalid format.".to_string())?;

    // 2. Choose staging paths: beside `current_exe` when writable, or `data_dir/updates` if read-only.
    let cur = std::env::current_exe().map_err(|e| format!("Could not locate current executable: {e}"))?;
    let fallback_dir = fallback_updates_dir();
    let mut target = select_staging_target(&cur, &fallback_dir, &info.version)?;
    let mut file = match File::create(&target.part_path) {
        Ok(f) => f,
        Err(e) if target.in_place && e.kind() == ErrorKind::PermissionDenied => {
            target = make_fallback_staging_target(&fallback_dir, &info.version)?;
            File::create(&target.part_path)
                .map_err(|fe| format!("Could not create fallback update file: {fe}"))?
        }
        Err(e) => return Err(format!("Could not create partial update file: {e}")),
    };
    let part = target.part_path;
    let staged = target.staged_path;
    let mut hasher = Sha256::new();
    let fallback_total = info.exe_size;
    let mut last_ui_push: Option<Instant> = None;
    let mut actual_bytes: u64 = 0;

    let dl_res = http::get_stream(&info.exe_url, None, MAX_EXE_BYTES, cancel, cancel_slot, |chunk, downloaded, total| {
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
    })
    .and_then(|outcome| match outcome {
        StreamOutcome::Ok { .. } => Ok(()),
        StreamOutcome::NotModified => Err("Update server returned HTTP 304 unexpectedly.".into()),
    });
    let sync_res = if dl_res.is_ok() {
        file.sync_all().map_err(|e| format!("Disk sync error: {e}"))
    } else {
        Ok(())
    };
    drop(file);

    if let Err(e) = dl_res.and(sync_res) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }

    if let Err(e) = validate_download_length(actual_bytes, info.exe_size) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }

    // 3. Verify PE/COFF header & SHA-256 integrity BEFORE promoting `.part` -> `.new`
    if let Err(e) = verify_pe_header(&part) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    let actual_sha = hasher.finalize_hex();
    if actual_sha != expected_sha {
        let _ = fs::remove_file(&part);
        return Err("Update checksum mismatch (SHA-256 verification failed).".into());
    }

    if let Err(e) = retry_fs_op(|| {
        if staged.exists() {
            let _ = fs::remove_file(&staged);
        }
        fs::rename(&part, &staged)
    }) {
        let _ = fs::remove_file(&part);
        return Err(format!("Could not finalize staged update file: {e}"));
    }

    Ok(staged)
}

// ---------------------------------------------------------------------------
// Background Update Manager (non-blocking for UI & audio)
// ---------------------------------------------------------------------------
struct BusyGuard {
    busy: Arc<AtomicBool>,
    ctx: egui::Context,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
        self.ctx.request_repaint();
    }
}

fn should_run_periodic_check(
    enabled: bool,
    interval: Duration,
    busy: bool,
    state: &UpdateState,
    last_activity: Instant,
    now: Instant,
) -> bool {
    if !enabled || interval.is_zero() || busy {
        return false;
    }
    if matches!(
        state,
        UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Ready { .. }
    ) {
        return false;
    }
    now.saturating_duration_since(last_activity) >= interval
}

pub struct UpdateManager {
    ctx: egui::Context,
    state: Arc<Mutex<UpdateState>>,
    cancel: Arc<AtomicBool>,
    cancel_slot: Arc<http::CancelSlot>,
    busy: Arc<AtomicBool>,
    created_at: Instant,
    last_check: Option<Instant>,
}

impl Drop for UpdateManager {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.cancel_slot.abort();
    }
}

impl UpdateManager {
    pub fn new(ctx: egui::Context) -> Self {
        Self {
            ctx,
            state: Arc::new(Mutex::new(UpdateState::Idle)),
            cancel: Arc::new(AtomicBool::new(false)),
            cancel_slot: Arc::new(http::CancelSlot::new()),
            busy: Arc::new(AtomicBool::new(false)),
            created_at: Instant::now(),
            last_check: None,
        }
    }

    pub fn snapshot(&self) -> UpdateState {
        let Ok(mut g) = self.state.lock() else {
            return UpdateState::Idle;
        };
        if let UpdateState::Ready { ref info, ref staged_path } = *g {
            if !staged_path.exists() {
                let downgraded = UpdateState::Available(info.clone());
                *g = downgraded.clone();
                return downgraded;
            }
        }
        g.clone()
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
        self.cancel_slot.abort();
    }

    /// Trigger a silent background check if `enabled` is true, `interval` has elapsed since
    /// startup or the last check, and no check/download/staged update is already in progress.
    /// Returns `true` when a check was started.
    #[allow(dead_code)]
    pub fn maybe_periodic_check(
        &mut self,
        enabled: bool,
        interval: Duration,
        auto_download: bool,
        skip_version: &str,
    ) -> bool {
        let snap = self.snapshot();
        let last = self.last_check.unwrap_or(self.created_at);
        if !should_run_periodic_check(enabled, interval, self.is_busy(), &snap, last, Instant::now()) {
            return false;
        }
        self.check_now(true, auto_download, skip_version);
        true
    }

    /// Time remaining until the next periodic background check is due, or `None` when periodic
    /// checking is disabled or paused (already checking, downloading, or staged).
    #[allow(dead_code)]
    pub fn next_periodic_check_in(&self, enabled: bool, interval: Duration) -> Option<Duration> {
        if !enabled || interval.is_zero() || self.is_busy() {
            return None;
        }
        if matches!(
            self.snapshot(),
            UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Ready { .. }
        ) {
            return None;
        }
        let elapsed = self.last_check.unwrap_or(self.created_at).elapsed();
        Some(interval.saturating_sub(elapsed))
    }

    /// Elapsed time since the most recent update check started, if any.
    #[allow(dead_code)]
    pub fn last_check_elapsed(&self) -> Option<Duration> {
        self.last_check.map(|t| t.elapsed())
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
        let existing_for_err = existing_ready.clone();
        if let Ok(mut g) = self.state.lock() {
            *g = UpdateState::Checking;
        }
        let state = self.state.clone();
        let cancel = self.cancel.clone();
        let cancel_slot = self.cancel_slot.clone();
        let busy = self.busy.clone();
        let ctx = self.ctx.clone();
        let skip = skip_version.to_string();

        let spawn_res = std::thread::Builder::new().name("mic-filter-upd".into()).spawn(move || {
            let _busy_guard = BusyGuard { busy, ctx: ctx.clone() };
            let final_state = match fetch_latest_release(&cancel, &cancel_slot) {
                Ok(info) => {
                    let already_staged = existing_ready.as_ref().and_then(|(ri, rp)| {
                        (ri.version == info.version
                            && ri.exe_size == info.exe_size
                            && ri.exe_url == info.exe_url
                            && rp.exists())
                        .then(|| rp.clone())
                    });
                    if !is_newer_version(&info.version, CURRENT_VERSION) {
                        UpdateState::UpToDate { checked_at: Instant::now() }
                    } else if let Some(ready_path) = already_staged {
                        UpdateState::Ready { info, staged_path: ready_path }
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
                        match download_and_verify(&info, &cancel, &cancel_slot, &state, &ctx) {
                            Ok(staged_path) => UpdateState::Ready { info, staged_path },
                            Err(e) => {
                                if cancel.load(Ordering::Acquire) || silent {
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
                    if let Some((ri, rp)) = existing_ready.filter(|(_, p)| p.exists()) {
                        UpdateState::Ready { info: ri, staged_path: rp }
                    } else if silent || cancel.load(Ordering::Acquire) {
                        UpdateState::Idle
                    } else {
                        UpdateState::Error(e)
                    }
                }
            };
            if let Ok(mut g) = state.lock() {
                *g = final_state;
            }
        });
        if let Err(e) = spawn_res {
            if let Ok(mut g) = self.state.lock() {
                *g = if let Some((ri, rp)) = existing_for_err.filter(|(_, p)| p.exists()) {
                    UpdateState::Ready { info: ri, staged_path: rp }
                } else if silent {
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
        let cancel_slot = self.cancel_slot.clone();
        let busy = self.busy.clone();
        let ctx = self.ctx.clone();

        let spawn_res = std::thread::Builder::new().name("mic-filter-upd-dl".into()).spawn(move || {
            let _busy_guard = BusyGuard { busy, ctx: ctx.clone() };
            let next = match download_and_verify(&info, &cancel, &cancel_slot, &state, &ctx) {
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
        assert!(is_newer_version("1.5.0", "1.5.0-rc1"));
        assert!(!is_newer_version("1.5.0-rc1", "1.5.0"));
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
        assert!(rel.sha256_url.ends_with("MicFilter.exe.sha256"));
        assert!(parse_https_url("http://github.com/foo").is_err());
        assert!(parse_https_url("https://evil.example.com/MicFilter.exe").is_err());
        assert!(parse_https_url("https://github.com/a\r\nb").is_err());
        assert!(parse_https_url("https://github.com/a\0b").is_err());
        assert!(parse_https_url("https://github-releases.githubusercontent.com/1/MicFilter.exe").is_ok());

        // Missing .sha256 asset, prerelease suffix tag, and incomplete upload state must be rejected.
        let no_sha = br#"{"tag_name":"v1.2.0","assets":[{"name":"MicFilter.exe","browser_download_url":"https://github.com/PicarUn/mic-filter/releases/download/v1.2.0/MicFilter.exe","size":10700000,"state":"uploaded"}]}"#;
        assert!(parse_release_json(no_sha).is_err());
        let starter_asset = br#"{"tag_name":"v1.2.0","assets":[{"name":"MicFilter.exe","browser_download_url":"https://github.com/PicarUn/mic-filter/releases/download/v1.2.0/MicFilter.exe","size":10700000,"state":"starter"},{"name":"MicFilter.exe.sha256","browser_download_url":"https://github.com/PicarUn/mic-filter/releases/download/v1.2.0/MicFilter.exe.sha256","size":79,"state":"uploaded"}]}"#;
        assert!(parse_release_json(starter_asset).is_err());
        let prerelease_tag = br#"{"tag_name":"v1.2.0-rc1","prerelease":false,"assets":[{"name":"MicFilter.exe","browser_download_url":"https://github.com/PicarUn/mic-filter/releases/download/v1.2.0-rc1/MicFilter.exe","size":10700000},{"name":"MicFilter.exe.sha256","browser_download_url":"https://github.com/PicarUn/mic-filter/releases/download/v1.2.0-rc1/MicFilter.exe.sha256","size":79}]}"#;
        assert!(parse_release_json(prerelease_tag).is_err());

        assert_eq!(
            staged_exe_path(Path::new("C:\\Apps\\MicFilter.exe")),
            PathBuf::from("C:\\Apps\\MicFilter.exe.new")
        );
        assert_eq!(
            backup_exe_path(Path::new("C:\\Apps\\MicFilter.exe")),
            PathBuf::from("C:\\Apps\\MicFilter.exe.old")
        );
    }

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "mic_filter_updater_test_{tag}_{}_{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_release_json(version: &str) -> Vec<u8> {
        format!(
            r#"{{
                "tag_name": "v{version}",
                "name": "Mic Filter v{version}",
                "body": "- Hardened updater",
                "html_url": "https://github.com/PicarUn/mic-filter/releases/tag/v{version}",
                "draft": false,
                "prerelease": false,
                "assets": [
                    {{
                        "name": "MicFilter.exe",
                        "browser_download_url": "https://github.com/PicarUn/mic-filter/releases/download/v{version}/MicFilter.exe",
                        "size": 10700000
                    }},
                    {{
                        "name": "MicFilter.exe.sha256",
                        "browser_download_url": "https://github.com/PicarUn/mic-filter/releases/download/v{version}/MicFilter.exe.sha256",
                        "size": 79
                    }}
                ]
            }}"#
        )
        .into_bytes()
    }

    fn write_synthetic_pe(path: &Path, marker: u8) {
        let mut buf = vec![marker; MIN_EXE_BYTES as usize];
        buf[0..2].copy_from_slice(b"MZ");
        let pe_off: u32 = 0x80;
        buf[60..64].copy_from_slice(&pe_off.to_le_bytes());
        buf[0x80..0x84].copy_from_slice(b"PE\0\0");
        buf[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes()); // x86_64 COFF machine
        fs::write(path, &buf).expect("write synthetic PE");
    }

    #[test]
    fn etag_cache_round_trip_and_validation() {
        let tmp = TempDirGuard::new("etag");
        let cache_path = tmp.path().join("update_etag.json");
        assert!(load_etag_cache_from(&cache_path).is_none());

        let rel = parse_release_json(&sample_release_json("1.6.0")).unwrap();
        let entry = EtagCache { etag: "W/\"etag-v160\"".to_string(), release: rel.clone() };
        save_etag_cache_to(&cache_path, &entry).expect("save etag cache");
        assert!(!append_suffix(&cache_path, ".tmp").exists());
        assert_eq!(load_etag_cache_from(&cache_path), Some(entry));

        // Overwrite existing cache atomically
        let rel2 = parse_release_json(&sample_release_json("1.7.0")).unwrap();
        let entry2 = EtagCache { etag: "\"etag-v170\"".to_string(), release: rel2 };
        save_etag_cache_to(&cache_path, &entry2).expect("overwrite etag cache");
        assert_eq!(load_etag_cache_from(&cache_path), Some(entry2));

        // Corrupt JSON must be ignored gracefully
        fs::write(&cache_path, b"{not valid json").unwrap();
        assert!(load_etag_cache_from(&cache_path).is_none());

        // Control characters in ETag (CRLF injection) must be rejected
        let mut bad_etag = EtagCache { etag: "\"abc\"\r\nX-Injected: 1".to_string(), release: rel.clone() };
        save_etag_cache_to(&cache_path, &bad_etag).unwrap();
        assert!(load_etag_cache_from(&cache_path).is_none());

        // Tampered non-GitHub URL in cached release must be rejected
        bad_etag.etag = "\"clean\"".to_string();
        bad_etag.release.exe_url = "https://evil.example.com/MicFilter.exe".to_string();
        save_etag_cache_to(&cache_path, &bad_etag).unwrap();
        assert!(load_etag_cache_from(&cache_path).is_none());

        // Header builder
        let no_etag_hdrs = build_latest_release_headers(None);
        assert!(no_etag_hdrs.contains("Accept: application/vnd.github+json\r\n"));
        assert!(!no_etag_hdrs.contains("If-None-Match:"));

        let with_etag_hdrs = build_latest_release_headers(Some(" W/\"abc123\" "));
        assert!(with_etag_hdrs.contains("If-None-Match: W/\"abc123\"\r\n"));

        let bad_hdrs = build_latest_release_headers(Some("\"bad\r\nheader\""));
        assert!(!bad_hdrs.contains("If-None-Match:"));
    }

    #[test]
    fn conditional_fetch_handles_304_and_200_responses() {
        let rel_160 = parse_release_json(&sample_release_json("1.6.0")).unwrap();
        let cached = EtagCache { etag: "W/\"160\"".to_string(), release: rel_160.clone() };

        // 304 Not Modified reuses cached release and signals no cache rewrite needed
        let (got, new_cache) = resolve_conditional_fetch(FetchOutcome::NotModified, Some(cached.clone())).unwrap();
        assert_eq!(got, rel_160);
        assert_eq!(new_cache, None);
        assert!(is_newer_version(&got.version, "1.5.2"));

        // 304 without cached data is an error
        assert!(resolve_conditional_fetch(FetchOutcome::NotModified, None).is_err());

        // 200 OK with ETag updates the cached release
        let body_170 = sample_release_json("1.7.0");
        let (got2, new_cache2) = resolve_conditional_fetch(
            FetchOutcome::Ok { body: body_170.clone(), etag: Some("W/\"170\"".to_string()) },
            Some(cached.clone()),
        )
        .unwrap();
        assert_eq!(got2.version, "1.7.0");
        assert_eq!(
            new_cache2,
            Some(EtagCache { etag: "W/\"170\"".to_string(), release: got2.clone() })
        );

        // 200 OK without ETag still succeeds without writing a cache entry
        let (got3, new_cache3) = resolve_conditional_fetch(
            FetchOutcome::Ok { body: body_170, etag: None },
            Some(cached),
        )
        .unwrap();
        assert_eq!(got3.version, "1.7.0");
        assert_eq!(new_cache3, None);
    }

    #[test]
    fn periodic_check_gating_respects_interval_and_active_states() {
        let t0 = Instant::now();
        let interval = Duration::from_secs(6 * 60 * 60);
        let before = t0 + Duration::from_secs(60);
        let due = t0 + interval;
        let rel = parse_release_json(&sample_release_json("1.6.0")).unwrap();

        // Disabled / zero interval / busy never run
        assert!(!should_run_periodic_check(false, interval, false, &UpdateState::Idle, t0, due));
        assert!(!should_run_periodic_check(true, Duration::ZERO, false, &UpdateState::Idle, t0, due));
        assert!(!should_run_periodic_check(true, interval, true, &UpdateState::Idle, t0, due));

        // Before interval does not run; at/after interval runs when Idle/UpToDate/Available/Error
        assert!(!should_run_periodic_check(true, interval, false, &UpdateState::Idle, t0, before));
        assert!(should_run_periodic_check(true, interval, false, &UpdateState::Idle, t0, due));
        assert!(should_run_periodic_check(
            true,
            interval,
            false,
            &UpdateState::UpToDate { checked_at: t0 },
            t0,
            due
        ));
        assert!(should_run_periodic_check(
            true,
            interval,
            false,
            &UpdateState::Available(rel.clone()),
            t0,
            due
        ));
        assert!(should_run_periodic_check(
            true,
            interval,
            false,
            &UpdateState::Error("offline".into()),
            t0,
            due
        ));

        // Never spam checks while Checking, Downloading, or already staged (Ready)
        assert!(!should_run_periodic_check(true, interval, false, &UpdateState::Checking, t0, due));
        assert!(!should_run_periodic_check(
            true,
            interval,
            false,
            &UpdateState::Downloading { info: rel.clone(), downloaded: 10, total: 100 },
            t0,
            due
        ));
        assert!(!should_run_periodic_check(
            true,
            interval,
            false,
            &UpdateState::Ready { info: rel, staged_path: PathBuf::from("MicFilter.exe.new") },
            t0,
            due
        ));

        let mut mgr = UpdateManager::new(egui::Context::default());
        assert_eq!(mgr.last_check_elapsed(), None);
        assert_eq!(mgr.next_periodic_check_in(false, PERIODIC_CHECK_INTERVAL), None);
        assert!(mgr.next_periodic_check_in(true, PERIODIC_CHECK_INTERVAL).is_some());
        assert!(!mgr.maybe_periodic_check(false, PERIODIC_CHECK_INTERVAL, false, ""));
        assert!(!mgr.maybe_periodic_check(true, PERIODIC_CHECK_INTERVAL, false, ""));
    }

    #[test]
    fn staging_target_selects_in_place_or_fallback_and_handles_swaps() {
        let tmp = TempDirGuard::new("staging");
        let writable_dir = tmp.path().join("writable_install");
        let fallback_dir = tmp.path().join("appdata_updates");
        fs::create_dir_all(&writable_dir).unwrap();

        // 1. Writable install dir stages directly beside current_exe
        let cur_writable = writable_dir.join("MicFilter.exe");
        let target = select_staging_target(&cur_writable, &fallback_dir, "1.6.0").unwrap();
        assert!(target.in_place);
        assert_eq!(target.part_path, writable_dir.join("MicFilter.exe.part"));
        assert_eq!(target.staged_path, writable_dir.join("MicFilter.exe.new"));
        assert!(!fallback_dir.exists());

        // 2. Non-writable install dir (parent cannot be written) falls back to `updates` dir
        let unwritable_parent_file = tmp.path().join("not_a_dir");
        fs::write(&unwritable_parent_file, b"blocker").unwrap();
        let cur_readonly = unwritable_parent_file.join("MicFilter.exe");
        let fb_target = select_staging_target(&cur_readonly, &fallback_dir, "v1.6.0/..\\bad").unwrap();
        assert!(!fb_target.in_place);
        assert_eq!(fb_target.staged_path, fallback_dir.join("MicFilter-v1.6.0..bad.exe"));
        assert_eq!(fb_target.part_path, fallback_dir.join("MicFilter-v1.6.0..bad.exe.part"));
        assert!(fallback_dir.is_dir());

        // 3. Attempting to apply fallback-staged PE to unwritable dir returns actionable admin error
        let fb_staged = fallback_staged_exe_path(&fallback_dir, "1.6.0");
        write_synthetic_pe(&fb_staged, 0x22);
        let err = swap_executable_in_place_for(&cur_readonly, &fb_staged).unwrap_err();
        assert!(err.contains("Administrator"), "unexpected error: {err}");
        assert!(err.contains(&fb_staged.display().to_string()), "missing staged path: {err}");
        assert!(err.contains(RELEASES_PAGE_URL), "missing releases link: {err}");
        assert!(fb_staged.exists(), "fallback staged binary must remain intact");

        // 4. Normal same-directory atomic swap works identically on writable dir
        write_synthetic_pe(&cur_writable, 0x11);
        let in_place_staged = staged_exe_path(&cur_writable);
        write_synthetic_pe(&in_place_staged, 0x33);
        let swapped = swap_executable_in_place_for(&cur_writable, &in_place_staged).unwrap();
        assert_eq!(swapped, cur_writable);
        assert_eq!(fs::read(&cur_writable).unwrap()[100], 0x33);
        assert_eq!(fs::read(backup_exe_path(&cur_writable)).unwrap()[100], 0x11);
        assert!(!in_place_staged.exists());

        // 5. Fallback-staged binary can also be applied when install dir IS writable (e.g. elevated run)
        let swapped_fb = swap_executable_in_place_for(&cur_writable, &fb_staged).unwrap();
        assert_eq!(swapped_fb, cur_writable);
        assert_eq!(fs::read(&cur_writable).unwrap()[100], 0x22);
        assert_eq!(fs::read(backup_exe_path(&cur_writable)).unwrap()[100], 0x33);
        assert!(!fb_staged.exists());
    }

    #[test]
    fn deferred_cleanup_preserves_old_backup_until_healthy_start() {
        let tmp = TempDirGuard::new("cleanup");
        let app_dir = tmp.path().join("app");
        let fb_dir = tmp.path().join("updates");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&fb_dir).unwrap();

        let cur = app_dir.join("MicFilter.exe");
        let old = backup_exe_path(&cur);
        let new_file = staged_exe_path(&cur);
        let part_file = partial_exe_path(&cur);
        let fb_part = fb_dir.join("MicFilter-v1.6.0.exe.part");
        let fb_ready = fb_dir.join("MicFilter-v1.6.0.exe");

        for p in [&cur, &old, &new_file, &part_file, &fb_part, &fb_ready] {
            fs::write(p, b"test").unwrap();
        }

        // Early startup cleanup removes stale `.new`/`.part` but preserves `.old` and completed fallback `.exe`
        assert!(!cleanup_binary_artifacts_for(&cur, Some(&fb_dir), false));
        assert!(old.exists(), ".old rollback backup must survive early startup");
        assert!(cur.exists());
        assert!(!new_file.exists());
        assert!(!part_file.exists());
        assert!(!fb_part.exists());
        assert!(fb_ready.exists(), "verified fallback .exe must not be deleted");

        // Post-healthy-startup cleanup deletes `.old`
        assert!(cleanup_binary_artifacts_for(&cur, Some(&fb_dir), true));
        assert!(!old.exists(), ".old rollback backup must be deleted after healthy start");
        assert!(fb_ready.exists());

        // Subsequent cleanup returns false cleanly
        assert!(!cleanup_binary_artifacts_for(&cur, Some(&fb_dir), true));

        // Healthy-start `.old` cleanup must NEVER disturb in-progress `.part` or `.new` files
        fs::write(&old, b"old").unwrap();
        fs::write(&new_file, b"new").unwrap();
        fs::write(&part_file, b"part").unwrap();
        assert!(cleanup_old_backup_only(&cur, false));
        assert!(!old.exists(), ".old should be removed");
        assert!(new_file.exists(), "in-progress .new must survive healthy-start cleanup");
        assert!(part_file.exists(), "in-progress .part must survive healthy-start cleanup");
    }

    #[test]
    fn https_url_parsing_redirects_and_stale_etag_cleanup() {
        // Case-insensitive scheme/host and optional :443 port
        let (h1, p1) = parse_https_url("HTTPS://API.GITHUB.COM:443/repos/PicarUn/mic-filter/releases/latest").unwrap();
        assert!(h1.eq_ignore_ascii_case("api.github.com"));
        assert_eq!(p1, "/repos/PicarUn/mic-filter/releases/latest");
        assert!(parse_https_url("https://api.github.com:8443/foo").is_err());

        // Protocol-relative // redirect must resolve cleanly against allowlist
        let r1 = resolve_redirect_url("github.com", "//objects.githubusercontent.com/asset/123").unwrap();
        assert_eq!(r1, "https://objects.githubusercontent.com/asset/123");
        assert!(resolve_redirect_url("github.com", "//evil.example.com/payload.exe").is_err());
        let r2 = resolve_redirect_url("github.com", "/PicarUn/mic-filter/releases").unwrap();
        assert_eq!(r2, "https://github.com/PicarUn/mic-filter/releases");

        // 200 OK without ETag removes stale cached ETag file; 304 preserves it
        let tmp = TempDirGuard::new("etag_stale");
        let cache_file = tmp.path().join("update_etag.json");
        fs::write(&cache_file, b"stale").unwrap();
        apply_etag_cache_update(&cache_file, true, None);
        assert!(cache_file.exists(), "304 Not Modified must preserve ETag cache");
        apply_etag_cache_update(&cache_file, false, None);
        assert!(!cache_file.exists(), "200 OK without ETag must remove stale ETag cache");
    }

    #[test]
    #[ignore = "hits live GitHub Releases API over WinHTTP"]
    fn live_github_release_and_sha256_fetch() {
        let cancel = AtomicBool::new(false);
        let slot = http::CancelSlot::new();
        let rel = fetch_latest_release(&cancel, &slot).expect("fetch latest GitHub release");
        println!("Fetched release: {} ({}) size={}", rel.tag, rel.version, rel.exe_size);
        assert!(parse_semver(&rel.version).is_some());
        let bytes = fetch_bytes(&rel.sha256_url, None, 4096, &cancel, &slot).expect("fetch sha256 asset across redirect");
        let txt = String::from_utf8_lossy(&bytes);
        let parsed = parse_sha256_file(&txt).expect("valid 64-hex sha256");
        println!("Fetched SHA-256 via redirect: {parsed}");
        assert_eq!(parsed.len(), 64);
    }
}
