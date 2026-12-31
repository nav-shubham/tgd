//! Exclusive access layer for the `tdl` CLI.
//!
//! Only this module builds and executes `tdl` commands.
//! All commands use `std::process::Command` with separate arguments (never a shell).
//! Validated against `tdl v0.20.4`.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Local};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{
    format_path_posix, get_tdl_storage_dir, home_dir, sanitize_filename, save_json_atomic,
    unix_timestamp_millis, ConfigManager,
};

pub const FILENAME_TEMPLATE: &str = "{{ .DialogID }}_{{ .MessageID }}_{{ filenamify .FileName }}";
pub const DEFAULT_MAX_RETRIES: u32 = 3;

#[derive(Debug)]
pub struct CtrlcState {
    pub tdl_running: AtomicBool,
    pub interrupted: AtomicBool,
}

impl CtrlcState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            tdl_running: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
        })
    }

    pub fn take_interrupted(&self) -> bool {
        self.interrupted.swap(false, Ordering::SeqCst)
    }

    pub fn clear_interrupted(&self) {
        self.interrupted.store(false, Ordering::SeqCst);
    }
}

pub fn install_ctrlc_handler(state: Arc<CtrlcState>) -> Result<(), ctrlc::Error> {
    ctrlc::set_handler(move || {
        state.interrupted.store(true, Ordering::SeqCst);
        if state.tdl_running.load(Ordering::SeqCst) {
            eprintln!(
                "\n[Interrupt] Ctrl+C received — waiting for tdl to save resume state and exit..."
            );
        }
    })
}

struct RunningGuard {
    state: Arc<CtrlcState>,
}

impl RunningGuard {
    fn enter(state: Arc<CtrlcState>) -> Self {
        state.clear_interrupted();
        state.tdl_running.store(true, Ordering::SeqCst);
        Self { state }
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.state.tdl_running.store(false, Ordering::SeqCst);
    }
}

fn namespace_mutex(namespace: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    match map.lock() {
        Ok(mut guard) => guard
            .entry(namespace.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone(),
        Err(poisoned) => poisoned
            .into_inner()
            .entry(namespace.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone(),
    }
}

fn regex_flood_wait() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)FLOOD_WAIT_(\d+)").ok())
        .as_ref()
}

#[derive(Debug, Clone)]
pub struct TdlError {
    pub message: String,
    pub fix: String,
    #[allow(dead_code)]
    pub raw_output: String,
}

impl TdlError {
    pub fn new(message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            fix: fix.into(),
            raw_output: String::new(),
        }
    }

    pub fn with_raw(
        message: impl Into<String>,
        fix: impl Into<String>,
        raw_output: impl Into<String>,
    ) -> Self {
        Self {
            message: message.into(),
            fix: fix.into(),
            raw_output: raw_output.into(),
        }
    }
}

impl fmt::Display for TdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.fix.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}\n  -> Fix: {}", self.message, self.fix)
        }
    }
}

impl std::error::Error for TdlError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMode {
    Desktop,
    Code,
    Qr,
}

impl LoginMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Code => "code",
            Self::Qr => "qr",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatInfo {
    pub id: i64,
    #[serde(rename = "type", default = "default_chat_type")]
    pub chat_type: String,
    #[serde(default)]
    pub visible_name: String,
    #[serde(default)]
    pub username: String,
}

fn default_chat_type() -> String {
    "channel".to_string()
}

impl ChatInfo {
    pub fn display_name(&self) -> String {
        if !self.visible_name.is_empty() {
            if !self.username.is_empty() && self.username != "-" {
                format!("{} (@{})", self.visible_name, self.username)
            } else {
                self.visible_name.clone()
            }
        } else if !self.username.is_empty() && self.username != "-" {
            format!("@{}", self.username)
        } else {
            format!("Chat_{}", self.id)
        }
    }
}

impl fmt::Display for ChatInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportMessage {
    pub id: i64,
    pub file_name: String,
    pub size: u64,
    pub date_ts: i64,
    pub media_type: String,
    pub text: String,
}

impl ExportMessage {
    pub fn date_str(&self) -> String {
        if self.date_ts == 0 {
            return "-".to_string();
        }
        DateTime::from_timestamp(self.date_ts, 0)
            .map(|dt| {
                dt.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_else(|| "-".to_string())
    }

    pub fn size_str(&self) -> String {
        if self.size == 0 {
            return "-".to_string();
        }
        let mut size_f = self.size as f64;
        for unit in ["B", "KB", "MB", "GB", "TB"] {
            if size_f < 1024.0 {
                return if unit == "B" {
                    format!("{} B", size_f as u64)
                } else {
                    format!("{size_f:.1} {unit}")
                };
            }
            size_f /= 1024.0;
        }
        format!("{size_f:.1} PB")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    Success,
    Interrupted,
    Failed {
        exit_code: Option<i32>,
        reason: String,
    },
}

pub fn parse_media_type(mime: &str, filename: &str) -> &'static str {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let mime_l = mime.to_lowercase();

    if matches!(
        ext.as_str(),
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "ts" | "flv" | "m4v"
    ) || mime_l.contains("video/")
    {
        "Video"
    } else if matches!(
        ext.as_str(),
        "mp3" | "m4a" | "flac" | "wav" | "ogg" | "aac" | "opus"
    ) || mime_l.contains("audio/")
    {
        "Audio"
    } else if matches!(
        ext.as_str(),
        "pdf" | "epub" | "mobi" | "doc" | "docx" | "ppt" | "pptx" | "xls" | "xlsx" | "txt"
    ) || mime_l.contains("pdf")
    {
        "PDF-Docs"
    } else if matches!(
        ext.as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "svg"
    ) || mime_l.contains("image/")
    {
        "Images"
    } else if matches!(
        ext.as_str(),
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz"
    ) || mime_l.contains("zip")
    {
        "Archives"
    } else {
        "Other"
    }
}

pub fn find_tdl_bin() -> PathBuf {
    let bin_name = if cfg!(windows) { "tdl.exe" } else { "tdl" };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return candidate;
            }
            if cfg!(windows) {
                let alt = dir.join("tdl");
                if alt.is_file() {
                    return alt;
                }
            }
        }
    }

    if let Some(home) = home_dir() {
        let mut candidates = vec![
            home.join(".local").join("bin").join("tdl"),
            home.join("go").join("bin").join("tdl"),
        ];
        if cfg!(windows) {
            candidates.push(home.join(".local").join("bin").join("tdl.exe"));
            candidates.push(home.join("go").join("bin").join("tdl.exe"));
            candidates.push(PathBuf::from(r"C:\Program Files\tdl\tdl.exe"));
        }
        for c in candidates {
            if c.is_file() {
                return c;
            }
        }
    }

    PathBuf::from(bin_name)
}

