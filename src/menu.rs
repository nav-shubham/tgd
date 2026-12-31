use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Local};
use inquire::error::InquireError;
use inquire::{Confirm, MultiSelect, Password, PasswordDisplayMode, Select, Text};

use crate::config::{
    detect_telegram_desktop_dir, format_download_root_for_config, format_io_error_with_fix,
    is_on_shared_drive, resolve_channel, ChannelHistoryEntry, ConfigManager, ResolveResult,
};
use crate::download::{
    build_filter_expression, extract_backup_namespace, normalize_filter_type, pause_enter,
    BackupManager, DownloadFlow, TYPE_ORDER,
};
use crate::tdl::{
    ChatInfo, CtrlcState, DownloadOutcome, ExportChatRequest, ExportMessage, LoginMode, TdlClient,
};

enum HomeAction {
    Channel(ChatInfo),
    Search,
    ToggleFavorite,
    PasteLink,
    Refresh,
    Accounts,
    RetryFailed(usize),
    Settings,
    Help,
    Quit,
}

impl fmt::Display for HomeAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Channel(c) => write!(f, "{}", c.display_name()),
            Self::Search => write!(f, "[/] Search all channels (type to filter)"),
            Self::ToggleFavorite => write!(f, "[*] Toggle favorite"),
            Self::PasteLink => write!(f, "[p] Paste t.me link, @username, or chat ID"),
            Self::Refresh => write!(f, "[r] Refresh channel list from Telegram"),
            Self::Accounts => write!(f, "[a] Switch account / login"),
            Self::RetryFailed(n) => write!(f, "[f] Retry {n} failed download(s)"),
            Self::Settings => write!(f, "[s] Settings"),
            Self::Help => write!(f, "[?] Help"),
            Self::Quit => write!(f, "[q] Quit"),
        }
    }
}

struct HomeOption {
    label: String,
    action: HomeAction,
}

impl fmt::Display for HomeOption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.label)
    }
}

struct BrowseItem {
    index: usize,
    msg: ExportMessage,
}

impl fmt::Display for BrowseItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = if self.msg.file_name.is_empty() {
            "(No filename)"
        } else {
            &self.msg.file_name
        };
        write!(
            f,
            "#{:>3} | {:<36} | {:>9} | {:<16} | {:<8} | ID {}",
            self.index,
            truncate_chars(name, 36),
            self.msg.size_str(),
            self.msg.date_str(),
            self.msg.media_type,
            self.msg.id
        )
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

fn is_cancelled(err: &InquireError) -> bool {
    matches!(
        err,
        InquireError::OperationCanceled | InquireError::OperationInterrupted
    )
}

pub struct TerminalMenu {
    tdl_client: TdlClient,
    config_manager: ConfigManager,
    download_flow: DownloadFlow,
    backup_manager: BackupManager,
    ctrlc_state: Arc<CtrlcState>,
}

impl TerminalMenu {
    pub fn new(
        tdl_client: TdlClient,
        config_manager: ConfigManager,
        download_flow: DownloadFlow,
        backup_manager: BackupManager,
        ctrlc_state: Arc<CtrlcState>,
    ) -> Self {
        Self {
            tdl_client,
            config_manager,
            download_flow,
            backup_manager,
            ctrlc_state,
        }
    }

