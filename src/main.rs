#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod cli;
mod config;
mod download;
mod menu;
mod tdl;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

use crate::cli::Cli;
use crate::config::{resolve_channel, ConfigManager, ResolveResult};
use crate::download::{BackupManager, DownloadFlow};
use crate::menu::{run_doctor, TerminalMenu};
use crate::tdl::{install_ctrlc_handler, CtrlcState, TdlClient};

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("\n[Error] {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> anyhow::Result<ExitCode> {
    let args = Cli::parse();
    let ctrlc_state = CtrlcState::new();
    if let Err(err) = install_ctrlc_handler(ctrlc_state.clone()) {
        eprintln!("[Warning] Could not install Ctrl+C handler: {err}");
    }

    let config_manager = ConfigManager::new()?;
    let tdl_client = TdlClient::new(config_manager.clone(), ctrlc_state.clone());
    let download_flow = DownloadFlow::new(
        tdl_client.clone(),
        config_manager.clone(),
        args.dry_run,
        args.takeout,
    );
    let backup_manager = BackupManager::new(tdl_client.clone(), config_manager.clone());

    // 1. Diagnostics mode
    if args.doctor {
        let ok = run_doctor(&tdl_client, &config_manager);
        return Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }

    let namespace = args
        .namespace
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| config_manager.get_active_namespace(&tdl_client.storage_dir));

    // 2. Direct CLI channel download mode: tgd -c <channel> --latest 20 --type video
    if let Some(channel_input) = args.channel.as_deref() {
        let chats = config_manager
            .get_chats(&tdl_client, &namespace, false)
            .unwrap_or_default();
        let chat = match resolve_channel(channel_input, &chats) {
            ResolveResult::Chat(c) => c,
            ResolveResult::MessageLink(_) | ResolveResult::None => {
                eprintln!("[Error] Could not resolve channel '{channel_input}'.");
                return Ok(ExitCode::FAILURE);
            }
        };

        let dest_dir: PathBuf = match args.dest_dir.as_ref() {
            Some(dir) => dir.clone(),
            None => download_flow.get_destination_folder(&chat)?,
        };
        let count = args.latest.unwrap_or(20);
        let file_type = &args.file_type;

        println!(
            "Downloading latest {count} {file_type} files from '{}' to '{}'...",
            chat.display_name(),
            dest_dir.display()
        );
        download_flow.execute_channel_download(
            &chat, &namespace, &dest_dir, count, file_type, "", "", None, None, "last", false,
        )?;
        return Ok(ExitCode::SUCCESS);
    }

    // 3. Direct link or channel argument: tgd <link>
    if let Some(link_input) = args.link.as_deref() {
        let chats = config_manager
            .get_chats(&tdl_client, &namespace, false)
            .unwrap_or_default();
        match resolve_channel(link_input, &chats) {
            ResolveResult::MessageLink(url) => {
                download_flow.download_single_link(&url, &namespace)?;
                return Ok(ExitCode::SUCCESS);
            }
            ResolveResult::Chat(chat) => {
                let mut menu = TerminalMenu::new(
                    tdl_client,
                    config_manager,
                    download_flow,
                    backup_manager,
                    ctrlc_state,
                );
                menu.run_channel_flow(&chat, &namespace)?;
                return Ok(ExitCode::SUCCESS);
            }
            ResolveResult::None => {
                eprintln!("[Error] Could not resolve link or channel '{link_input}'.");
                return Ok(ExitCode::FAILURE);
            }
        }
    }

    // 4. Interactive terminal menu
    let mut menu = TerminalMenu::new(
        tdl_client,
        config_manager,
        download_flow,
        backup_manager,
        ctrlc_state,
    );
    menu.run()?;
    Ok(ExitCode::SUCCESS)
}