pub fn default_tdl_log_path() -> PathBuf {
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".tdl")
        .join("log")
        .join("latest.log")
}

/// Replace passcode values (`-p <secret>`) with `***` before printing or logging.
pub fn redact_args_for_display(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut redact_next = false;
    for arg in args {
        if redact_next {
            out.push("***".to_string());
            redact_next = false;
            continue;
        }
        if arg == "-p" || arg == "--passcode" {
            out.push(arg.clone());
            redact_next = true;
        } else if arg.starts_with("--passcode=") {
            out.push("--passcode=***".to_string());
        } else {
            out.push(arg.clone());
        }
    }
    out
}

pub fn format_command_for_display(bin: &Path, args: &[String]) -> String {
    let bin_str = bin.to_string_lossy();
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_if_needed(&bin_str));
    for arg in redact_args_for_display(args) {
        parts.push(quote_if_needed(&arg));
    }
    parts.join(" ")
}

fn quote_if_needed(s: &str) -> String {
    if s.contains(' ') || s.contains('\t') {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

pub fn parse_version_output(stdout: &str) -> String {
    for line in stdout.lines() {
        if let Some((_, rest)) = line.split_once("Version:") {
            let v = rest.trim();
            if !v.is_empty() {
                return v.to_string();
            }
        }
    }
    stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "unknown".to_string())
}

pub fn parse_flood_wait_seconds(text: &str) -> Option<u64> {
    regex_flood_wait()
        .and_then(|re| re.captures(text))
        .and_then(|caps| caps.get(1))
        .and_then(|m| m.as_str().parse::<u64>().ok())
}

pub fn map_spawn_error(err: &io::Error, bin: &Path) -> TdlError {
    if err.kind() == io::ErrorKind::NotFound {
        TdlError::new(
            format!("tdl binary not found ('{}').", bin.display()),
            "Install tdl (https://github.com/iyear/tdl) and ensure it is on your PATH.",
        )
    } else if err.raw_os_error() == Some(28) || err.raw_os_error() == Some(112) {
        TdlError::new(
            "Disk is full while running tdl.",
            "Free up disk space on the download and data drives, then try again.",
        )
    } else {
        TdlError::new(
            format!("Could not start tdl ('{}'): {err}", bin.display()),
            "Verify tdl is installed, executable, and not blocked by security software.",
        )
    }
}

pub fn map_error(stderr: &str, stdout: &str, namespace: &str, log_file: &Path) -> TdlError {
    let combined = format!("{stderr}\n{stdout}");
    let lower = combined.to_lowercase();

    // 1. Disk full
    if lower.contains("no space left on device")
        || lower.contains("not enough space on the disk")
        || lower.contains("disk full")
        || lower.contains("enospc")
    {
        return TdlError::with_raw(
            "Disk is full — cannot write downloaded files or session data.",
            "Free up space on your download/data drive and try again.",
            combined,
        );
    }

    // 2. Database locked by another process
    if lower.contains("database is used by another process")
        || lower.contains("resource temporarily unavailable")
        || lower.contains("timeout waiting for file lock")
        || lower.contains("database locked")
    {
        return TdlError::with_raw(
            format!("tdl database is locked for namespace '{namespace}'."),
            format!(
                "Close any other terminal or tgd/tdl process using account '{namespace}', then retry."
            ),
            combined,
        );
    }

    // 3. Flood wait
    if let Some(sec) = parse_flood_wait_seconds(&combined) {
        return TdlError::with_raw(
            format!("Telegram rate limit reached (FLOOD_WAIT_{sec})."),
            format!("Wait {sec} seconds before trying again."),
            combined,
        );
    }

    // 4. Session expired / unauthorized / not logged in
    if lower.contains("auth_key_unregistered")
        || lower.contains("auth_key_duplicated")
        || lower.contains("session_revoked")
        || lower.contains("session_expired")
        || lower.contains("user_deactivated")
        || lower.contains("not login")
        || lower.contains("not authorized")
        || lower.contains("unauthorized")
        || lower.contains("session does not exist")
    {
        return TdlError::with_raw(
            format!("Telegram session for account '{namespace}' is missing or expired."),
            "Open the Accounts menu ('a') and log in again to refresh the session.",
            combined,
        );
    }

    // 5. Network failure
    if lower.contains("connection reset")
        || lower.contains("no such host")
        || lower.contains("i/o timeout")
        || lower.contains("network is unreachable")
        || lower.contains("handshake failure")
        || lower.contains("connection refused")
        || lower.contains("broken pipe")
        || lower.contains("dial tcp")
        || lower.contains("timeout")
    {
        return TdlError::with_raw(
            "Network connection to Telegram failed.",
            "Check your internet connection, firewall, or proxy settings, then retry.",
            combined,
        );
    }

    // 6. Channel inaccessible / permission error
    if lower.contains("chat not found")
        || lower.contains("channel_invalid")
        || lower.contains("user_not_participant")
        || lower.contains("chat_admin_required")
    {
        return TdlError::with_raw(
            "Channel or chat is not accessible.",
            "Join the channel in your Telegram app or verify the channel ID/username.",
            combined,
        );
    }

    // 7. Generic fallback
    let clean_msg = combined
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && !l.starts_with("WARN:"))
        .unwrap_or("tdl command failed with an unknown error.")
        .to_string();
    TdlError::with_raw(
        clean_msg,
        format!("Check tgd logs at '{}' for details.", log_file.display()),
        combined,
    )
}

