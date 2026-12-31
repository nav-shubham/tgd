use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{Local, NaiveDate, NaiveTime, TimeZone, Utc};

use crate::config::{
    format_io_error_with_fix, sanitize_filename, ConfigManager, FailedDownloadEntry,
};
use crate::tdl::{ChatInfo, DlArgsOptions, DownloadOutcome, ExportChatRequest, TdlClient};

pub const TYPE_ORDER: &[&str] = &["All", "Video", "Audio", "PDF-Docs", "Images", "Archives"];

const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "mov", "avi", "webm", "ts", "flv", "m4v"];
const AUDIO_EXTS: &[&str] = &["mp3", "m4a", "flac", "wav", "ogg", "aac", "opus"];
const DOC_EXTS: &[&str] = &[
    "pdf", "epub", "mobi", "doc", "docx", "ppt", "pptx", "xls", "xlsx", "txt",
];
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp", "svg"];
const ARCHIVE_EXTS: &[&str] = &["zip", "rar", "7z", "tar", "gz", "bz2", "xz"];

/// Normalize `--type` filter case-insensitively with friendly aliases (Bug #1 fix).
pub fn normalize_filter_type(input: &str) -> &'static str {
    match input.trim().to_ascii_lowercase().as_str() {
        "" | "all" => "All",
        "video" | "videos" | "vid" => "Video",
        "audio" | "music" | "sound" => "Audio",
        "pdf-docs" | "pdf" | "doc" | "docs" | "document" | "documents" => "PDF-Docs",
        "images" | "image" | "img" | "photo" | "photos" => "Images",
        "archives" | "archive" | "zip" => "Archives",
        _ => "All",
    }
}

pub fn extensions_for_type(filter_type: &str) -> Option<&'static [&'static str]> {
    match normalize_filter_type(filter_type) {
        "Video" => Some(VIDEO_EXTS),
        "Audio" => Some(AUDIO_EXTS),
        "PDF-Docs" => Some(DOC_EXTS),
        "Images" => Some(IMAGE_EXTS),
        "Archives" => Some(ARCHIVE_EXTS),
        _ => None,
    }
}

/// Parse selection expressions like `"1,3,5-9"` into a sorted set of 1-based indices.
#[allow(dead_code)]
pub fn parse_selection_string(sel_str: &str, max_item: usize) -> BTreeSet<usize> {
    let mut selected = BTreeSet::new();
    for part in sel_str.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = p.split_once('-') {
            if let (Ok(start), Ok(end)) = (
                start_s.trim().parse::<usize>(),
                end_s.trim().parse::<usize>(),
            ) {
                for i in start.min(end)..=start.max(end) {
                    if i >= 1 && i <= max_item {
                        selected.insert(i);
                    }
                }
            }
        } else if let Ok(val) = p.parse::<usize>() {
            if val >= 1 && val <= max_item {
                selected.insert(val);
            }
        }
    }
    selected
}

/// Build `tdl chat export -f` filter expression with strict `YYYY-MM-DD` validation (Bug #8 fix).
pub fn build_filter_expression(
    date_from: &str,
    date_to: &str,
    id_min: Option<i64>,
    id_max: Option<i64>,
) -> Result<String, String> {
    let mut conds: Vec<String> = Vec::new();
    if let Some(min) = id_min {
        conds.push(format!("ID >= {min}"));
    }
    if let Some(max) = id_max {
        conds.push(format!("ID <= {max}"));
    }
    if !date_from.trim().is_empty() {
        let date = NaiveDate::parse_from_str(date_from.trim(), "%Y-%m-%d")
            .map_err(|_| format!("Invalid 'date from': '{date_from}'. Use YYYY-MM-DD."))?;
        let dt = date.and_time(NaiveTime::MIN);
        let ts = Utc.from_utc_datetime(&dt).timestamp();
        conds.push(format!("Date >= {ts}"));
    }
    if !date_to.trim().is_empty() {
        let date = NaiveDate::parse_from_str(date_to.trim(), "%Y-%m-%d")
            .map_err(|_| format!("Invalid 'date to': '{date_to}'. Use YYYY-MM-DD."))?;
        let end_time = NaiveTime::from_hms_opt(23, 59, 59).unwrap_or(NaiveTime::MIN);
        let dt = date.and_time(end_time);
        let ts = Utc.from_utc_datetime(&dt).timestamp();
        conds.push(format!("Date <= {ts}"));
    }
    Ok(conds.join(" && "))
}