    pub fn run(&mut self) -> Result<()> {
        self.check_import_prompt();

        loop {
            if self.ctrlc_state.take_interrupted() {
                self.on_exit();
                return Ok(());
            }

            let namespace = self
                .config_manager
                .get_active_namespace(&self.tdl_client.storage_dir);
            let namespaces = self
                .config_manager
                .list_namespaces(&self.tdl_client.storage_dir);
            let home_channels = match self
                .config_manager
                .get_home_channels(&self.tdl_client, &namespace)
            {
                Ok(list) => list,
                Err(err) => {
                    eprintln!("\n[Error] {err}");
                    if let Some(cached) = self.config_manager.load_cached_chats(&namespace, true) {
                        println!("Showing cached channel list instead.");
                        let fav_ids: BTreeSet<i64> = self
                            .config_manager
                            .get_favorites()
                            .into_iter()
                            .map(|f| f.id)
                            .collect();
                        cached
                            .into_iter()
                            .take(9)
                            .map(|c| {
                                let is_fav = fav_ids.contains(&c.id);
                                (c, is_fav)
                            })
                            .collect()
                    } else {
                        Vec::new()
                    }
                }
            };
            let failed_count = self.config_manager.get_failed_downloads().len();

            let ns_display = if namespaces.len() == 1 {
                format!("Account: {namespace}")
            } else {
                format!("Account: {namespace} (switch: 'a')")
            };

            println!("\n{}", "=".repeat(64));
            println!(" tgd — Telegram Downloader Menu    [{ns_display}]");
            println!("{}", "=".repeat(64));
            if home_channels.is_empty() {
                println!("  (No channels cached yet. Choose 'r' to fetch channels from Telegram.)");
            }

            let mut options: Vec<HomeOption> = Vec::new();
            for (idx, (chat, is_fav)) in home_channels.iter().enumerate() {
                let star = if *is_fav { "★" } else { " " };
                options.push(HomeOption {
                    label: format!("{star} {}) {}", idx + 1, chat.display_name()),
                    action: HomeAction::Channel(chat.clone()),
                });
            }
            options.push(HomeOption {
                label: HomeAction::Search.to_string(),
                action: HomeAction::Search,
            });
            options.push(HomeOption {
                label: HomeAction::ToggleFavorite.to_string(),
                action: HomeAction::ToggleFavorite,
            });
            options.push(HomeOption {
                label: HomeAction::PasteLink.to_string(),
                action: HomeAction::PasteLink,
            });
            options.push(HomeOption {
                label: HomeAction::Refresh.to_string(),
                action: HomeAction::Refresh,
            });
            options.push(HomeOption {
                label: HomeAction::Accounts.to_string(),
                action: HomeAction::Accounts,
            });
            if failed_count > 0 {
                options.push(HomeOption {
                    label: HomeAction::RetryFailed(failed_count).to_string(),
                    action: HomeAction::RetryFailed(failed_count),
                });
            }
            options.push(HomeOption {
                label: HomeAction::Settings.to_string(),
                action: HomeAction::Settings,
            });
            options.push(HomeOption {
                label: HomeAction::Help.to_string(),
                action: HomeAction::Help,
            });
            options.push(HomeOption {
                label: HomeAction::Quit.to_string(),
                action: HomeAction::Quit,
            });

            let picked = Select::new("Select channel or action (type to filter):", options)
                .with_page_size(15)
                .prompt();

            let selection = match picked {
                Ok(opt) => opt,
                Err(err) if is_cancelled(&err) => {
                    println!("\nExiting tgd...");
                    self.on_exit();
                    return Ok(());
                }
                Err(err) => {
                    eprintln!("\n[Error] {err}");
                    continue;
                }
            };

            match selection.action {
                HomeAction::Channel(chat) => {
                    let _ = self.config_manager.record_recent(&chat);
                    if let Err(err) = self.run_channel_flow(&chat, &namespace) {
                        eprintln!("\n[Error] {err}");
                        pause_enter();
                    }
                }
                HomeAction::Search => self.handle_search(&namespace)?,
                HomeAction::ToggleFavorite => self.handle_favorite_toggle(&home_channels),
                HomeAction::PasteLink => self.handle_paste_link(&namespace)?,
                HomeAction::Refresh => {
                    println!("\nRefreshing channels for '{namespace}' from Telegram...");
                    match self
                        .config_manager
                        .get_chats(&self.tdl_client, &namespace, true)
                    {
                        Ok(chats) => println!("Refreshed {} channel(s)!", chats.len()),
                        Err(err) => eprintln!("\n[Error] {err}"),
                    }
                    pause_enter();
                }
                HomeAction::Accounts => self.switch_account_dialog(),
                HomeAction::RetryFailed(_) => self.retry_failed_dialog(&namespace),
                HomeAction::Settings => self.settings_menu(&namespace),
                HomeAction::Help => self.show_help(),
                HomeAction::Quit => {
                    self.on_exit();
                    return Ok(());
                }
            }
        }
    }