#[derive(Debug, Clone)]
pub struct ExportChatRequest<'a> {
    pub chat: &'a str,
    pub export_type: &'a str,
    pub count: u64,
    pub raw: bool,
    pub with_content: bool,
    pub filter_expr: &'a str,
    pub namespace: &'a str,
}

#[derive(Debug, Clone, Default)]
pub struct DlArgsOptions<'a> {
    pub export_file: Option<&'a Path>,
    pub url: Option<&'a str>,
    pub dest_dir: Option<&'a Path>,
    pub namespace: &'a str,
    pub skip_same: bool,
    pub resume: bool,
    pub include_exts: Option<&'a [&'a str]>,
    pub exclude_exts: Option<&'a [&'a str]>,
    pub takeout: bool,
    pub template: Option<&'a str>,
}

#[derive(Clone)]
pub struct TdlClient {
    pub tdl_bin: PathBuf,
    pub storage_dir: PathBuf,
    pub tdl_log_path: PathBuf,
    config_manager: ConfigManager,
    ctrlc_state: Arc<CtrlcState>,
}

impl TdlClient {
    pub fn new(config_manager: ConfigManager, ctrlc_state: Arc<CtrlcState>) -> Self {
        let storage_dir = get_tdl_storage_dir(&config_manager.project_root, None);
        let tdl_bin = find_tdl_bin();
        let tdl_log_path = default_tdl_log_path();
        Self {
            tdl_bin,
            storage_dir,
            tdl_log_path,
            config_manager,
            ctrlc_state,
        }
    }

    #[cfg(test)]
    pub fn with_paths(
        tdl_bin: PathBuf,
        storage_dir: PathBuf,
        tdl_log_path: PathBuf,
        config_manager: ConfigManager,
    ) -> Self {
        Self {
            tdl_bin,
            storage_dir,
            tdl_log_path,
            config_manager,
            ctrlc_state: CtrlcState::new(),
        }
    }

    // --- Pure argument builders (tested verbatim against PARITY.md) ---

    pub fn build_storage_args(&self) -> Vec<String> {
        let posix = format_path_posix(&self.storage_dir);
        vec!["--storage".to_string(), format!("type=bolt,path={posix}")]
    }

    pub fn build_version_args() -> Vec<String> {
        vec!["version".to_string()]
    }

    pub fn build_chat_ls_args(&self, namespace: &str) -> Vec<String> {
        let mut args = self.build_storage_args();
        args.extend([
            "chat".to_string(),
            "ls".to_string(),
            "-o".to_string(),
            "json".to_string(),
            "-n".to_string(),
            namespace.to_string(),
        ]);
        args
    }

    pub fn build_export_args(&self, req: &ExportChatRequest<'_>, out_file: &Path) -> Vec<String> {
        let mut args = self.build_storage_args();
        args.extend([
            "chat".to_string(),
            "export".to_string(),
            "-c".to_string(),
            req.chat.to_string(),
            "-T".to_string(),
            req.export_type.to_string(),
        ]);
        // Bug #2 fix: `-T time` treats `-i` as Unix timestamps. Omit `-i` for full history export.
        if req.export_type != "time" {
            args.extend(["-i".to_string(), req.count.to_string()]);
        }
        args.extend([
            "-o".to_string(),
            out_file.to_string_lossy().into_owned(),
            "-n".to_string(),
            req.namespace.to_string(),
        ]);
        if req.raw {
            args.push("--raw".to_string());
        }
        if req.with_content {
            args.push("--with-content".to_string());
        }
        if !req.filter_expr.is_empty() {
            args.extend(["-f".to_string(), req.filter_expr.to_string()]);
        }
        args
    }

    pub fn build_dl_args(&self, opts: &DlArgsOptions<'_>) -> Vec<String> {
        let mut args = self.build_storage_args();
        args.extend([
            "dl".to_string(),
            "-n".to_string(),
            opts.namespace.to_string(),
        ]);
        if let Some(dest) = opts.dest_dir {
            args.extend(["-d".to_string(), dest.to_string_lossy().into_owned()]);
        }
        let template = opts.template.unwrap_or(FILENAME_TEMPLATE);
        if !template.is_empty() {
            args.extend(["--template".to_string(), template.to_string()]);
        }
        if let Some(file) = opts.export_file {
            args.extend(["-f".to_string(), file.to_string_lossy().into_owned()]);
        }
        if let Some(url) = opts.url {
            args.extend(["-u".to_string(), url.to_string()]);
        }
        if opts.skip_same {
            args.push("--skip-same".to_string());
        }
        if opts.resume {
            args.push("--continue".to_string());
        }
        if let Some(exts) = opts.include_exts {
            if !exts.is_empty() {
                args.extend(["-i".to_string(), exts.join(",")]);
            }
        }
        if let Some(exts) = opts.exclude_exts {
            if !exts.is_empty() {
                args.extend(["-e".to_string(), exts.join(",")]);
            }
        }
        if opts.takeout {
            args.push("--takeout".to_string());
        }
        args
    }