#[derive(Clone)]
pub struct DownloadFlow {
    pub tdl_client: TdlClient,
    pub config_manager: ConfigManager,
    pub dry_run: bool,
    pub takeout: bool,
}

impl DownloadFlow {
    pub fn new(
        tdl_client: TdlClient,
        config_manager: ConfigManager,
        dry_run: bool,
        takeout: bool,
    ) -> Self {
        Self {
            tdl_client,
            config_manager,
            dry_run,
            takeout,
        }
    }

    pub fn get_destination_folder(&self, chat: &ChatInfo) -> Result<PathBuf> {
        let root = self.config_manager.get_download_root();
        let fallback_name = format!("chat_{}", chat.id);
        let raw_name = if !chat.visible_name.is_empty() {
            chat.visible_name.as_str()
        } else if !chat.username.is_empty() {
            chat.username.as_str()
        } else {
            fallback_name.as_str()
        };
        let folder_name = sanitize_filename(raw_name, 150);
        let dest = root.join(folder_name);
        fs::create_dir_all(&dest).map_err(|e| {
            anyhow::anyhow!(format_io_error_with_fix(
                &format!("Failed to create destination folder '{}'", dest.display()),
                &e
            ))
        })?;
        Ok(dest)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute_channel_download(
        &self,
        chat: &ChatInfo,
        namespace: &str,
        dest_dir: &Path,
        count: u64,
        filter_type: &str,
        date_from: &str,
        date_to: &str,
        id_min: Option<i64>,
        id_max: Option<i64>,
        export_type: &str,
        interactive: bool,
    ) -> Result<()> {
        let filter_expr = match build_filter_expression(date_from, date_to, id_min, id_max) {
            Ok(expr) => expr,
            Err(msg) => {
                eprintln!("\n[Error] {msg}");
                if interactive {
                    pause_enter();
                }
                return Ok(());
            }
        };

        if export_type == "time" {
            println!("\n[1/2] Exporting all channel messages...");
        } else {
            println!("\n[1/2] Exporting channel messages (count={count})...");
        }

        let target = if chat.id != 0 {
            chat.id.to_string()
        } else if !chat.username.is_empty() {
            chat.username.clone()
        } else {
            chat.visible_name.clone()
        };

        let req = ExportChatRequest {
            chat: &target,
            export_type,
            count,
            raw: true,
            with_content: true,
            filter_expr: &filter_expr,
            namespace,
        };

        let (export_file, _messages) = match self.tdl_client.export_chat(&req) {
            Ok(res) => res,
            Err(err) => {
                eprintln!("\n[Error] {err}");
                if interactive {
                    pause_enter();
                }
                return Ok(());
            }
        };

        let include_exts = extensions_for_type(filter_type);
        let cmd_args = self.tdl_client.build_dl_args(&DlArgsOptions {
            export_file: Some(&export_file),
            url: None,
            dest_dir: Some(dest_dir),
            namespace,
            skip_same: true,
            resume: true,
            include_exts,
            exclude_exts: None,
            takeout: self.takeout,
            template: None,
        });

        print_equivalent_command(&self.tdl_client.format_command(&cmd_args));

        if self.dry_run {
            println!("[dry-run] Download simulated. Command not executed.");
            if interactive {
                pause_enter();
            }
            return Ok(());
        }

        println!("[2/2] Starting download to {}...", dest_dir.display());
        match self.tdl_client.run_download(&cmd_args, namespace, 3) {
            Ok(DownloadOutcome::Success) => {
                println!("\nDownload completed successfully.");
            }
            Ok(DownloadOutcome::Interrupted) => {
                println!("\nDownload paused by Ctrl+C (resume state saved by tdl).");
            }
            Ok(DownloadOutcome::Failed { reason, .. }) => {
                eprintln!("\n[Error] Download failed: {reason}");
                let entry = FailedDownloadEntry {
                    line: reason,
                    export_file: Some(export_file.to_string_lossy().into_owned()),
                    url: None,
                    dest_dir: Some(dest_dir.to_string_lossy().into_owned()),
                    namespace: Some(namespace.to_string()),
                    takeout: Some(self.takeout),
                };
                if let Err(e) = self.config_manager.save_failed_downloads(&[entry]) {
                    eprintln!("[Warning] Could not record failed download: {e}");
                } else {
                    println!("Failed download saved. You can retry it from the main menu.");
                }
            }
            Err(err) => {
                eprintln!("\n[Error] {err}");
                let entry = FailedDownloadEntry {
                    line: err.message,
                    export_file: Some(export_file.to_string_lossy().into_owned()),
                    url: None,
                    dest_dir: Some(dest_dir.to_string_lossy().into_owned()),
                    namespace: Some(namespace.to_string()),
                    takeout: Some(self.takeout),
                };
                let _ = self.config_manager.save_failed_downloads(&[entry]);
            }
        }

        if interactive {
            pause_enter();
        }
        Ok(())
    }

    pub fn execute_browse_download(
        &self,
        namespace: &str,
        dest_dir: &Path,
        original_export: &Path,
        selected_ids: &BTreeSet<i64>,
    ) -> Result<()> {
        let filtered_file = self
            .tdl_client
            .write_filtered_export(original_export, selected_ids)?;

        let cmd_args = self.tdl_client.build_dl_args(&DlArgsOptions {
            export_file: Some(&filtered_file),
            url: None,
            dest_dir: Some(dest_dir),
            namespace,
            skip_same: true,
            resume: true,
            include_exts: None,
            exclude_exts: None,
            takeout: self.takeout,
            template: None,
        });

        print_equivalent_command(&self.tdl_client.format_command(&cmd_args));

        if self.dry_run {
            println!("[dry-run] Download simulated. Command not executed.");
            pause_enter();
            return Ok(());
        }

        println!(
            "Downloading {} selected file(s) to {}...",
            selected_ids.len(),
            dest_dir.display()
        );
        match self.tdl_client.run_download(&cmd_args, namespace, 3) {
            Ok(DownloadOutcome::Success) => println!("\nDownload completed successfully."),
            Ok(DownloadOutcome::Interrupted) => {
                println!("\nDownload paused by Ctrl+C (resume state saved by tdl).")
            }
            Ok(DownloadOutcome::Failed { reason, .. }) => {
                eprintln!("\n[Error] Download failed: {reason}");
                let entry = FailedDownloadEntry {
                    line: reason,
                    export_file: Some(filtered_file.to_string_lossy().into_owned()),
                    url: None,
                    dest_dir: Some(dest_dir.to_string_lossy().into_owned()),
                    namespace: Some(namespace.to_string()),
                    takeout: Some(self.takeout),
                };
                let _ = self.config_manager.save_failed_downloads(&[entry]);
            }
            Err(err) => eprintln!("\n[Error] {err}"),
        }

        pause_enter();
        Ok(())
    }

    pub fn download_single_link(&self, link: &str, namespace: &str) -> Result<()> {
        let dest_dir = self.config_manager.get_download_root();
        fs::create_dir_all(&dest_dir).map_err(|e| {
            anyhow::anyhow!(format_io_error_with_fix(
                &format!("Failed to create download folder '{}'", dest_dir.display()),
                &e
            ))
        })?;

        let cmd_args = self.tdl_client.build_dl_args(&DlArgsOptions {
            export_file: None,
            url: Some(link),
            dest_dir: Some(&dest_dir),
            namespace,
            skip_same: true,
            resume: true,
            include_exts: None,
            exclude_exts: None,
            takeout: self.takeout,
            template: None,
        });

        println!("\n{}", "=".repeat(60));
        println!("Single link download: {link}");
        println!("Saving to: {}", dest_dir.display());
        println!("Equivalent tdl command:");
        println!("  {}", self.tdl_client.format_command(&cmd_args));
        println!("{}\n", "=".repeat(60));

        if self.dry_run {
            println!("[dry-run] Link download simulated.");
            return Ok(());
        }

        match self.tdl_client.run_download(&cmd_args, namespace, 3) {
            Ok(DownloadOutcome::Success) => println!("\nDone."),
            Ok(DownloadOutcome::Interrupted) => {
                println!("\nDownload paused by Ctrl+C (resume state saved by tdl).")
            }
            Ok(DownloadOutcome::Failed { reason, .. }) => {
                eprintln!("\n[Error] Download failed: {reason}");
                let entry = FailedDownloadEntry {
                    line: reason,
                    export_file: None,
                    url: Some(link.to_string()),
                    dest_dir: Some(dest_dir.to_string_lossy().into_owned()),
                    namespace: Some(namespace.to_string()),
                    takeout: Some(self.takeout),
                };
                let _ = self.config_manager.save_failed_downloads(&[entry]);
            }
            Err(err) => eprintln!("\n[Error] {err}"),
        }
        Ok(())
    }

    pub fn retry_failed_entry(
        &self,
        entry: &FailedDownloadEntry,
        fallback_ns: &str,
    ) -> Result<DownloadOutcome> {
        let ns = entry
            .namespace
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_ns);
        let dest = entry
            .dest_dir
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.config_manager.get_download_root());
        let export_path = entry
            .export_file
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_file());
        let url = entry.url.as_deref().filter(|s| !s.is_empty());
        let takeout = entry.takeout.unwrap_or(self.takeout);

        let cmd_args = self.tdl_client.build_dl_args(&DlArgsOptions {
            export_file: export_path.as_deref(),
            url,
            dest_dir: Some(&dest),
            namespace: ns,
            skip_same: true,
            resume: true,
            include_exts: None,
            exclude_exts: None,
            takeout,
            template: None,
        });

        print_equivalent_command(&self.tdl_client.format_command(&cmd_args));
        if self.dry_run {
            println!("[dry-run] Retry simulated.");
            return Ok(DownloadOutcome::Success);
        }
        self.tdl_client
            .run_download(&cmd_args, ns, 3)
            .map_err(|e| anyhow::anyhow!(e))
    }
}