    fn handle_search(&mut self, namespace: &str) -> Result<()> {
        let chats = match self
            .config_manager
            .get_chats(&self.tdl_client, namespace, false)
        {
            Ok(c) => c,
            Err(err) => {
                eprintln!("\n[Error] {err}");
                pause_enter();
                return Ok(());
            }
        };
        if chats.is_empty() {
            println!("\nNo channels found. Refresh first with 'r'.");
            pause_enter();
            return Ok(());
        }

        let fav_ids: BTreeSet<i64> = self
            .config_manager
            .get_favorites()
            .into_iter()
            .map(|f| f.id)
            .collect();

        struct SearchChoice {
            label: String,
            chat: ChatInfo,
        }
        impl fmt::Display for SearchChoice {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.label)
            }
        }

        let choices: Vec<SearchChoice> = chats
            .into_iter()
            .map(|c| {
                let star = if fav_ids.contains(&c.id) {
                    "★ "
                } else {
                    "  "
                };
                let label = format!("{star}{}  [ID: {}]", c.display_name(), c.id);
                SearchChoice { label, chat: c }
            })
            .collect();

        match Select::new("Search channels (type to filter, Esc=back):", choices)
            .with_page_size(15)
            .prompt()
        {
            Ok(choice) => {
                let _ = self.config_manager.record_recent(&choice.chat);
                self.run_channel_flow(&choice.chat, namespace)?;
            }
            Err(err) if is_cancelled(&err) => {}
            Err(err) => eprintln!("\n[Error] {err}"),
        }
        Ok(())
    }

    fn handle_favorite_toggle(&self, home_channels: &[(ChatInfo, bool)]) {
        if home_channels.is_empty() {
            println!("\nNo home channels to toggle.");
            return;
        }
        struct FavChoice {
            label: String,
            chat: ChatInfo,
        }
        impl fmt::Display for FavChoice {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.label)
            }
        }
        let choices: Vec<FavChoice> = home_channels
            .iter()
            .enumerate()
            .map(|(idx, (c, is_fav))| {
                let star = if *is_fav { "★" } else { " " };
                FavChoice {
                    label: format!("{star} {}) {}", idx + 1, c.display_name()),
                    chat: c.clone(),
                }
            })
            .collect();

        if let Ok(picked) = Select::new("Toggle favorite (Esc=cancel):", choices).prompt() {
            match self.config_manager.toggle_favorite(&picked.chat) {
                Ok(true) => println!("★ '{}' added to favorites.", picked.chat.display_name()),
                Ok(false) => println!("'{}' removed from favorites.", picked.chat.display_name()),
                Err(err) => eprintln!("\n[Error] {err}"),
            }
        }
    }

    fn handle_paste_link(&mut self, namespace: &str) -> Result<()> {
        let input = match Text::new("Paste t.me link, @username, or chat ID (Esc=cancel):").prompt()
        {
            Ok(s) => s,
            Err(err) if is_cancelled(&err) => return Ok(()),
            Err(err) => {
                eprintln!("\n[Error] {err}");
                return Ok(());
            }
        };

        let chats = self
            .config_manager
            .load_cached_chats(namespace, true)
            .unwrap_or_default();
        match resolve_channel(&input, &chats) {
            ResolveResult::MessageLink(url) => {
                self.download_flow.download_single_link(&url, namespace)?;
                pause_enter();
            }
            ResolveResult::Chat(chat) => {
                let _ = self.config_manager.record_recent(&chat);
                self.run_channel_flow(&chat, namespace)?;
            }
            ResolveResult::None => {
                println!("Unresolvable link or channel.");
            }
        }
        Ok(())
    }

    pub fn run_channel_flow(&mut self, chat: &ChatInfo, namespace: &str) -> Result<()> {
        let mut history = self.config_manager.get_channel_history(chat);
        let dest_dir = self.download_flow.get_destination_folder(chat)?;

        loop {
            println!("\n{}", "=".repeat(60));
            println!(" Channel: {}", chat.display_name());
            println!(" Target Folder: {}", dest_dir.display());
            println!("{}", "=".repeat(60));

            let modes = vec![
                format!("1) Latest N files ({})", history.count),
                "2) Browse & pick".to_string(),
                "3) Everything".to_string(),
                "← Back".to_string(),
            ];
            let cursor = match history.mode {
                2 => 1,
                3 => 2,
                _ => 0,
            };

            let picked = match Select::new("Select action (Enter = last used):", modes)
                .with_starting_cursor(cursor)
                .prompt_skippable()
            {
                Ok(Some(v)) => v,
                Ok(None) => return Ok(()),
                Err(err) if is_cancelled(&err) => return Ok(()),
                Err(err) => {
                    eprintln!("\n[Error] {err}");
                    return Ok(());
                }
            };

            if picked.starts_with("←") {
                return Ok(());
            } else if picked.starts_with("1)") {
                history.mode = 1;
                let _ = self.config_manager.save_channel_history(chat, &history);
                self.handle_latest_flow(chat, namespace, &dest_dir, &mut history)?;
                return Ok(());
            } else if picked.starts_with("2)") {
                history.mode = 2;
                let _ = self.config_manager.save_channel_history(chat, &history);
                self.handle_browse_flow(chat, namespace, &dest_dir)?;
                return Ok(());
            } else if picked.starts_with("3)") {
                history.mode = 3;
                let _ = self.config_manager.save_channel_history(chat, &history);
                self.handle_everything_flow(chat, namespace, &dest_dir, &mut history)?;
                return Ok(());
            }
        }
    }

    fn handle_latest_flow(
        &self,
        chat: &ChatInfo,
        namespace: &str,
        dest_dir: &Path,
        history: &mut ChannelHistoryEntry,
    ) -> Result<()> {
        let folder_label = dest_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dest_dir.display().to_string());
        let chat_label = if !chat.visible_name.is_empty() {
            chat.visible_name.clone()
        } else {
            chat.display_name()
        };

        loop {
            let type_str = if history.filter_type != "All" {
                format!(" {}", history.filter_type.to_lowercase())
            } else {
                " files".to_string()
            };
            let msg = format!(
                "Download {}{type_str} from '{chat_label}' to '{folder_label}'?",
                history.count
            );
            let options = vec!["Go — download now", "Edit filters", "Back"];
            let choice = match Select::new(&msg, options).prompt() {
                Ok(c) => c,
                Err(err) if is_cancelled(&err) => return Ok(()),
                Err(err) => {
                    eprintln!("\n[Error] {err}");
                    return Ok(());
                }
            };

            match choice {
                "Go — download now" => {
                    self.download_flow.execute_channel_download(
                        chat,
                        namespace,
                        dest_dir,
                        history.count,
                        &history.filter_type,
                        &history.date_from,
                        &history.date_to,
                        history.id_min,
                        history.id_max,
                        "last",
                        true,
                    )?;
                    return Ok(());
                }
                "Edit filters" => {
                    self.edit_filters(history, false);
                    let _ = self.config_manager.save_channel_history(chat, history);
                }
                _ => return Ok(()),
            }
        }
    }

    fn handle_everything_flow(
        &self,
        chat: &ChatInfo,
        namespace: &str,
        dest_dir: &Path,
        history: &mut ChannelHistoryEntry,
    ) -> Result<()> {
        let folder_label = dest_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dest_dir.display().to_string());
        let chat_label = if !chat.visible_name.is_empty() {
            chat.visible_name.clone()
        } else {
            chat.display_name()
        };

        loop {
            let type_str = if history.filter_type != "All" {
                format!(" {}", history.filter_type.to_lowercase())
            } else {
                " files".to_string()
            };
            let msg = format!("Download ALL{type_str} from '{chat_label}' to '{folder_label}'?");
            let options = vec!["Go — download all", "Change file type", "Back"];
            let choice = match Select::new(&msg, options).prompt() {
                Ok(c) => c,
                Err(err) if is_cancelled(&err) => return Ok(()),
                Err(err) => {
                    eprintln!("\n[Error] {err}");
                    return Ok(());
                }
            };

            match choice {
                "Go — download all" => {
                    self.download_flow.execute_channel_download(
                        chat,
                        namespace,
                        dest_dir,
                        0,
                        &history.filter_type,
                        "",
                        "",
                        None,
                        None,
                        "time",
                        true,
                    )?;
                    return Ok(());
                }
                "Change file type" => {
                    self.edit_filters(history, true);
                    let _ = self.config_manager.save_channel_history(chat, history);
                }
                _ => return Ok(()),
            }
        }
    }

    fn edit_filters(&self, history: &mut ChannelHistoryEntry, type_only: bool) {
        let current_norm = normalize_filter_type(&history.filter_type);
        let cursor = TYPE_ORDER
            .iter()
            .position(|t| *t == current_norm)
            .unwrap_or(0);
        if let Ok(picked_type) = Select::new("File type filter:", TYPE_ORDER.to_vec())
            .with_starting_cursor(cursor)
            .prompt()
        {
            history.filter_type = picked_type.to_string();
        }
        if type_only {
            return;
        }

        let default_count = history.count.to_string();
        if let Ok(count_str) = Text::new("Number of files to download:")
            .with_default(&default_count)
            .prompt()
        {
            if let Ok(n) = count_str.trim().parse::<u64>() {
                if n > 0 {
                    history.count = n;
                }
            }
        }

        if let Ok(df) = Text::new("Date from (YYYY-MM-DD, '-' or 'clear' to clear):")
            .with_default(&history.date_from)
            .prompt()
        {
            let t = df.trim();
            if t == "-" || t.eq_ignore_ascii_case("clear") {
                history.date_from.clear();
            } else if t.is_empty() || build_filter_expression(t, "", None, None).is_ok() {
                history.date_from = t.to_string();
            } else {
                eprintln!("[Warning] Invalid date '{t}'. Keeping previous value.");
            }
        }

        if let Ok(dt) = Text::new("Date to (YYYY-MM-DD, '-' or 'clear' to clear):")
            .with_default(&history.date_to)
            .prompt()
        {
            let t = dt.trim();
            if t == "-" || t.eq_ignore_ascii_case("clear") {
                history.date_to.clear();
            } else if t.is_empty() || build_filter_expression("", t, None, None).is_ok() {
                history.date_to = t.to_string();
            } else {
                eprintln!("[Warning] Invalid date '{t}'. Keeping previous value.");
            }
        }

        let id_min_def = history.id_min.map(|v| v.to_string()).unwrap_or_default();
        if let Ok(s) = Text::new("Min Message ID ('-' or 'clear' to clear):")
            .with_default(&id_min_def)
            .prompt()
        {
            let t = s.trim();
            if t == "-" || t.eq_ignore_ascii_case("clear") || t.is_empty() {
                history.id_min = None;
            } else if let Ok(v) = t.parse::<i64>() {
                history.id_min = Some(v);
            }
        }

        let id_max_def = history.id_max.map(|v| v.to_string()).unwrap_or_default();
        if let Ok(s) = Text::new("Max Message ID ('-' or 'clear' to clear):")
            .with_default(&id_max_def)
            .prompt()
        {
            let t = s.trim();
            if t == "-" || t.eq_ignore_ascii_case("clear") || t.is_empty() {
                history.id_max = None;
            } else if let Ok(v) = t.parse::<i64>() {
                history.id_max = Some(v);
            }
        }

        println!("Filters updated!");
    }

    fn handle_browse_flow(&self, chat: &ChatInfo, namespace: &str, dest_dir: &Path) -> Result<()> {
        println!("\nFetching recent messages from {}...", chat.display_name());
        let target = if chat.id != 0 {
            chat.id.to_string()
        } else if !chat.username.is_empty() {
            chat.username.clone()
        } else {
            chat.visible_name.clone()
        };

        let req = ExportChatRequest {
            chat: &target,
            export_type: "last",
            count: 100,
            raw: true,
            with_content: true,
            filter_expr: "",
            namespace,
        };

        let (export_file, messages) = match self.tdl_client.export_chat(&req) {
            Ok(res) => res,
            Err(err) => {
                eprintln!("\n[Error] {err}");
                pause_enter();
                return Ok(());
            }
        };

        if messages.is_empty() {
            println!("\nNo downloadable messages found in this channel.");
            pause_enter();
            return Ok(());
        }

        let items: Vec<BrowseItem> = messages
            .into_iter()
            .enumerate()
            .map(|(idx, msg)| BrowseItem {
                index: idx + 1,
                msg,
            })
            .collect();

        let prompt_title = format!(
            "Browse & Pick: {} (Space=select, type to filter, Enter=download, Esc=back):",
            chat.display_name()
        );
        let picked = match MultiSelect::new(&prompt_title, items)
            .with_page_size(25)
            .prompt()
        {
            Ok(v) => v,
            Err(err) if is_cancelled(&err) => return Ok(()),
            Err(err) => {
                eprintln!("\n[Error] {err}");
                return Ok(());
            }
        };

        if picked.is_empty() {
            println!("No items selected.");
            return Ok(());
        }

        let selected_ids: BTreeSet<i64> = picked.into_iter().map(|i| i.msg.id).collect();
        self.download_flow
            .execute_browse_download(namespace, dest_dir, &export_file, &selected_ids)
    }

    fn switch_account_dialog(&self) {
        let namespaces = self
            .config_manager
            .list_namespaces(&self.tdl_client.storage_dir);
        let current = self
            .config_manager
            .get_active_namespace(&self.tdl_client.storage_dir);

        let mut options: Vec<String> = namespaces
            .iter()
            .map(|ns| {
                if ns == &current {
                    format!("{ns} (active)")
                } else {
                    ns.clone()
                }
            })
            .collect();
        options.push("Login to a new account".to_string());
        options.push("Back".to_string());

        let picked = match Select::new("Telegram Accounts (Namespaces):", options).prompt() {
            Ok(v) => v,
            Err(_) => return,
        };

        if picked == "Back" {
            return;
        }
        if picked == "Login to a new account" {
            let new_ns =
                match Text::new("New account namespace name (e.g. 'work' or 'second'):").prompt() {
                    Ok(s) if !s.trim().is_empty() => s.trim().to_string(),
                    _ => return,
                };
            let mode_choice = match Select::new(
                "Login mode:",
                vec![
                    "1) Desktop client (automatic session import)",
                    "2) Phone code (SMS / Telegram code)",
                    "3) QR code",
                ],
            )
            .prompt()
            {
                Ok(v) => v,
                Err(_) => return,
            };
            let mode = if mode_choice.starts_with("2)") {
                LoginMode::Code
            } else if mode_choice.starts_with("3)") {
                LoginMode::Qr
            } else {
                LoginMode::Desktop
            };
            let (desktop_path, passcode) = if mode == LoginMode::Desktop {
                let detected = detect_telegram_desktop_dir(None);
                if let Some(ref d) = detected {
                    println!("Detected Telegram Desktop data: {}", d.display());
                }
                let pass = Password::new("Desktop passcode (Enter if none):")
                    .with_display_mode(PasswordDisplayMode::Masked)
                    .without_confirmation()
                    .prompt()
                    .unwrap_or_default();
                let pass_opt = if pass.is_empty() { None } else { Some(pass) };
                (detected, pass_opt)
            } else {
                (None, None)
            };

            match self.tdl_client.run_login(
                &new_ns,
                mode,
                desktop_path.as_deref(),
                passcode.as_deref(),
            ) {
                Ok(true) => println!("Logged in and switched to namespace '{new_ns}'!"),
                Ok(false) => println!("Login did not complete."),
                Err(err) => eprintln!("\n[Error] {err}"),
            }
            pause_enter();
            return;
        }

        let selected = picked
            .strip_suffix(" (active)")
            .unwrap_or(&picked)
            .to_string();
        if let Err(err) = self.config_manager.set_active_namespace(&selected) {
            eprintln!("\n[Error] {err}");
        } else {
            println!("Switched active account to '{selected}'.");
        }
    }

    fn retry_failed_dialog(&self, namespace: &str) {
        let fails = self.config_manager.get_failed_downloads();
        if fails.is_empty() {
            println!("\nNo failed downloads recorded.");
            return;
        }

        println!("\n{} failed download entry/entries recorded.", fails.len());
        let choice = match Select::new(
            "Action:",
            vec!["Retry failed downloads now", "Clear failed list", "Back"],
        )
        .prompt()
        {
            Ok(v) => v,
            Err(_) => return,
        };

        match choice {
            "Retry failed downloads now" => {
                // Retry the latest structured entry if present; otherwise fall back to `tdl dl --continue`.
                let latest = fails
                    .iter()
                    .rev()
                    .find(|e| e.export_file.is_some() || e.url.is_some())
                    .or_else(|| fails.last());
                if let Some(entry) = latest {
                    match self.download_flow.retry_failed_entry(entry, namespace) {
                        Ok(DownloadOutcome::Success) => {
                            let _ = self.config_manager.clear_failed_downloads();
                            println!("Retry completed successfully!");
                        }
                        Ok(DownloadOutcome::Interrupted) => {
                            println!("Retry paused by Ctrl+C (resume state saved).");
                        }
                        Ok(DownloadOutcome::Failed { reason, .. }) => {
                            eprintln!("\n[Error] Retry failed: {reason}");
                        }
                        Err(err) => eprintln!("\n[Error] {err}"),
                    }
                }
                pause_enter();
            }
            "Clear failed list" => {
                if let Err(err) = self.config_manager.clear_failed_downloads() {
                    eprintln!("\n[Error] {err}");
                } else {
                    println!("Failed downloads list cleared.");
                }
            }
            _ => {}
        }
    }

    fn settings_menu(&self, _namespace: &str) {
        loop {
            let cfg = self.config_manager.get_config();
            let options = vec![
                format!("1) Download Root Folder: {}", cfg.download_root),
                "2) Run Diagnostics (`tgd --doctor`)".to_string(),
                "3) Backup Now (all accounts)".to_string(),
                "4) Restore After PC Format".to_string(),
                "5) Import Favorites from Old tdl Wrapper".to_string(),
                "Back".to_string(),
            ];

            let picked = match Select::new("Settings:", options).prompt() {
                Ok(v) => v,
                Err(_) => return,
            };

            if picked == "Back" {
                return;
            } else if picked.starts_with("1)") {
                let current_resolved = self.config_manager.get_download_root();
                let current_str = current_resolved.display().to_string();
                if let Ok(new_root) = Text::new("New download folder path:")
                    .with_default(&current_str)
                    .prompt()
                {
                    let trimmed = new_root.trim();
                    if !trimmed.is_empty() {
                        let p = PathBuf::from(trimmed);
                        if let Err(e) = fs::create_dir_all(&p) {
                            eprintln!(
                                "\n[Error] {}",
                                format_io_error_with_fix("Failed to create folder", &e)
                            );
                        } else {
                            let stored = format_download_root_for_config(
                                &p,
                                &self.config_manager.project_root,
                            );
                            if let Err(err) = self
                                .config_manager
                                .update_config(|c| c.download_root = stored.clone())
                            {
                                eprintln!("\n[Error] {err}");
                            } else {
                                println!("Download folder updated (stored as: {stored}).");
                            }
                        }
                    }
                }
            } else if picked.starts_with("2)") {
                run_doctor(&self.tdl_client, &self.config_manager);
                pause_enter();
            } else if picked.starts_with("3)") {
                println!("\nBacking up all accounts...");
                let (ok, total) = self.backup_manager.run_all_backups();
                println!(
                    "Done! {ok}/{total} backup(s) stored in {}",
                    self.config_manager.backups_dir.display()
                );
                pause_enter();
            } else if picked.starts_with("4)") {
                self.restore_after_format();
            } else if picked.starts_with("5)") {
                self.import_old_wrapper_favorites();
            }
        }
    }

    fn restore_after_format(&self) {
        let cfg = self.config_manager.get_config();
        if !cfg.warned_backup_credentials {
            println!("\n{}", "!".repeat(60));
            println!(" SECURITY NOTICE:");
            println!(" Backup archives contain your active Telegram login sessions.");
            println!(
                " Keep '{}' secure and private.",
                self.config_manager.backups_dir.display()
            );
            println!("{}", "!".repeat(60));
            let _ = self
                .config_manager
                .update_config(|c| c.warned_backup_credentials = true);
        }

        let backups = self.backup_manager.list_available_backups();
        if backups.is_empty() {
            println!(
                "\nNo backup files found in {}",
                self.config_manager.backups_dir.display()
            );
            pause_enter();
            return;
        }

        struct BackupOption {
            label: String,
            path: PathBuf,
        }
        impl fmt::Display for BackupOption {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.label)
            }
        }

        let opts: Vec<BackupOption> = backups
            .into_iter()
            .map(|p| {
                let meta = fs::metadata(&p).ok();
                let size_kb = meta
                    .as_ref()
                    .map(|m| m.len() as f64 / 1024.0)
                    .unwrap_or(0.0);
                let mtime_str = meta
                    .and_then(|m| m.modified().ok())
                    .map(|t| {
                        DateTime::<Local>::from(t)
                            .format("%Y-%m-%d %H:%M")
                            .to_string()
                    })
                    .unwrap_or_else(|| "-".to_string());
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                BackupOption {
                    label: format!("{name} ({size_kb:.1} KB) - {mtime_str}"),
                    path: p,
                }
            })
            .collect();

        let selected = match Select::new("Select backup to restore (Esc=cancel):", opts).prompt() {
            Ok(v) => v.path,
            Err(_) => return,
        };

        let stem = selected
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let default_ns = extract_backup_namespace(&stem);
        let ns = Text::new("Restore into namespace:")
            .with_default(&default_ns)
            .prompt()
            .unwrap_or(default_ns);
        let ns = if ns.trim().is_empty() {
            "default".to_string()
        } else {
            ns.trim().to_string()
        };

        println!(
            "\nRestoring {} into namespace '{ns}'...",
            selected.display()
        );
        match self.tdl_client.recover_namespace(&selected, &ns) {
            Ok(()) => {
                println!("Successfully recovered namespace '{ns}'!");
                let cache_file = self.config_manager.cache_file_for(&ns);
                if cache_file.exists() {
                    let _ = fs::remove_file(cache_file);
                }
            }
            Err(err) => eprintln!("\n[Error] Recovery failed: {err}"),
        }
        pause_enter();
    }

    fn check_import_prompt(&self) {
        let cfg = self.config_manager.get_config();
        if cfg.checked_old_wrapper_import {
            return;
        }
        let _ = self
            .config_manager
            .update_config(|c| c.checked_old_wrapper_import = true);

        let old_favs = self.config_manager.check_old_wrapper_favorites();
        if old_favs.is_empty() {
            return;
        }
        let old_dir = self.config_manager.old_wrapper_dir();
        println!(
            "\nFound saved channels from earlier tdl wrapper in {}.",
            old_dir.display()
        );
        let prompt = format!("Import {} favorite channel(s) into tgd?", old_favs.len());
        if Confirm::new(&prompt)
            .with_default(true)
            .prompt()
            .unwrap_or(false)
        {
            for c in &old_favs {
                if !self.config_manager.is_favorite(c.id) {
                    let _ = self.config_manager.toggle_favorite(c);
                }
            }
            println!("Favorites imported successfully!");
        }
    }

    fn import_old_wrapper_favorites(&self) {
        let old_favs = self.config_manager.check_old_wrapper_favorites();
        if old_favs.is_empty() {
            println!(
                "\nNo saved channels found in {}.",
                self.config_manager.old_wrapper_dir().display()
            );
            pause_enter();
            return;
        }
        let prompt = format!(
            "Found {} saved channel(s). Import into tgd favorites?",
            old_favs.len()
        );
        if Confirm::new(&prompt)
            .with_default(true)
            .prompt()
            .unwrap_or(false)
        {
            for c in &old_favs {
                if !self.config_manager.is_favorite(c.id) {
                    let _ = self.config_manager.toggle_favorite(c);
                }
            }
            println!("Import completed!");
        }
        pause_enter();
    }

    fn show_help(&self) {
        println!("\n{}", "=".repeat(58));
        println!(" tgd Keyboard & Navigation Guide");
        println!("{}", "=".repeat(58));
        println!("  Type anywhere : Filter channels/actions live");
        println!("  Up/Down       : Navigate menu");
        println!("  Enter         : Accept highlighted/default action");
        println!("  Space         : Toggle items in Browse & Pick");
        println!("  Esc           : Back / Cancel");
        println!("  Ctrl+C        : Pause download (tdl saves resume state)");
        println!("{}", "-".repeat(58));
        println!(" Repeat Download:");
        println!("  Pick channel -> Enter -> Enter (3 keypresses)");
        println!(" Links & IDs:");
        println!("  Use 'p' or pass `tgd https://t.me/.../...` directly.");
        println!("  Use `tgd -c <channel> --latest 20 --type video`.");
        println!("{}", "=".repeat(58));
        pause_enter();
    }

    fn on_exit(&self) {
        self.backup_manager.auto_backup_if_needed();
    }
}