    pub fn build_login_args(
        &self,
        namespace: &str,
        mode: LoginMode,
        desktop_path: Option<&Path>,
        passcode: Option<&str>,
    ) -> Vec<String> {
        let mut args = self.build_storage_args();
        args.extend([
            "login".to_string(),
            "-n".to_string(),
            namespace.to_string(),
            "-T".to_string(),
            mode.as_str().to_string(),
        ]);
        if mode == LoginMode::Desktop {
            if let Some(path) = desktop_path {
                args.extend(["-d".to_string(), path.to_string_lossy().into_owned()]);
            }
            if let Some(pass) = passcode {
                if !pass.is_empty() {
                    args.extend(["-p".to_string(), pass.to_string()]);
                }
            }
        }
        args
    }

    pub fn build_backup_args(&self, namespace: &str, dst_file: &Path) -> Vec<String> {
        let mut args = self.build_storage_args();
        args.extend([
            "backup".to_string(),
            "-n".to_string(),
            namespace.to_string(),
            "-d".to_string(),
            dst_file.to_string_lossy().into_owned(),
        ]);
        args
    }

    pub fn build_recover_args(&self, namespace: &str, backup_file: &Path) -> Vec<String> {
        let mut args = self.build_storage_args();
        args.extend([
            "recover".to_string(),
            "-n".to_string(),
            namespace.to_string(),
            "-f".to_string(),
            backup_file.to_string_lossy().into_owned(),
        ]);
        args
    }

    pub fn format_command(&self, args: &[String]) -> String {
        format_command_for_display(&self.tdl_bin, args)
    }

    // --- Execution helpers (ONLY place `Command::new(&self.tdl_bin)` is called) ---

    fn ensure_storage_dir(&self) {
        let _ = fs::create_dir_all(&self.storage_dir);
    }

    fn run_captured(
        &self,
        args: &[String],
        namespace: &str,
        max_retries: u32,
    ) -> Result<String, TdlError> {
        let ns_lock = namespace_mutex(namespace);
        let _guard = ns_lock.lock().ok();
        let display_cmd = self.format_command(args);
        self.config_manager
            .log("INFO", &format!("Executing: {display_cmd}"));

        let mut attempt = 0u32;
        while attempt < max_retries {
            attempt += 1;
            let output = Command::new(&self.tdl_bin)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .map_err(|e| map_spawn_error(&e, &self.tdl_bin))?;

            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

            if output.status.success() {
                return Ok(stdout);
            }

            let combined = format!("{stderr}\n{stdout}");
            if let Some(sec) = parse_flood_wait_seconds(&combined) {
                if attempt < max_retries {
                    eprintln!("[Flood Wait] Telegram rate limit ({sec}s). Waiting before retry...");
                    thread::sleep(Duration::from_secs(sec + 1));
                    continue;
                }
            }

            let err = map_error(&stderr, &stdout, namespace, &self.config_manager.log_file);
            self.config_manager
                .log("WARNING", &format!("tdl failed: {}", err.message));
            return Err(err);
        }

        Err(TdlError::new(
            "tdl command failed after retrying.",
            "Check your network connection and tgd logs.",
        ))
    }

