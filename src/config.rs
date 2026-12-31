use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use chrono::Local;
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::tdl::{ChatInfo, TdlClient, TdlError};

pub const DEFAULT_DOWNLOAD_ROOT_REL: &str = "../../downloads/Telegram";
pub const CACHE_TTL_SECONDS: u64 = 24 * 3600;
const MAX_RECENTS: usize = 20;

const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn regex_windows_abs() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-zA-Z]:[\\/]").ok())
        .as_ref()
}

fn regex_msg_link() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:https?://)?t\.me/(?:c/(\d+)|([a-zA-Z0-9_]+))/(\d+)/?").ok())
        .as_ref()
}

fn regex_chat_link() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:https?://)?t\.me/([a-zA-Z0-9_]+)/?$").ok())
        .as_ref()
}

pub fn get_os_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

/// Detect the `tgd` project root directory on the shared drive.
pub fn detect_project_root() -> PathBuf {
    if let Some(env_root) = std::env::var_os("TGD_PROJECT_ROOT") {
        let p = PathBuf::from(env_root);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("data").join("tdl").is_dir() {
            return cwd;
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            // Case 1: <project>/bin/tgd(.exe)
            if let Some(parent) = exe_dir.parent() {
                if parent.join("data").join("tdl").is_dir() {
                    return parent.to_path_buf();
                }
                // Case 2: <tools>/bin/tgd(.exe) alongside <tools>/tgd/data/tdl
                let sibling = parent.join("tgd");
                if sibling.join("data").join("tdl").is_dir() {
                    return sibling;
                }
            }
            // Case 3: walk up from executable location
            for ancestor in exe_dir.ancestors().take(5) {
                if ancestor.join("data").join("tdl").is_dir() {
                    return ancestor.to_path_buf();
                }
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors().take(5) {
            if ancestor.join("data").join("tdl").is_dir() {
                return ancestor.to_path_buf();
            }
        }
        return cwd;
    }

    PathBuf::from(".")
}

pub fn drive_root_for(project_root: &Path) -> PathBuf {
    project_root
        .parent()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| project_root.to_path_buf())
}

pub fn default_data_dir_for(project_root: &Path) -> PathBuf {
    if let Some(env_data) = std::env::var_os("TGD_DATA_DIR") {
        let p = PathBuf::from(env_data);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    drive_root_for(project_root).join("ToolData").join("tgd")
}

pub fn get_tdl_storage_dir(project_root: &Path, os_name: Option<&str>) -> PathBuf {
    if os_name.is_none() {
        if let Some(env_storage) = std::env::var_os("TGD_STORAGE_DIR") {
            let p = PathBuf::from(env_storage);
            if !p.as_os_str().is_empty() {
                return p;
            }
        }
    }
    let target_os = match os_name {
        Some(name) => name,
        None => get_os_name(),
    };
    project_root.join("data").join("tdl").join(target_os)
}

pub fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

pub fn is_on_shared_drive(path: &Path, drive_root: &Path) -> bool {
    let resolved_path = fs::canonicalize(path).unwrap_or_else(|_| normalize_lexical(path));
    let resolved_root =
        fs::canonicalize(drive_root).unwrap_or_else(|_| normalize_lexical(drive_root));
    resolved_path.starts_with(&resolved_root)
}

fn find_case_insensitive_path(base: &Path, parts: &[&str]) -> PathBuf {
    let mut current = base.to_path_buf();
    for part in parts {
        let exact = current.join(part);
        if exact.exists() {
            current = exact;
            continue;
        }
        let mut matched: Option<PathBuf> = None;
        if current.is_dir() {
            let part_l = part.to_lowercase();
            if let Ok(entries) = fs::read_dir(&current) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name == part_l {
                        matched = Some(entry.path());
                        break;
                    }
                }
            }
        }
        current = matched.unwrap_or(exact);
    }
    current
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

pub fn home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
    } else {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

pub fn resolve_download_root(raw_path: Option<&str>, project_root: &Path) -> PathBuf {
    let drive_root = drive_root_for(project_root);
    let default_root = normalize_lexical(&project_root.join(DEFAULT_DOWNLOAD_ROOT_REL));

    let raw_str = match raw_path {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => return default_root,
    };

    // Handle legacy Windows drive-letter paths when running on Linux.
    if !cfg!(windows) {
        if let Some(re) = regex_windows_abs() {
            if re.is_match(raw_str) {
                let rel_part = re.replace(raw_str, "").replace('\\', "/");
                let parts: Vec<&str> = rel_part.split('/').filter(|p| !p.is_empty()).collect();
                return find_case_insensitive_path(&drive_root, &parts);
            }
        }
    }

    let p = expand_tilde(raw_str);
    if p.is_absolute() {
        p
    } else {
        normalize_lexical(&project_root.join(p))
    }
}

fn compute_relative_posix(target: &Path, base: &Path) -> Option<String> {
    use std::path::Component;
    let target_comps: Vec<Component<'_>> = target.components().collect();
    let base_comps: Vec<Component<'_>> = base.components().collect();

    let mut common = 0usize;
    while common < target_comps.len()
        && common < base_comps.len()
        && target_comps[common] == base_comps[common]
    {
        common += 1;
    }

    // On Windows, different drive prefixes yield common == 0.
    if cfg!(windows) && common == 0 {
        return None;
    }

    let mut parts: Vec<String> = Vec::new();
    for comp in &base_comps[common..] {
        if matches!(comp, Component::Normal(_)) {
            parts.push("..".to_string());
        }
    }
    for comp in &target_comps[common..] {
        match comp {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::ParentDir => parts.push("..".to_string()),
            _ => {}
        }
    }

    if parts.is_empty() {
        Some(".".to_string())
    } else {
        Some(parts.join("/"))
    }
}

pub fn format_download_root_for_config(path: &Path, project_root: &Path) -> String {
    let resolved_target = if path.is_absolute() {
        path.to_path_buf()
    } else {
        resolve_download_root(Some(&path.to_string_lossy()), project_root)
    };
    let target =
        fs::canonicalize(&resolved_target).unwrap_or_else(|_| normalize_lexical(&resolved_target));
    let base = fs::canonicalize(project_root).unwrap_or_else(|_| normalize_lexical(project_root));

    compute_relative_posix(&target, &base).unwrap_or_else(|| target.to_string_lossy().into_owned())
}

pub fn sanitize_filename(name: &str, max_length: usize) -> String {
    if name.is_empty() {
        return "unnamed".to_string();
    }
    let mut cleaned: String = name
        .chars()
        .map(|ch| {
            let code = ch as u32;
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || code <= 0x1f {
                '_'
            } else {
                ch
            }
        })
        .collect();

    cleaned = cleaned.trim_matches(['.', ' ']).to_string();

    let base_upper = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED_WINDOWS_NAMES.contains(&base_upper.as_str()) {
        cleaned = format!("_{cleaned}");
    }

    if cleaned.chars().count() > max_length {
        cleaned = cleaned.chars().take(max_length).collect();
        cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    }

    if cleaned.is_empty() {
        "unnamed".to_string()
    } else {
        cleaned
    }
}

#[allow(dead_code)]
pub fn to_windows_long_path(path: &Path) -> String {
    let p = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let s = p.to_string_lossy().into_owned();
    if cfg!(windows) && s.len() >= 240 && !s.starts_with(r"\\?\") {
        format!(r"\\?\{s}")
    } else {
        s
    }
}

pub fn detect_telegram_desktop_dir(home: Option<&Path>) -> Option<PathBuf> {
    if cfg!(windows) && home.is_none() {
        return None;
    }
    let base_owned;
    let base = match home {
        Some(h) => h,
        None => {
            base_owned = home_dir()?;
            &base_owned
        }
    };
    let candidates = [
        base.join(".local").join("share").join("TelegramDesktop"),
        base.join(".var")
            .join("app")
            .join("org.telegram.desktop")
            .join("data")
            .join("TelegramDesktop"),
        base.join("snap")
            .join("telegram-desktop")
            .join("current")
            .join(".local")
            .join("share")
            .join("TelegramDesktop"),
    ];
    for c in &candidates {
        if c.join("tdata").is_dir() {
            return Some(c.clone());
        }
    }
    for c in &candidates {
        if c.is_dir() {
            return Some(c.clone());
        }
    }
    None
}

pub fn is_disk_full_io_error(err: &io::Error) -> bool {
    let raw = err.raw_os_error();
    let msg = err.to_string().to_lowercase();
    matches!(raw, Some(28) | Some(112))
        || msg.contains("no space left on device")
        || msg.contains("not enough space on the disk")
        || msg.contains("disk full")
        || msg.contains("enospc")
}

pub fn format_io_error_with_fix(context: &str, err: &io::Error) -> String {
    if is_disk_full_io_error(err) {
        format!(
            "{context}: disk is full.\n  -> Fix: Free up disk space on the target drive and try again."
        )
    } else {
        format!(
            "{context}: {err}\n  -> Fix: Check folder permissions and verify the shared drive is mounted read-write."
        )
    }
}

pub fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn unix_timestamp_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn unix_timestamp_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

pub fn format_path_posix(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.len() > 1 {
        s.trim_end_matches('/').to_string()
    } else {
        s
    }
}

// --- JSON Schemas matching the Python version in place ---

fn default_download_root_str() -> String {
    DEFAULT_DOWNLOAD_ROOT_REL.to_string()
}

fn default_namespace() -> String {
    "default".to_string()
}

fn default_true() -> bool {
    true
}

fn default_mode() -> u8 {
    1
}

fn default_count() -> u64 {
    20
}

fn default_filter_type() -> String {
    "All".to_string()
}

fn default_chat_type() -> String {
    "channel".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppConfig {
    #[serde(default = "default_download_root_str")]
    pub download_root: String,
    #[serde(default = "default_namespace")]
    pub last_namespace: String,
    #[serde(default = "default_true")]
    pub auto_backup: bool,
    #[serde(default)]
    pub last_backup_date: String,
    #[serde(default)]
    pub warned_backup_credentials: bool,
    #[serde(default)]
    pub checked_old_wrapper_import: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            download_root: default_download_root_str(),
            last_namespace: default_namespace(),
            auto_backup: true,
            last_backup_date: String::new(),
            warned_backup_credentials: false,
            checked_old_wrapper_import: false,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedChat {
    pub id: i64,
    #[serde(default)]
    pub visible_name: String,
    #[serde(default)]
    pub username: String,
    #[serde(rename = "type", default = "default_chat_type")]
    pub chat_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<f64>,
}

impl SavedChat {
    pub fn from_chat_info(chat: &ChatInfo, timestamp: Option<f64>) -> Self {
        Self {
            id: chat.id,
            visible_name: chat.visible_name.clone(),
            username: chat.username.clone(),
            chat_type: chat.chat_type.clone(),
            timestamp,
        }
    }

    pub fn to_chat_info(&self) -> ChatInfo {
        ChatInfo {
            id: self.id,
            chat_type: self.chat_type.clone(),
            visible_name: self.visible_name.clone(),
            username: self.username.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChannelHistoryEntry {
    #[serde(default = "default_mode")]
    pub mode: u8,
    #[serde(default = "default_count")]
    pub count: u64,
    #[serde(default = "default_filter_type")]
    pub filter_type: String,
    #[serde(default)]
    pub date_from: String,
    #[serde(default)]
    pub date_to: String,
    #[serde(default)]
    pub id_min: Option<i64>,
    #[serde(default)]
    pub id_max: Option<i64>,
}

impl Default for ChannelHistoryEntry {
    fn default() -> Self {
        Self {
            mode: default_mode(),
            count: default_count(),
            filter_type: default_filter_type(),
            date_from: String::new(),
            date_to: String::new(),
            id_min: None,
            id_max: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FailedDownloadEntry {
    #[serde(default)]
    pub line: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dest_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub takeout: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResolveResult {
    Chat(ChatInfo),
    MessageLink(String),
    None,
}

/// Resolve an arbitrary user input into either a ChatInfo or a single message URL.
pub fn resolve_channel(input_str: &str, all_chats: &[ChatInfo]) -> ResolveResult {
    let s = input_str.trim();
    if s.is_empty() {
        return ResolveResult::None;
    }

    // Single message link
    if let Some(re) = regex_msg_link() {
        if re.is_match(s) {
            let url = if s.starts_with("http://") || s.starts_with("https://") {
                s.to_string()
            } else {
                format!("https://{s}")
            };
            return ResolveResult::MessageLink(url);
        }
    }

    // Direct numeric ID
    let clean_num = s.strip_prefix('-').unwrap_or(s);
    if !clean_num.is_empty() && clean_num.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(target_id) = s.parse::<i64>() {
            for c in all_chats {
                if c.id == target_id || c.id.unsigned_abs() == target_id.unsigned_abs() {
                    return ResolveResult::Chat(c.clone());
                }
            }
            return ResolveResult::Chat(ChatInfo {
                id: target_id,
                chat_type: "channel".to_string(),
                visible_name: format!("Chat {target_id}"),
                username: String::new(),
            });
        }
    }

    // Username or t.me link
    let username = regex_chat_link()
        .and_then(|re| re.captures(s))
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| s.trim_start_matches('@').to_string());

    let username_l = username.to_lowercase();
    for c in all_chats {
        if !c.username.is_empty() && c.username.to_lowercase() == username_l {
            return ResolveResult::Chat(c.clone());
        }
    }

    ResolveResult::Chat(ChatInfo {
        id: 0,
        chat_type: "channel".to_string(),
        visible_name: format!("@{username}"),
        username,
    })
}

#[cfg(test)]
pub fn search_chats_in_list(query: &str, all_chats: &[ChatInfo]) -> Vec<ChatInfo> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    all_chats
        .iter()
        .filter(|c| {
            c.visible_name.to_lowercase().contains(&q)
                || c.username.to_lowercase().contains(&q)
                || c.id.to_string().contains(&q)
        })
        .cloned()
        .collect()
}

/// History key: numeric chat ID, or `@<username_lower>` when ID is 0 (fixing Python collision on "0").
pub fn history_key_for(chat: &ChatInfo) -> String {
    if chat.id != 0 {
        chat.id.to_string()
    } else if !chat.username.trim().is_empty() {
        format!("@{}", chat.username.trim().to_lowercase())
    } else {
        "0".to_string()
    }
}

/// Write bytes atomically: temp file in same dir -> flush -> sync_all -> rename.
pub fn write_bytes_atomic(file_path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = file_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| anyhow::anyhow!(format_io_error_with_fix("Failed to create folder", &e)))?;

    let file_name = file_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let pid = std::process::id();
    let nanos = unix_timestamp_nanos();
    let temp_path = parent.join(format!("{file_name}.{pid}.{nanos}.tmp"));

    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&temp_path)?;
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        fs::rename(&temp_path, file_path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(anyhow::anyhow!(format_io_error_with_fix(
            &format!("Failed to save '{}'", file_path.display()),
            &err
        )));
    }
    Ok(())
}

pub fn save_json_atomic<T: Serialize>(file_path: &Path, data: &T) -> Result<()> {
    let json = serde_json::to_vec_pretty(data)
        .with_context(|| format!("Failed to serialize JSON for '{}'", file_path.display()))?;
    write_bytes_atomic(file_path, &json)
}

#[derive(Clone)]
pub struct ConfigManager {
    pub project_root: PathBuf,
    pub drive_root: PathBuf,
    pub data_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub exports_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub config_file: PathBuf,
    pub favorites_file: PathBuf,
    pub recents_file: PathBuf,
    pub history_file: PathBuf,
    pub failed_file: PathBuf,
    pub log_file: PathBuf,
    log_lock: Arc<Mutex<()>>,
}

impl ConfigManager {
    pub fn new() -> Result<Self> {
        let project_root = detect_project_root();
        let data_dir = default_data_dir_for(&project_root);
        Self::with_paths(project_root, data_dir)
    }

    pub fn with_paths(project_root: PathBuf, data_dir: PathBuf) -> Result<Self> {
        let drive_root = drive_root_for(&project_root);
        let mut mgr = Self::build_struct(project_root, drive_root, data_dir);
        mgr.ensure_directories()?;
        Ok(mgr)
    }

    fn build_struct(project_root: PathBuf, drive_root: PathBuf, data_dir: PathBuf) -> Self {
        let backups_dir = data_dir.join("backups");
        let cache_dir = data_dir.join("cache");
        let exports_dir = data_dir.join("exports");
        let logs_dir = data_dir.join("logs");
        let config_file = data_dir.join("config.json");
        let favorites_file = data_dir.join("favorites.json");
        let recents_file = data_dir.join("recents.json");
        let history_file = data_dir.join("channel_history.json");
        let failed_file = data_dir.join("failed_downloads.json");
        let log_file = logs_dir.join("tgd.log");
        Self {
            project_root,
            drive_root,
            data_dir,
            backups_dir,
            cache_dir,
            exports_dir,
            logs_dir,
            config_file,
            favorites_file,
            recents_file,
            history_file,
            failed_file,
            log_file,
            log_lock: Arc::new(Mutex::new(())),
        }
    }

    fn ensure_directories(&mut self) -> Result<()> {
        let dirs = [
            &self.data_dir,
            &self.backups_dir,
            &self.cache_dir,
            &self.exports_dir,
            &self.logs_dir,
        ];
        let mut failed = false;
        for d in dirs {
            if fs::create_dir_all(d).is_err() && !d.is_dir() {
                failed = true;
                break;
            }
        }
        if failed {
            let fallback = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join("tgd_data");
            let updated =
                Self::build_struct(self.project_root.clone(), self.drive_root.clone(), fallback);
            for d in [
                &updated.data_dir,
                &updated.backups_dir,
                &updated.cache_dir,
                &updated.exports_dir,
                &updated.logs_dir,
            ] {
                fs::create_dir_all(d).map_err(|e| {
                    anyhow::anyhow!(format_io_error_with_fix(
                        &format!("Failed to initialize data directory '{}'", d.display()),
                        &e
                    ))
                })?;
            }
            *self = updated;
        }
        Ok(())
    }

    pub fn log(&self, level: &str, message: &str) {
        let _guard = self.log_lock.lock().ok();
        let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = fs::create_dir_all(&self.logs_dir);
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_file)
        {
            let _ = writeln!(f, "[{ts}] [{level}] {message}");
        }
    }

    pub fn load_json_safe<T: DeserializeOwned>(&self, file_path: &Path, default: T) -> T {
        if !file_path.is_file() {
            return default;
        }
        let content = match fs::read_to_string(file_path) {
            Ok(c) => c,
            Err(err) => {
                self.log(
                    "WARNING",
                    &format!("Failed to read JSON '{}': {err}", file_path.display()),
                );
                return default;
            }
        };
        match serde_json::from_str::<T>(&content) {
            Ok(val) => val,
            Err(err) => {
                self.log(
                    "WARNING",
                    &format!(
                        "Corrupt JSON file '{}': {err}. Renaming to .bad",
                        file_path.display()
                    ),
                );
                let name = file_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "file.json".to_string());
                let bad_path =
                    file_path.with_file_name(format!("{name}.bad_{}", unix_timestamp_secs()));
                let _ = fs::rename(file_path, bad_path);
                default
            }
        }
    }

    pub fn save_json_safe<T: Serialize>(&self, file_path: &Path, data: &T) -> Result<()> {
        save_json_atomic(file_path, data).inspect_err(|err| {
            self.log(
                "ERROR",
                &format!("Failed to save JSON '{}': {err}", file_path.display()),
            );
        })
    }

    // --- Config ---

    pub fn get_config(&self) -> AppConfig {
        self.load_json_safe(&self.config_file, AppConfig::default())
    }

    pub fn save_config(&self, cfg: &AppConfig) -> Result<()> {
        self.save_json_safe(&self.config_file, cfg)
    }

    pub fn get_download_root(&self) -> PathBuf {
        let cfg = self.get_config();
        resolve_download_root(Some(&cfg.download_root), &self.project_root)
    }

    pub fn update_config<F: FnOnce(&mut AppConfig)>(&self, updater: F) -> Result<AppConfig> {
        let mut cfg = self.get_config();
        updater(&mut cfg);
        self.save_config(&cfg)?;
        Ok(cfg)
    }

    // --- Namespaces ---

    pub fn list_namespaces(&self, storage_dir: &Path) -> Vec<String> {
        if !storage_dir.is_dir() {
            return vec!["default".to_string()];
        }
        let mut namespaces: HashSet<String> = HashSet::new();
        if let Ok(entries) = fs::read_dir(storage_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name.ends_with(".lock") || name.ends_with(".tmp") {
                    continue;
                }
                namespaces.insert(name);
            }
        }
        if namespaces.is_empty() {
            return vec!["default".to_string()];
        }
        let mut sorted: Vec<String> = namespaces.into_iter().collect();
        sorted.sort();
        sorted
    }

    pub fn get_active_namespace(&self, storage_dir: &Path) -> String {
        let namespaces = self.list_namespaces(storage_dir);
        if namespaces.len() == 1 {
            return namespaces[0].clone();
        }
        let cfg = self.get_config();
        if namespaces.iter().any(|n| n == &cfg.last_namespace) {
            cfg.last_namespace
        } else {
            namespaces
                .first()
                .cloned()
                .unwrap_or_else(|| "default".to_string())
        }
    }

    pub fn set_active_namespace(&self, namespace: &str) -> Result<()> {
        let ns = namespace.to_string();
        self.update_config(|cfg| cfg.last_namespace = ns)?;
        Ok(())
    }

    // --- Favorites ---

    pub fn get_favorites(&self) -> Vec<SavedChat> {
        self.load_json_safe(&self.favorites_file, Vec::new())
    }

    pub fn save_favorites(&self, favs: &[SavedChat]) -> Result<()> {
        self.save_json_safe(&self.favorites_file, &favs)
    }

    pub fn is_favorite(&self, chat_id: i64) -> bool {
        self.get_favorites().iter().any(|f| f.id == chat_id)
    }

    pub fn toggle_favorite(&self, chat: &ChatInfo) -> Result<bool> {
        let mut favs = self.get_favorites();
        if favs.iter().any(|f| f.id == chat.id) {
            favs.retain(|f| f.id != chat.id);
            self.save_favorites(&favs)?;
            Ok(false)
        } else {
            favs.push(SavedChat::from_chat_info(chat, None));
            self.save_favorites(&favs)?;
            Ok(true)
        }
    }

    // --- Recents ---

    pub fn get_recents(&self) -> Vec<SavedChat> {
        self.load_json_safe(&self.recents_file, Vec::new())
    }

    pub fn record_recent(&self, chat: &ChatInfo) -> Result<()> {
        let mut recents = self.get_recents();
        recents.retain(|r| r.id != chat.id);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        recents.insert(0, SavedChat::from_chat_info(chat, Some(now)));
        recents.truncate(MAX_RECENTS);
        self.save_json_safe(&self.recents_file, &recents)
    }

    // --- Channel History ---

    pub fn get_channel_history_map(&self) -> Map<String, Value> {
        self.load_json_safe(&self.history_file, Map::new())
    }

    pub fn get_channel_history(&self, chat: &ChatInfo) -> ChannelHistoryEntry {
        let map = self.get_channel_history_map();
        let primary_key = history_key_for(chat);
        if let Some(val) = map.get(&primary_key) {
            if let Ok(entry) = serde_json::from_value::<ChannelHistoryEntry>(val.clone()) {
                return entry;
            }
        }
        // Fallback to legacy "0" key for uncached @username channels.
        if chat.id == 0 && primary_key != "0" {
            if let Some(val) = map.get("0") {
                if let Ok(entry) = serde_json::from_value::<ChannelHistoryEntry>(val.clone()) {
                    return entry;
                }
            }
        }
        ChannelHistoryEntry::default()
    }

    pub fn save_channel_history(&self, chat: &ChatInfo, entry: &ChannelHistoryEntry) -> Result<()> {
        let mut map = self.get_channel_history_map();
        let key = history_key_for(chat);
        let val = serde_json::to_value(entry)?;
        map.insert(key, val);
        self.save_json_safe(&self.history_file, &map)
    }

    // --- Failed Downloads ---

    pub fn get_failed_downloads(&self) -> Vec<FailedDownloadEntry> {
        self.load_json_safe(&self.failed_file, Vec::new())
    }

    pub fn save_failed_downloads(&self, fails: &[FailedDownloadEntry]) -> Result<()> {
        self.save_json_safe(&self.failed_file, &fails)
    }

    pub fn clear_failed_downloads(&self) -> Result<()> {
        let empty: Vec<FailedDownloadEntry> = Vec::new();
        self.save_json_safe(&self.failed_file, &empty)
    }

    // --- Channel Cache ---

    pub fn cache_file_for(&self, namespace: &str) -> PathBuf {
        self.cache_dir.join(format!(
            "channels_{}.json",
            sanitize_filename(namespace, 100)
        ))
    }

    pub fn load_cached_chats(&self, namespace: &str, ignore_ttl: bool) -> Option<Vec<ChatInfo>> {
        let cache_file = self.cache_file_for(namespace);
        if !cache_file.is_file() {
            return None;
        }
        if !ignore_ttl {
            let mtime = fs::metadata(&cache_file).ok()?.modified().ok()?;
            let age = SystemTime::now().duration_since(mtime).ok()?;
            if age.as_secs() >= CACHE_TTL_SECONDS {
                return None;
            }
        }
        let content = fs::read_to_string(&cache_file).ok()?;
        let chats: Vec<ChatInfo> = serde_json::from_str(&content).ok()?;
        Some(chats)
    }

    pub fn get_chats(
        &self,
        tdl_client: &TdlClient,
        namespace: &str,
        force_refresh: bool,
    ) -> std::result::Result<Vec<ChatInfo>, TdlError> {
        if !force_refresh {
            if let Some(cached) = self.load_cached_chats(namespace, false) {
                return Ok(cached);
            }
        }
        let chats = tdl_client.list_chats(namespace)?;
        let cache_file = self.cache_file_for(namespace);
        if let Err(err) = self.save_json_safe(&cache_file, &chats) {
            self.log("WARNING", &format!("Could not save channel cache: {err}"));
        }
        Ok(chats)
    }

    pub fn get_home_channels(
        &self,
        tdl_client: &TdlClient,
        namespace: &str,
    ) -> std::result::Result<Vec<(ChatInfo, bool)>, TdlError> {
        let all_chats = self.get_chats(tdl_client, namespace, false)?;
        let by_id: std::collections::HashMap<i64, ChatInfo> =
            all_chats.into_iter().map(|c| (c.id, c)).collect();

        let favs = self.get_favorites();
        let recents = self.get_recents();
        let mut results: Vec<(ChatInfo, bool)> = Vec::new();
        let mut seen: HashSet<i64> = HashSet::new();

        for f in favs {
            if seen.insert(f.id) {
                let chat = by_id
                    .get(&f.id)
                    .cloned()
                    .unwrap_or_else(|| f.to_chat_info());
                results.push((chat, true));
                if results.len() >= 9 {
                    return Ok(results);
                }
            }
        }

        for r in recents {
            if seen.insert(r.id) {
                let chat = by_id
                    .get(&r.id)
                    .cloned()
                    .unwrap_or_else(|| r.to_chat_info());
                results.push((chat, false));
                if results.len() >= 9 {
                    break;
                }
            }
        }

        Ok(results)
    }

    // --- Legacy Wrapper Favorites ---

    pub fn old_wrapper_dir(&self) -> PathBuf {
        self.project_root
            .parent()
            .unwrap_or(&self.project_root)
            .join("tdl")
    }

    pub fn check_old_wrapper_favorites(&self) -> Vec<ChatInfo> {
        let old_data = self.old_wrapper_dir().join("data");
        let mut found = Vec::new();
        if !old_data.is_dir() {
            return found;
        }
        if let Ok(entries) = fs::read_dir(&old_data) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(content) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<Value>(&content) else {
                    continue;
                };
                let Some(presets) = value.get("presets").and_then(Value::as_object) else {
                    continue;
                };
                for (name, preset) in presets {
                    if let Some(chat_val) = preset.get("chat") {
                        let id = chat_val
                            .as_i64()
                            .or_else(|| chat_val.as_str().and_then(|s| s.parse::<i64>().ok()));
                        if let Some(cid) = id {
                            found.push(ChatInfo {
                                id: cid,
                                chat_type: "channel".to_string(),
                                visible_name: name.clone(),
                                username: String::new(),
                            });
                        }
                    }
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn sanitize_filename_rules() {
        assert_eq!(
            sanitize_filename("test:file*name?.mp4", 150),
            "test_file_name_.mp4"
        );
        assert_eq!(sanitize_filename("CON", 150), "_CON");
        assert_eq!(sanitize_filename("aux.txt", 150), "_aux.txt");
        assert_eq!(sanitize_filename("  my_folder. . ", 150), "my_folder");
        assert_eq!(sanitize_filename("", 150), "unnamed");
        // Non-ASCII / spaces preserved and safely truncated by Unicode scalar value
        assert_eq!(
            sanitize_filename("日本語 チャンネル 📚", 50),
            "日本語 チャンネル 📚"
        );
        assert_eq!(sanitize_filename("éééééé", 3), "ééé");
    }

    #[test]
    fn roundtrip_all_python_data_files() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("tgd_data");
        let project_root = tmp.path().join("PythonTools").join("tgd");
        fs::create_dir_all(&project_root).unwrap();
        let mgr = ConfigManager::with_paths(project_root, data_dir.clone()).unwrap();

        // 1. config.json (dummy data + extra unknown key preserved)
        let sample_cfg = r#"{
  "download_root": "../../downloads/Telegram",
  "last_namespace": "work",
  "auto_backup": true,
  "last_backup_date": "2026-12-27",
  "warned_backup_credentials": false,
  "checked_old_wrapper_import": true,
  "custom_future_field": 123
}"#;
        fs::write(&mgr.config_file, sample_cfg).unwrap();
        let mut cfg = mgr.get_config();
        assert_eq!(cfg.last_namespace, "work");
        assert_eq!(cfg.download_root, "../../downloads/Telegram");
        assert_eq!(
            cfg.extra.get("custom_future_field"),
            Some(&Value::from(123))
        );
        cfg.last_namespace = "personal".to_string();
        mgr.save_config(&cfg).unwrap();
        let reloaded = mgr.get_config();
        assert_eq!(reloaded.last_namespace, "personal");
        assert_eq!(
            reloaded.extra.get("custom_future_field"),
            Some(&Value::from(123))
        );

        // 2. favorites.json
        let sample_favs = r#"[
  {
    "id": 1001,
    "visible_name": "Sample Channel 📚",
    "username": "sample_ch",
    "type": "channel"
  }
]"#;
        fs::write(&mgr.favorites_file, sample_favs).unwrap();
        assert!(mgr.is_favorite(1001));
        let fav_chat = ChatInfo {
            id: 2002,
            chat_type: "group".to_string(),
            visible_name: "My Group".to_string(),
            username: "my_group".to_string(),
        };
        assert!(mgr.toggle_favorite(&fav_chat).unwrap());
        assert!(mgr.is_favorite(2002));
        assert!(!mgr.toggle_favorite(&fav_chat).unwrap());
        assert!(!mgr.is_favorite(2002));

        // 3. recents.json (keep top 20)
        for i in 0..25 {
            mgr.record_recent(&ChatInfo {
                id: i,
                chat_type: "channel".to_string(),
                visible_name: format!("Ch {i}"),
                username: String::new(),
            })
            .unwrap();
        }
        let recents = mgr.get_recents();
        assert_eq!(recents.len(), 20);
        assert_eq!(recents[0].id, 24);

        // 4. channel_history.json (including legacy "0" fallback + @username separation)
        let sample_hist = r#"{
  "0": {
    "mode": 2,
    "count": 50,
    "filter_type": "Video",
    "date_from": "",
    "date_to": "",
    "id_min": null,
    "id_max": null
  },
  "1001": {
    "mode": 1,
    "count": 15,
    "filter_type": "PDF-Docs",
    "date_from": "2026-01-01",
    "date_to": "2026-01-31",
    "id_min": 10,
    "id_max": 200
  }
}"#;
        fs::write(&mgr.history_file, sample_hist).unwrap();
        let h1 = mgr.get_channel_history(&ChatInfo {
            id: 1001,
            chat_type: "channel".to_string(),
            visible_name: "Sample".to_string(),
            username: String::new(),
        });
        assert_eq!(h1.count, 15);
        assert_eq!(h1.filter_type, "PDF-Docs");
        assert_eq!(h1.id_min, Some(10));
        // Uncached username falls back to legacy "0" if not yet stored separately
        let uncached_a = ChatInfo {
            id: 0,
            chat_type: "channel".to_string(),
            visible_name: "@alpha".to_string(),
            username: "alpha".to_string(),
        };
        assert_eq!(mgr.get_channel_history(&uncached_a).mode, 2);
        mgr.save_channel_history(
            &uncached_a,
            &ChannelHistoryEntry {
                mode: 3,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(mgr.get_channel_history(&uncached_a).mode, 3);
        let uncached_b = ChatInfo {
            id: 0,
            chat_type: "channel".to_string(),
            visible_name: "@beta".to_string(),
            username: "beta".to_string(),
        };
        assert_eq!(mgr.get_channel_history(&uncached_b).mode, 2);

        // 5. failed_downloads.json (legacy line-only + structured)
        let sample_failed = r#"[{"line": "legacy error line"}]"#;
        fs::write(&mgr.failed_file, sample_failed).unwrap();
        let loaded_fails = mgr.get_failed_downloads();
        assert_eq!(loaded_fails.len(), 1);
        assert_eq!(loaded_fails[0].line, "legacy error line");
        assert_eq!(loaded_fails[0].export_file, None);

        // Ensure no leftover .tmp files
        for entry in fs::read_dir(&data_dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.ends_with(".tmp"), "unexpected temp file: {name}");
        }
    }

    #[test]
    fn corrupt_json_renamed_to_bad() {
        let tmp = TempDir::new().unwrap();
        let mgr =
            ConfigManager::with_paths(tmp.path().to_path_buf(), tmp.path().to_path_buf()).unwrap();
        let corrupt = tmp.path().join("corrupt.json");
        fs::write(&corrupt, "{ invalid json ...").unwrap();
        let loaded: AppConfig = mgr.load_json_safe(&corrupt, AppConfig::default());
        assert_eq!(loaded, AppConfig::default());
        let bad_count = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("corrupt.json.bad_")
            })
            .count();
        assert_eq!(bad_count, 1);
    }

    #[test]
    fn list_namespaces_skips_dotfiles_locks_and_tmp() {
        let tmp = TempDir::new().unwrap();
        let storage = tmp.path().join("linux");
        fs::create_dir_all(&storage).unwrap();
        fs::write(storage.join("default"), b"db").unwrap();
        fs::write(storage.join("work"), b"db").unwrap();
        fs::write(storage.join(".DS_Store"), b"x").unwrap();
        fs::write(storage.join("default.lock"), b"x").unwrap();
        fs::write(storage.join("work.tmp"), b"x").unwrap();
        let mgr =
            ConfigManager::with_paths(tmp.path().to_path_buf(), tmp.path().join("d")).unwrap();
        assert_eq!(mgr.list_namespaces(&storage), vec!["default", "work"]);
    }

    #[test]
    fn download_root_relative_and_legacy() {
        let tmp = TempDir::new().unwrap();
        let project = tmp.path().join("PythonTools").join("tgd");
        let downloads = tmp.path().join("downloads").join("Telegram");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&downloads).unwrap();

        let resolved = resolve_download_root(Some("../../downloads/Telegram"), &project);
        assert_eq!(resolved, downloads);
        assert_eq!(
            format_download_root_for_config(&downloads, &project),
            "../../downloads/Telegram"
        );

        if !cfg!(windows) {
            let legacy = resolve_download_root(Some(r"D:\Downloads\Telegram"), &project);
            assert_eq!(legacy, downloads);
        }
    }

    #[test]
    fn detect_telegram_desktop_dir_priority() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(detect_telegram_desktop_dir(Some(tmp.path())), None);

        let snap = tmp
            .path()
            .join("snap/telegram-desktop/current/.local/share/TelegramDesktop");
        fs::create_dir_all(snap.join("tdata")).unwrap();
        assert_eq!(detect_telegram_desktop_dir(Some(tmp.path())), Some(snap));

        let flatpak = tmp
            .path()
            .join(".var/app/org.telegram.desktop/data/TelegramDesktop");
        fs::create_dir_all(flatpak.join("tdata")).unwrap();
        assert_eq!(detect_telegram_desktop_dir(Some(tmp.path())), Some(flatpak));

        let std_dir = tmp.path().join(".local/share/TelegramDesktop");
        fs::create_dir_all(std_dir.join("tdata")).unwrap();
        assert_eq!(detect_telegram_desktop_dir(Some(tmp.path())), Some(std_dir));
    }

    #[test]
    fn resolve_channel_and_search_with_fixture() {
        let fixture_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chat_ls.json");
        let content = fs::read_to_string(fixture_path).unwrap();
        let chats: Vec<ChatInfo> = serde_json::from_str(&content).unwrap();
        assert_eq!(chats.len(), 5);
        // Entry with missing visible_name & username parses cleanly
        assert_eq!(chats[4].id, 775152159);
        assert_eq!(chats[4].visible_name, "");

        assert_eq!(
            resolve_channel("https://t.me/c/1486549322/4046", &chats),
            ResolveResult::MessageLink("https://t.me/c/1486549322/4046".to_string())
        );
        assert_eq!(
            resolve_channel("t.me/somechannel/123", &chats),
            ResolveResult::MessageLink("https://t.me/somechannel/123".to_string())
        );
        match resolve_channel("1486549322", &chats) {
            ResolveResult::Chat(c) => assert_eq!(c.id, 1486549322),
            other => panic!("expected chat, got {other:?}"),
        }
        match resolve_channel("@testchannel", &chats) {
            ResolveResult::Chat(c) => assert_eq!(c.username, "testchannel"),
            other => panic!("expected chat, got {other:?}"),
        }

        let m1 = search_chats_in_list("sarda", &chats);
        assert_eq!(m1.len(), 1);
        assert_eq!(m1[0].visible_name, "CA PRASHANT SARDA");

        let m2 = search_chats_in_list("thehindu", &chats);
        assert_eq!(m2.len(), 1);
        assert_eq!(m2[0].username, "thehindu_newspapers_pdf");

        let m3 = search_chats_in_list("752824992", &chats);
        assert_eq!(m3.len(), 1);
        assert_eq!(m3[0].visible_name, "Shubham Kadam");
    }
}