pub fn print_equivalent_command(display_cmd: &str) {
    println!("\n{}", "=".repeat(60));
    println!("Equivalent tdl command:");
    println!("  {display_cmd}");
    println!("{}\n", "=".repeat(60));
}

pub fn pause_enter() {
    use std::io::{self, Write};
    print!("\nPress Enter to continue...");
    let _ = io::stdout().flush();
    let mut buf = String::new();
    let _ = io::stdin().read_line(&mut buf);
}

// --- Backup & Restore Manager ---

/// Extract namespace from backup filename stem, handling underscores inside namespace names (Bug #11 fix).
/// Example: `"backup_my_work_20261227_082329"` -> `"my_work"`.
pub fn extract_backup_namespace(stem: &str) -> String {
    let Some(rest) = stem.strip_prefix("backup_") else {
        return "default".to_string();
    };
    let parts: Vec<&str> = rest.split('_').collect();
    if parts.len() >= 3 {
        let maybe_date = parts[parts.len() - 2];
        let maybe_time = parts[parts.len() - 1];
        if maybe_date.len() == 8
            && maybe_date.chars().all(|c| c.is_ascii_digit())
            && maybe_time.len() == 6
            && maybe_time.chars().all(|c| c.is_ascii_digit())
        {
            return parts[..parts.len() - 2].join("_");
        }
    }
    if rest.is_empty() {
        "default".to_string()
    } else {
        rest.to_string()
    }
}