    pub fn get_version(&self) -> Result<String, TdlError> {
        let args = Self::build_version_args();
        let output = Command::new(&self.tdl_bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| map_spawn_error(&e, &self.tdl_bin))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            Ok(parse_version_output(&stdout))
        } else {
            Err(map_error(
                &stderr,
                &stdout,
                "default",
                &self.config_manager.log_file,
            ))
        }
    }

    pub fn list_chats(&self, namespace: &str) -> Result<Vec<ChatInfo>, TdlError> {
        self.ensure_storage_dir();
        let args = self.build_chat_ls_args(namespace);
        let stdout = self.run_captured(&args, namespace, DEFAULT_MAX_RETRIES)?;
        let parsed: Vec<ChatInfo> = serde_json::from_str(&stdout).map_err(|e| {
            self.config_manager
                .log("ERROR", &format!("Failed to parse chat ls JSON: {e}"));
            TdlError::new(
                "Invalid JSON returned by tdl chat ls.",
                "Press 'r' to refresh channels again.",
            )
        })?;
        Ok(parsed)
    }

    pub fn export_chat(
        &self,
        req: &ExportChatRequest<'_>,
    ) -> Result<(PathBuf, Vec<ExportMessage>), TdlError> {
        self.ensure_storage_dir();
        let safe_chat = sanitize_filename(req.chat, 80);
        let out_file = self.config_manager.exports_dir.join(format!(
            "export_{safe_chat}_{}.json",
            unix_timestamp_millis()
        ));
        let args = self.build_export_args(req, &out_file);
        self.run_captured(&args, req.namespace, DEFAULT_MAX_RETRIES)?;

        if !out_file.is_file() {
            return Err(TdlError::new(
                format!("Export output file was not created: {}", out_file.display()),
                "Try exporting with a smaller count or check disk space.",
            ));
        }

        let messages = Self::parse_export_file(&out_file);
        Ok((out_file, messages))
    }

    pub fn parse_export_file(export_file: &Path) -> Vec<ExportMessage> {
        let Ok(content) = fs::read_to_string(export_file) else {
            return Vec::new();
        };
        let Ok(value) = serde_json::from_str::<Value>(&content) else {
            return Vec::new();
        };
        let Some(raw_msgs) = value.get("messages").and_then(Value::as_array) else {
            return Vec::new();
        };

        let mut result = Vec::with_capacity(raw_msgs.len());
        for m in raw_msgs {
            let Some(obj) = m.as_object() else {
                continue;
            };
            let mid = obj.get("id").and_then(Value::as_i64).unwrap_or(0);
            let mut file_name = obj
                .get("file")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut date_ts = obj.get("date").and_then(Value::as_i64).unwrap_or(0);
            let mut text = obj
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            let mut size = 0u64;
            let mut mime = String::new();

            if let Some(raw) = obj.get("raw").and_then(Value::as_object) {
                if date_ts == 0 {
                    date_ts = raw.get("Date").and_then(Value::as_i64).unwrap_or(0);
                }
                if text.is_empty() {
                    text = raw
                        .get("Message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                }
                if let Some(doc) = raw
                    .get("Media")
                    .and_then(Value::as_object)
                    .and_then(|media| media.get("Document"))
                    .and_then(Value::as_object)
                {
                    size = doc.get("Size").and_then(Value::as_u64).unwrap_or(0);
                    mime = doc
                        .get("MimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if file_name.is_empty() {
                        if let Some(attrs) = doc.get("Attributes").and_then(Value::as_array) {
                            for attr in attrs {
                                if let Some(name) = attr.get("FileName").and_then(Value::as_str) {
                                    if !name.is_empty() {
                                        file_name = name.to_string();
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if file_name.is_empty() {
                if let Some(ext) = mime.rsplit('/').next().filter(|e| !e.is_empty()) {
                    file_name = format!("message_{mid}.{ext}");
                } else {
                    file_name = format!("message_{mid}");
                }
            }

            let media_type = parse_media_type(&mime, &file_name).to_string();
            result.push(ExportMessage {
                id: mid,
                file_name,
                size,
                date_ts,
                media_type,
                text,
            });
        }

        result
    }

    pub fn write_filtered_export(
        &self,
        original_export: &Path,
        selected_ids: &BTreeSet<i64>,
    ) -> Result<PathBuf> {
        let content = fs::read_to_string(original_export)?;
        let data: Value = serde_json::from_str(&content)?;
        let chat_id = data.get("id").cloned().unwrap_or(Value::Null);
        let filtered_msgs: Vec<Value> = data
            .get("messages")
            .and_then(Value::as_array)
            .map(|msgs| {
                msgs.iter()
                    .filter(|m| {
                        m.get("id")
                            .and_then(Value::as_i64)
                            .is_some_and(|id| selected_ids.contains(&id))
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let chat_id_str = match &chat_id {
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            _ => "chat".to_string(),
        };
        let filtered_path = self.config_manager.exports_dir.join(format!(
            "job_{}_{}.json",
            sanitize_filename(&chat_id_str, 80),
            unix_timestamp_millis()
        ));
        let payload = serde_json::json!({
            "id": chat_id,
            "messages": filtered_msgs,
        });
        save_json_atomic(&filtered_path, &payload)?;
        Ok(filtered_path)
    }

    fn log_offset(&self) -> u64 {
        fs::metadata(&self.tdl_log_path)
            .map(|m| m.len())
            .unwrap_or(0)
    }

    fn read_log_since(&self, offset: u64) -> String {
        read_file_since(&self.tdl_log_path, offset)
    }

    /// Run `tdl dl` with inherited stdin/stdout/stderr so prompts and progress bars work natively.
    /// Monitors `tdl`'s `latest.log` for CDN DC redirects to auto-retry with `--takeout`.
    /// On Ctrl+C, waits for `tdl` to save resume state before returning to the menu.
    pub fn run_download(
        &self,
        base_args: &[String],
        namespace: &str,
        max_retries: u32,
    ) -> Result<DownloadOutcome, TdlError> {
        self.ensure_storage_dir();
        let ns_lock = namespace_mutex(namespace);
        let _guard = ns_lock.lock().ok();

        let mut current_args = base_args.to_vec();
        let mut cdn_fallback_used = current_args.iter().any(|a| a == "--takeout");
        let mut attempt = 0u32;

        while attempt < max_retries {
            attempt += 1;
            let display_cmd = self.format_command(&current_args);
            self.config_manager.log(
                "INFO",
                &format!("Download attempt {attempt}/{max_retries}: {display_cmd}"),
            );

            let log_offset = self.log_offset();
            let _running = RunningGuard::enter(self.ctrlc_state.clone());

            let mut child = Command::new(&self.tdl_bin)
                .args(&current_args)
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(|e| map_spawn_error(&e, &self.tdl_bin))?;

            let mut cdn_redirect_detected = false;
            let mut last_log_check = Instant::now();

            let status = loop {
                if let Some(st) = child
                    .try_wait()
                    .map_err(|e| map_spawn_error(&e, &self.tdl_bin))?
                {
                    break st;
                }

                // Only trigger CDN fallback if user has NOT pressed Ctrl+C.
                if !cdn_fallback_used
                    && !self.ctrlc_state.interrupted.load(Ordering::SeqCst)
                    && last_log_check.elapsed() >= Duration::from_secs(1)
                {
                    last_log_check = Instant::now();
                    let new_log = self.read_log_since(log_offset);
                    if new_log.contains("redirect to CDN DC") {
                        cdn_redirect_detected = true;
                        self.config_manager.log(
                            "WARNING",
                            "Detected Telegram CDN DC redirect; retrying with --takeout.",
                        );
                        eprintln!(
                            "\n[CDN Redirect] Telegram redirected download to a CDN DC. Retrying with --takeout..."
                        );
                        let _ = child.kill();
                        break child
                            .wait()
                            .map_err(|e| map_spawn_error(&e, &self.tdl_bin))?;
                    }
                }

                thread::sleep(Duration::from_millis(150));
            };

            drop(_running);

            // If user pressed Ctrl+C, tdl has already finished saving resume state.
            if self.ctrlc_state.take_interrupted() {
                return Ok(DownloadOutcome::Interrupted);
            }

            if cdn_redirect_detected {
                cdn_fallback_used = true;
                if !current_args.iter().any(|a| a == "--takeout") {
                    current_args.push("--takeout".to_string());
                }
                attempt -= 1;
                continue;
            }

            if status.success() {
                let new_log = self.read_log_since(log_offset);
                if !cdn_fallback_used && new_log.contains("redirect to CDN DC") {
                    cdn_fallback_used = true;
                    current_args.push("--takeout".to_string());
                    attempt -= 1;
                    continue;
                }
                return Ok(DownloadOutcome::Success);
            }

            let new_log = self.read_log_since(log_offset);
            if !cdn_fallback_used && new_log.contains("redirect to CDN DC") {
                self.config_manager.log(
                    "WARNING",
                    "Detected Telegram CDN DC redirect in log; retrying with --takeout.",
                );
                eprintln!(
                    "\n[CDN Redirect] Telegram redirected download to a CDN DC. Retrying with --takeout..."
                );
                cdn_fallback_used = true;
                current_args.push("--takeout".to_string());
                attempt -= 1;
                continue;
            }

            if let Some(sec) = parse_flood_wait_seconds(&new_log) {
                if attempt < max_retries {
                    eprintln!(
                        "\n[Flood Wait] Rate limited by Telegram. Waiting {sec}s before retry..."
                    );
                    if self.sleep_interruptible(Duration::from_secs(sec + 1)) {
                        return Ok(DownloadOutcome::Interrupted);
                    }
                    continue;
                }
            }

            // Fail immediately on non-transient errors spotted in tdl's log.
            if is_fatal_download_log(&new_log) {
                let mapped = map_error(&new_log, "", namespace, &self.config_manager.log_file);
                return Err(mapped);
            }

            if attempt < max_retries {
                let backoff = 2u64.pow(attempt);
                eprintln!(
                    "\n[Retry] Download exited ({}). Retrying in {backoff}s...",
                    status
                        .code()
                        .map(|c| format!("code {c}"))
                        .unwrap_or_else(|| "signal".to_string())
                );
                if self.sleep_interruptible(Duration::from_secs(backoff)) {
                    return Ok(DownloadOutcome::Interrupted);
                }
                continue;
            }

            let reason = if !new_log.trim().is_empty() {
                map_error(&new_log, "", namespace, &self.config_manager.log_file).to_string()
            } else {
                format!(
                    "tdl exited with status {}",
                    status
                        .code()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "unknown".to_string())
                )
            };
            return Ok(DownloadOutcome::Failed {
                exit_code: status.code(),
                reason,
            });
        }

        Ok(DownloadOutcome::Failed {
            exit_code: None,
            reason: "Download failed after maximum retries.".to_string(),
        })
    }

    fn sleep_interruptible(&self, duration: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < duration {
            if self.ctrlc_state.take_interrupted() {
                return true;
            }
            thread::sleep(Duration::from_millis(100));
        }
        false
    }

    pub fn run_login(
        &self,
        namespace: &str,
        mode: LoginMode,
        desktop_path: Option<&Path>,
        passcode: Option<&str>,
    ) -> Result<bool, TdlError> {
        self.ensure_storage_dir();
        let ns_lock = namespace_mutex(namespace);
        let _guard = ns_lock.lock().ok();

        let args = self.build_login_args(namespace, mode, desktop_path, passcode);
        let display_cmd = self.format_command(&args);
        self.config_manager
            .log("INFO", &format!("Login: {display_cmd}"));

        println!("\nRunning: {display_cmd}");
        println!("Follow any prompts below (press Ctrl+C to cancel):\n");

        let _running = RunningGuard::enter(self.ctrlc_state.clone());
        let mut child = Command::new(&self.tdl_bin)
            .args(&args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| map_spawn_error(&e, &self.tdl_bin))?;

        let status = child
            .wait()
            .map_err(|e| map_spawn_error(&e, &self.tdl_bin))?;
        drop(_running);

        if self.ctrlc_state.take_interrupted() {
            println!("\nLogin cancelled.");
            return Ok(false);
        }

        if status.success() {
            let _ = self.config_manager.set_active_namespace(namespace);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn backup_namespace(&self, dst_file: &Path, namespace: &str) -> Result<bool, TdlError> {
        self.ensure_storage_dir();
        let args = self.build_backup_args(namespace, dst_file);
        self.run_captured(&args, namespace, DEFAULT_MAX_RETRIES)?;
        Ok(dst_file.is_file())
    }

    pub fn recover_namespace(&self, backup_file: &Path, namespace: &str) -> Result<(), TdlError> {
        self.ensure_storage_dir();
        let args = self.build_recover_args(namespace, backup_file);
        self.run_captured(&args, namespace, DEFAULT_MAX_RETRIES)?;
        Ok(())
    }
}

fn read_file_since(path: &Path, offset: u64) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let Ok(meta) = f.metadata() else {
        return String::new();
    };
    if meta.len() <= offset {
        return String::new();
    }
    if f.seek(SeekFrom::Start(offset)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn is_fatal_download_log(log_text: &str) -> bool {
    let lower = log_text.to_lowercase();
    lower.contains("database is used by another process")
        || lower.contains("no space left on device")
        || lower.contains("not enough space on the disk")
        || lower.contains("auth_key_unregistered")
        || lower.contains("session_revoked")
        || lower.contains("session_expired")
        || lower.contains("not authorized")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_client(storage: &Path) -> (TempDir, TdlClient) {
        let tmp = TempDir::new().unwrap();
        let mgr =
            ConfigManager::with_paths(tmp.path().to_path_buf(), tmp.path().join("data")).unwrap();
        let client = TdlClient::with_paths(
            PathBuf::from("tdl"),
            storage.to_path_buf(),
            tmp.path().join("latest.log"),
            mgr,
        );
        (tmp, client)
    }

    #[test]
    fn exact_args_version() {
        assert_eq!(TdlClient::build_version_args(), vec!["version"]);
    }

    #[test]
    fn exact_args_chat_ls() {
        let (_tmp, client) = make_client(Path::new("/mnt/d/PythonTools/tgd/data/tdl/linux"));
        assert_eq!(
            client.build_chat_ls_args("default"),
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "chat",
                "ls",
                "-o",
                "json",
                "-n",
                "default",
            ]
        );
    }

    #[test]
    fn exact_args_export_latest_and_everything() {
        let (_tmp, client) = make_client(Path::new("/mnt/d/PythonTools/tgd/data/tdl/linux"));
        let out = Path::new("/mnt/d/tgd_data/exports/export_123_1.json");

        // Latest N with filter expression
        let req_last = ExportChatRequest {
            chat: "1486549322",
            export_type: "last",
            count: 20,
            raw: true,
            with_content: true,
            filter_expr: "ID >= 100 && ID <= 500",
            namespace: "work",
        };
        assert_eq!(
            client.build_export_args(&req_last, out),
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "chat",
                "export",
                "-c",
                "1486549322",
                "-T",
                "last",
                "-i",
                "20",
                "-o",
                "/mnt/d/tgd_data/exports/export_123_1.json",
                "-n",
                "work",
                "--raw",
                "--with-content",
                "-f",
                "ID >= 100 && ID <= 500",
            ]
        );

        // Everything (-T time): must NOT include `-i` (Bug #2 fix)
        let req_all = ExportChatRequest {
            chat: "1486549322",
            export_type: "time",
            count: 999999,
            raw: true,
            with_content: true,
            filter_expr: "",
            namespace: "default",
        };
        assert_eq!(
            client.build_export_args(&req_all, out),
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "chat",
                "export",
                "-c",
                "1486549322",
                "-T",
                "time",
                "-o",
                "/mnt/d/tgd_data/exports/export_123_1.json",
                "-n",
                "default",
                "--raw",
                "--with-content",
            ]
        );
    }

    #[test]
    fn exact_args_dl_export_link_and_resume() {
        let (_tmp, client) = make_client(Path::new("/mnt/d/PythonTools/tgd/data/tdl/linux"));
        let export_file = Path::new("/mnt/d/tgd_data/exports/job 1.json");
        let dest_dir = Path::new("/mnt/d/downloads/Telegram/日本語 Channel");
        let exts = ["mp4", "mkv"];

        // 1. Export download with spaces, non-ASCII, extension filter, takeout
        let args_export = client.build_dl_args(&DlArgsOptions {
            export_file: Some(export_file),
            url: None,
            dest_dir: Some(dest_dir),
            namespace: "default",
            skip_same: true,
            resume: true,
            include_exts: Some(&exts),
            exclude_exts: None,
            takeout: true,
            template: None,
        });
        assert_eq!(
            args_export,
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "dl",
                "-n",
                "default",
                "-d",
                "/mnt/d/downloads/Telegram/日本語 Channel",
                "--template",
                FILENAME_TEMPLATE,
                "-f",
                "/mnt/d/tgd_data/exports/job 1.json",
                "--skip-same",
                "--continue",
                "-i",
                "mp4,mkv",
                "--takeout",
            ]
        );

        // 2. Single link download
        let args_link = client.build_dl_args(&DlArgsOptions {
            export_file: None,
            url: Some("https://t.me/c/4418408088/4323"),
            dest_dir: Some(Path::new("/mnt/d/downloads/Telegram")),
            namespace: "default",
            skip_same: true,
            resume: true,
            include_exts: None,
            exclude_exts: None,
            takeout: false,
            template: None,
        });
        assert_eq!(
            args_link,
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "dl",
                "-n",
                "default",
                "-d",
                "/mnt/d/downloads/Telegram",
                "--template",
                FILENAME_TEMPLATE,
                "-u",
                "https://t.me/c/4418408088/4323",
                "--skip-same",
                "--continue",
            ]
        );

        // 3. Retry/resume last download
        let args_resume = client.build_dl_args(&DlArgsOptions {
            export_file: None,
            url: None,
            dest_dir: Some(Path::new("/mnt/d/downloads/Telegram")),
            namespace: "default",
            skip_same: true,
            resume: true,
            include_exts: None,
            exclude_exts: None,
            takeout: false,
            template: None,
        });
        assert_eq!(
            args_resume,
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "dl",
                "-n",
                "default",
                "-d",
                "/mnt/d/downloads/Telegram",
                "--template",
                FILENAME_TEMPLATE,
                "--skip-same",
                "--continue",
            ]
        );
    }

    #[test]
    fn exact_args_login_backup_recover_and_redaction() {
        let (_tmp, client) = make_client(Path::new("/mnt/d/PythonTools/tgd/data/tdl/linux"));

        let login_desktop = client.build_login_args(
            "work",
            LoginMode::Desktop,
            Some(Path::new("/home/user/.local/share/TelegramDesktop")),
            Some("super-secret"),
        );
        assert_eq!(
            login_desktop,
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "login",
                "-n",
                "work",
                "-T",
                "desktop",
                "-d",
                "/home/user/.local/share/TelegramDesktop",
                "-p",
                "super-secret",
            ]
        );
        let displayed = client.format_command(&login_desktop);
        assert!(!displayed.contains("super-secret"));
        assert!(displayed.contains("-p ***"));

        assert_eq!(
            client.build_login_args("second", LoginMode::Code, None, None),
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "login",
                "-n",
                "second",
                "-T",
                "code",
            ]
        );

        assert_eq!(
            client.build_login_args("qracc", LoginMode::Qr, None, None),
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "login",
                "-n",
                "qracc",
                "-T",
                "qr",
            ]
        );

        assert_eq!(
            client.build_backup_args("default", Path::new("/mnt/d/tgd_data/backups/b.tdl")),
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "backup",
                "-n",
                "default",
                "-d",
                "/mnt/d/tgd_data/backups/b.tdl",
            ]
        );

        assert_eq!(
            client.build_recover_args("default", Path::new("/mnt/d/tgd_data/backups/b.tdl")),
            vec![
                "--storage",
                "type=bolt,path=/mnt/d/PythonTools/tgd/data/tdl/linux",
                "recover",
                "-n",
                "default",
                "-f",
                "/mnt/d/tgd_data/backups/b.tdl",
            ]
        );
    }

    #[test]
    fn parse_media_type_and_export_fixtures() {
        assert_eq!(parse_media_type("video/mp4", "lecture.mp4"), "Video");
        assert_eq!(parse_media_type("audio/mpeg", "song.mp3"), "Audio");
        assert_eq!(parse_media_type("application/pdf", "notes.pdf"), "PDF-Docs");
        assert_eq!(parse_media_type("image/jpeg", "photo.jpg"), "Images");
        assert_eq!(
            parse_media_type("application/zip", "bundle.zip"),
            "Archives"
        );
        assert_eq!(
            parse_media_type("application/octet-stream", "data.bin"),
            "Other"
        );

        let simple =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/export_simple.json");
        let msgs_simple = TdlClient::parse_export_file(&simple);
        assert_eq!(msgs_simple.len(), 2);
        assert_eq!(msgs_simple[0].id, 4046);
        assert_eq!(msgs_simple[0].file_name, "FM Marathon Notes.pdf");
        assert_eq!(msgs_simple[0].media_type, "PDF-Docs");
        assert_eq!(msgs_simple[0].text, "Handwritten notes");

        let raw = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/export_raw.json");
        let msgs_raw = TdlClient::parse_export_file(&raw);
        assert_eq!(msgs_raw.len(), 3);
        assert_eq!(msgs_raw[0].size, 15460667);
        assert_eq!(msgs_raw[0].size_str(), "14.7 MB");
        assert_eq!(msgs_raw[1].media_type, "Video");
        assert_eq!(msgs_raw[1].size_str(), "312.2 MB");
        assert_eq!(msgs_raw[2].media_type, "Audio");
        assert_eq!(msgs_raw[2].size_str(), "5.0 MB");
    }

    #[test]
    fn error_mapping_covers_all_required_cases() {
        let log = Path::new("/tmp/tgd.log");

        // 1. tdl not found
        let not_found = io::Error::new(io::ErrorKind::NotFound, "missing");
        let err_nf = map_spawn_error(&not_found, Path::new("tdl"));
        assert!(err_nf.message.contains("not found"));
        assert!(err_nf.fix.contains("PATH"));

        // 2. session expired
        let err_exp = map_error("RPC error: AUTH_KEY_UNREGISTERED", "", "default", log);
        assert!(err_exp.message.contains("missing or expired"));
        assert!(err_exp.fix.contains("Accounts"));

        // 3. database locked
        let err_lock = map_error(
            "Current database is used by another process, please terminate it first",
            "",
            "default",
            log,
        );
        assert!(err_lock.message.contains("locked"));

        // 4. network failure
        let err_net = map_error(
            "dial tcp: lookup api.telegram.org: no such host",
            "",
            "default",
            log,
        );
        assert!(err_net.message.contains("Network connection"));

        // 5. disk full
        let err_full = map_error("write file: no space left on device", "", "default", log);
        assert!(err_full.message.contains("Disk is full"));

        // Flood wait
        let err_flood = map_error("RPC error: FLOOD_WAIT_120 occurred", "", "default", log);
        assert!(err_flood.message.contains("FLOOD_WAIT_120"));
        assert!(err_flood.fix.contains("120 seconds"));
    }

    #[test]
    fn parse_version_handles_empty_output() {
        assert_eq!(parse_version_output(""), "unknown");
        assert_eq!(
            parse_version_output("Version: 0.20.4\nCommit: 9d7d49e\n"),
            "0.20.4"
        );
    }
}
