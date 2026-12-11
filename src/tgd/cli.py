"""Command Line Interface for tgd."""

from __future__ import annotations

import argparse
from pathlib import Path
import sys

from tgd.accounts import AccountManager
from tgd.backup_manager import BackupManager
from tgd.channel_manager import ChannelManager
from tgd.config import ConfigManager
from tgd.doctor import run_doctor
from tgd.download_flow import DownloadFlow
from tgd.tdl_client import TdlClient, TdlError
from tgd.ui import TerminalMenu


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="tgd",
        description="tgd — simple, robust terminal wrapper around tdl CLI.",
    )
    parser.add_argument(
        "link",
        nargs="?",
        help="Direct Telegram message link or channel username/link to download.",
    )
    parser.add_argument(
        "--doctor",
        action="store_true",
        help="Run system diagnostics and verify tdl installation, cache, and paths.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Simulate downloads and display the generated tdl command without running it.",
    )
    parser.add_argument(
        "-c", "--channel",
        help="Channel ID, username, or name for direct CLI download.",
    )
    parser.add_argument(
        "--latest",
        type=int,
        default=None,
        help="Number of latest files to download in direct CLI mode.",
    )
    parser.add_argument(
        "--type",
        dest="file_type",
        default="All",
        help="Filter file type: All, Video, Audio, PDF-Docs, Images, Archives.",
    )
    parser.add_argument(
        "--dir",
        dest="dest_dir",
        help="Custom destination directory for download.",
    )
    parser.add_argument(
        "-n", "--ns",
        dest="namespace",
        default=None,
        help="Telegram account namespace (default: auto-detected or active).",
    )
    parser.add_argument(
        "--takeout",
        action="store_true",
        help="Use a Telegram takeout session for downloads (helps bypass CDN DC redirects).",
    )
    return parser.parse_args()


def main() -> None:
    args = parse_args()

    config_manager = ConfigManager()
    tdl_client = TdlClient(config_manager=config_manager)
    account_manager = AccountManager(tdl_client=tdl_client, config_manager=config_manager)
    channel_manager = ChannelManager(tdl_client=tdl_client, config_manager=config_manager)
    download_flow = DownloadFlow(
        tdl_client=tdl_client,
        config_manager=config_manager,
        dry_run=args.dry_run,
        takeout=args.takeout,
    )
    backup_manager = BackupManager(
        tdl_client=tdl_client,
        account_manager=account_manager,
        config_manager=config_manager,
    )

    # 1. Doctor command
    if args.doctor:
        ok = run_doctor(tdl_client, account_manager, config_manager)
        sys.exit(0 if ok else 1)

    namespace = args.namespace or account_manager.get_active_namespace()

    # 2. Direct CLI channel download mode: tgd -c <channel> --latest 20 --type video
    if args.channel:
        chat, msg_url = channel_manager.resolve_channel(args.channel, namespace=namespace)
        if not chat:
            print(f"[Error] Could not resolve channel '{args.channel}'.")
            sys.exit(1)

        dest_dir = Path(args.dest_dir) if args.dest_dir else download_flow.get_destination_folder(chat)
        count = args.latest if args.latest is not None else 20
        file_type = args.file_type or "All"

        print(f"Downloading latest {count} {file_type} files from '{chat.display_name}' to '{dest_dir}'...")
        download_flow._execute_channel_download(
            chat=chat,
            namespace=namespace,
            dest_dir=dest_dir,
            count=count,
            filter_type=file_type,
            date_from="",
            date_to="",
            id_min=None,
            id_max=None,
            interactive=False,
        )
        return

    # 3. Direct link argument: tgd <link>
    if args.link:
        chat, msg_url = channel_manager.resolve_channel(args.link, namespace=namespace)
        if msg_url:
            download_flow.download_single_link(msg_url, namespace=namespace)
            return
        elif chat:
            download_flow.run_channel_flow(chat, namespace=namespace)
            return
        else:
            print(f"[Error] Could not resolve link or channel '{args.link}'.")
            sys.exit(1)

    # 4. Standard interactive terminal menu
    menu = TerminalMenu(
        tdl_client=tdl_client,
        account_manager=account_manager,
        channel_manager=channel_manager,
        download_flow=download_flow,
        backup_manager=backup_manager,
        config_manager=config_manager,
    )
    menu.run()


if __name__ == "__main__":
    main()