/// Run system diagnostics and display status table with inline fixes.
pub fn run_doctor(tdl_client: &TdlClient, config_manager: &ConfigManager) -> bool {
    let mut rows: Vec<(&str, &str, String, &str)> = Vec::new();
    let mut all_passed = true;

    // 1. tdl CLI binary (single `tdl version` call — Bug #16 fix)
    match tdl_client.get_version() {
        Ok(version) => {
            rows.push((
                "tdl CLI binary",
                "OK",
                format!("{} (v{version})", tdl_client.tdl_bin.display()),
                "",
            ));
        }
        Err(_) => {
            all_passed = false;
            rows.push((
                "tdl CLI binary",
                "FAIL",
                "tdl not found or not executable".to_string(),
                "Install tdl from github.com/iyear/tdl and add to PATH",
            ));
        }
    }

    // 2. Storage Directory & Namespaces
    let storage_dir = &tdl_client.storage_dir;
    let namespaces = config_manager.list_namespaces(storage_dir);
    if storage_dir.is_dir() {
        rows.push((
            "tdl Storage",
            "OK",
            format!(
                "{} ({} ns: {})",
                storage_dir.display(),
                namespaces.len(),
                namespaces.join(", ")
            ),
            "",
        ));
    } else {
        rows.push((
            "tdl Storage",
            "WARN",
            format!("Not initialized yet ({})", storage_dir.display()),
            "Open Accounts menu ('a') to log in",
        ));
    }

    // 3. Primary Data Folder (on shared drive)
    let data_dir = &config_manager.data_dir;
    if data_dir.is_dir() && is_on_shared_drive(data_dir, &config_manager.drive_root) {
        rows.push(("tgd Data Folder", "OK", data_dir.display().to_string(), ""));
    } else if data_dir.is_dir() {
        rows.push((
            "tgd Data Folder",
            "WARN",
            format!("{} (Not on shared drive)", data_dir.display()),
            "Configured outside the shared drive",
        ));
    } else {
        all_passed = false;
        rows.push((
            "tgd Data Folder",
            "FAIL",
            format!("{} missing", data_dir.display()),
            "Ensure the shared drive is mounted and accessible",
        ));
    }

    // 3b. Download Root
    let cfg = config_manager.get_config();
    let resolved_dl_root = config_manager.get_download_root();
    if resolved_dl_root.is_dir()
        && is_on_shared_drive(&resolved_dl_root, &config_manager.drive_root)
    {
        rows.push((
            "Download Root",
            "OK",
            format!("{} ({})", resolved_dl_root.display(), cfg.download_root),
            "",
        ));
    } else if is_on_shared_drive(&resolved_dl_root, &config_manager.drive_root) {
        rows.push((
            "Download Root",
            "PENDING",
            format!("{} ({})", resolved_dl_root.display(), cfg.download_root),
            "Will be created on first download",
        ));
    } else {
        rows.push((
            "Download Root",
            "WARN",
            format!("{} (Not on shared drive)", resolved_dl_root.display()),
            "Move download_root to a path on the shared drive",
        ));
    }

    // 4. Channel Cache
    let active_ns = config_manager.get_active_namespace(storage_dir);
    let cache_file = config_manager.cache_file_for(&active_ns);
    if cache_file.is_file() {
        let size_kb = fs::metadata(&cache_file)
            .map(|m| m.len() as f64 / 1024.0)
            .unwrap_or(0.0);
        let name = cache_file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        rows.push((
            "Channel Cache",
            "OK",
            format!("{name} ({size_kb:.1} KB)"),
            "",
        ));
    } else {
        rows.push((
            "Channel Cache",
            "PENDING",
            format!("No cache yet for '{active_ns}'"),
            "Choose 'r' in tgd to fetch and cache channels",
        ));
    }

    // 5. Backups
    let backups =
        BackupManager::new(tdl_client.clone(), config_manager.clone()).list_available_backups();
    if !backups.is_empty() {
        rows.push((
            "tdl Backups",
            "OK",
            format!(
                "{} backup(s) found in {}",
                backups.len(),
                config_manager
                    .backups_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "backups".to_string())
            ),
            "",
        ));
    } else {
        rows.push((
            "tdl Backups",
            "NONE",
            "No backup archives created yet".to_string(),
            "Auto-runs daily on exit",
        ));
    }

    println!("\ntgd System Doctor Diagnostics");
    println!("{}", "-".repeat(90));
    println!(
        "{:<18} {:<8} {:<40} Fix / Action",
        "Component", "Status", "Details"
    );
    println!("{}", "-".repeat(90));
    for (comp, status, details, fix) in rows {
        println!("{comp:<18} {status:<8} {details:<40} {fix}");
    }
    println!("{}", "-".repeat(90));

    if all_passed {
        println!("All core components are healthy.\n");
    } else {
        println!("Some components require attention. See fixes above.\n");
    }
    all_passed
}

#[allow(dead_code)]
fn _keep_path_import_clean(_p: &Path) {}