#[derive(Clone)]
pub struct BackupManager {
    pub tdl_client: TdlClient,
    pub config_manager: ConfigManager,
}

impl BackupManager {
    pub fn new(tdl_client: TdlClient, config_manager: ConfigManager) -> Self {
        Self {
            tdl_client,
            config_manager,
        }
    }

    pub fn auto_backup_if_needed(&self) {
        let cfg = self.config_manager.get_config();
        if !cfg.auto_backup {
            return;
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        if cfg.last_backup_date == today {
            return;
        }
        // Bug #11 fix: only mark today as backed up if backups succeeded or no session files exist.
        let (succeeded, attempted) = self.run_all_backups();
        if attempted == 0 || succeeded > 0 {
            let _ = self
                .config_manager
                .update_config(|c| c.last_backup_date = today);
        }
    }

    /// Back up every namespace that actually has a session file on disk.
    /// Returns `(succeeded_count, attempted_count)`.
    pub fn run_all_backups(&self) -> (usize, usize) {
        let namespaces = self
            .config_manager
            .list_namespaces(&self.tdl_client.storage_dir);
        let timestamp = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let mut succeeded = 0usize;
        let mut attempted = 0usize;

        for ns in namespaces {
            let session_file = self.tdl_client.storage_dir.join(&ns);
            if !session_file.is_file() {
                continue;
            }
            attempted += 1;
            let backup_file = self
                .config_manager
                .backups_dir
                .join(format!("backup_{ns}_{timestamp}.tdl"));
            match self.tdl_client.backup_namespace(&backup_file, &ns) {
                Ok(true) => {
                    succeeded += 1;
                    self.config_manager.log(
                        "INFO",
                        &format!(
                            "Auto-backup succeeded for '{ns}': {}",
                            backup_file.display()
                        ),
                    );
                    self.prune_old_backups(&ns, 3);
                }
                Ok(false) => {
                    self.config_manager.log(
                        "WARNING",
                        &format!("Backup archive was not created for namespace '{ns}'"),
                    );
                }
                Err(err) => {
                    self.config_manager.log(
                        "ERROR",
                        &format!("Failed to backup namespace '{ns}': {err}"),
                    );
                }
            }
        }
        (succeeded, attempted)
    }

    fn prune_old_backups(&self, namespace: &str, keep: usize) {
        let prefix = format!("backup_{namespace}_");
        let Ok(entries) = fs::read_dir(&self.config_manager.backups_dir) else {
            return;
        };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let name = p.file_name()?.to_string_lossy().into_owned();
                if name.starts_with(&prefix) && name.ends_with(".tdl") {
                    let mtime = fs::metadata(&p).ok()?.modified().ok()?;
                    Some((mtime, p))
                } else {
                    None
                }
            })
            .collect();
        files.sort_by_key(|(mtime, _)| *mtime);
        while files.len() > keep {
            let (_, old) = files.remove(0);
            let _ = fs::remove_file(old);
        }
    }

    pub fn list_available_backups(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.config_manager.backups_dir) else {
            return Vec::new();
        };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let ext = p.extension()?.to_str()?.to_ascii_lowercase();
                if ext == "tdl" || ext == "zip" {
                    let mtime = fs::metadata(&p)
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH);
                    Some((mtime, p))
                } else {
                    None
                }
            })
            .collect();
        files.sort_by(|(a, _), (b, _)| b.cmp(a));
        files.into_iter().map(|(_, p)| p).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_filter_type_case_insensitive() {
        assert_eq!(normalize_filter_type("video"), "Video");
        assert_eq!(normalize_filter_type("VIDEO"), "Video");
        assert_eq!(normalize_filter_type("pdf"), "PDF-Docs");
        assert_eq!(normalize_filter_type("docs"), "PDF-Docs");
        assert_eq!(normalize_filter_type("img"), "Images");
        assert_eq!(normalize_filter_type("zip"), "Archives");
        assert_eq!(normalize_filter_type("all"), "All");
        assert!(extensions_for_type("video").is_some());
        assert!(extensions_for_type("all").is_none());
    }

    #[test]
    fn parse_selection_string_cases() {
        assert_eq!(
            parse_selection_string("1, 3, 5", 10),
            BTreeSet::from([1, 3, 5])
        );
        assert_eq!(
            parse_selection_string("2-5", 10),
            BTreeSet::from([2, 3, 4, 5])
        );
        assert_eq!(
            parse_selection_string("1, 3, 5-8, 10", 10),
            BTreeSet::from([1, 3, 5, 6, 7, 8, 10])
        );
        assert_eq!(parse_selection_string("1, 15", 10), BTreeSet::from([1]));
        assert!(parse_selection_string("", 10).is_empty());
    }

    #[test]
    fn build_filter_expression_validates_dates() {
        let expr = build_filter_expression("", "", Some(100), Some(500)).unwrap();
        assert_eq!(expr, "ID >= 100 && ID <= 500");

        let expr_d = build_filter_expression("2026-01-01", "2026-01-02", None, None).unwrap();
        assert!(expr_d.contains("Date >= "));
        assert!(expr_d.contains("Date <= "));

        assert!(build_filter_expression("not-a-date", "", None, None).is_err());
    }

    #[test]
    fn extract_backup_namespace_handles_underscores() {
        assert_eq!(
            extract_backup_namespace("backup_default_20261227_082329"),
            "default"
        );
        assert_eq!(
            extract_backup_namespace("backup_my_work_acc_20261227_082329"),
            "my_work_acc"
        );
        assert_eq!(extract_backup_namespace("custom"), "default");
    }
}
