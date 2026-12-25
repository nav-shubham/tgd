"""Terminal menu interface and user interaction loops."""

from __future__ import annotations

from pathlib import Path
import sys
import time
from typing import Any

from rich.console import Console

from tgd.accounts import AccountManager
from tgd.backup_manager import BackupManager
from tgd.channel_manager import ChannelManager
from tgd.config import ConfigManager, format_download_root_for_config
from tgd.doctor import run_doctor
from tgd.download_flow import DownloadFlow
from tgd.tdl_client import ChatInfo, TdlClient, TdlError

console = Console()


class TerminalMenu:
    """Plain-text interactive terminal menu for tgd."""

    def __init__(
        self,
        tdl_client: TdlClient,
        account_manager: AccountManager,
        channel_manager: ChannelManager,
        download_flow: DownloadFlow,
        backup_manager: BackupManager,
        config_manager: ConfigManager,
    ) -> None:
        self.tdl_client = tdl_client
        self.account_manager = account_manager
        self.channel_manager = channel_manager
        self.download_flow = download_flow
        self.backup_manager = backup_manager
        self.config_manager = config_manager

    def run(self) -> None:
        """Main interaction loop."""
        # Check old wrapper import once on startup
        self._check_import_prompt()

        while True:
            try:
                namespace = self.account_manager.get_active_namespace()
                home_channels = self.channel_manager.get_home_channels(namespace)
                failed_items = self.config_manager.get_failed_downloads()

                self._print_home_screen(namespace, home_channels, len(failed_items))

                cmd = input("\nEnter choice or channel [1-9, /, *, r, a, s, ?, q]: ").strip()

                if not cmd:
                    continue

                cmd_l = cmd.lower()

                if cmd_l == "q":
                    self._on_exit()
                    sys.exit(0)

                elif cmd_l == "?":
                    self._show_help()

                elif cmd_l == "r":
                    print(f"\nRefreshing channels for '{namespace}' from Telegram...")
                    try:
                        self.channel_manager.get_chats(namespace, force_refresh=True)
                        print("Channels refreshed successfully!")
                    except TdlError as e:
                        print(f"\n[Error] {e}")
                    input("\nPress Enter to continue...")

                elif cmd_l == "a":
                    self._switch_account_dialog()

                elif cmd_l == "s":
                    self._settings_menu()

                elif cmd_l in {"failed", "retry"}:
                    self._retry_failed_dialog(namespace)

                elif cmd.startswith("*"):
                    self._handle_favorite_toggle(cmd, home_channels)

                elif cmd.startswith("/"):
                    query = cmd[1:].strip()
                    self._handle_search(query, namespace)

                elif cmd.isdigit() and 1 <= int(cmd) <= len(home_channels):
                    # Direct channel pick from home screen (1-9)
                    selected_chat, _ = home_channels[int(cmd) - 1]
                    self.channel_manager.record_recent(selected_chat)
                    self.download_flow.run_channel_flow(selected_chat, namespace=namespace)

                else:
                    # Check if user entered a link or channel name/id directly
                    chat, msg_url = self.channel_manager.resolve_channel(cmd, namespace=namespace)
                    if msg_url:
                        # Single message link pasted on home screen -> download immediately!
                        self.download_flow.download_single_link(msg_url, namespace=namespace)
                        input("\nPress Enter to return...")
                    elif chat:
                        self.channel_manager.record_recent(chat)
                        self.download_flow.run_channel_flow(chat, namespace=namespace)
                    else:
                        print("Unknown command or unresolvable channel.")
                        time.sleep(1)

            except KeyboardInterrupt:
                print("\nExiting tgd...")
                self._on_exit()
                sys.exit(0)
            except Exception as e:
                print(f"\n[Error] {e}")
                input("\nPress Enter to continue...")

    def _print_home_screen(
        self,
        namespace: str,
        home_channels: list[tuple[ChatInfo, bool]],
        failed_count: int,
    ) -> None:
        """Display clean, plain-text home screen."""
        namespaces = self.account_manager.list_namespaces()
        ns_display = f"Account: {namespace}" if len(namespaces) == 1 else f"Account: {namespace} (switch: 'a')"

        print("\n" + "=" * 60)
        print(f" tgd — Telegram Downloader Menu    [{ns_display}]")
        print("=" * 60)

        if not home_channels:
            print("  (No channels cached yet. Press 'r' to fetch channels from Telegram)")
        else:
            for idx, (chat, is_fav) in enumerate(home_channels, start=1):
                star = "★ " if is_fav else "  "
                print(f"  {star}{idx}) {chat.display_name}")

        print("-" * 60)
        extra_opts = []
        if failed_count > 0:
            extra_opts.append(f"failed: Retry {failed_count} failed items")
        extra_str = f" | {', '.join(extra_opts)}" if extra_opts else ""

        print(f" [/] Search | [* <#>] Fav | [r] Refresh | [s] Settings | [?] Help{extra_str}")
        print(" Paste a t.me link, @username, or chat ID anywhere.")

    def _handle_favorite_toggle(
        self,
        cmd: str,
        home_channels: list[tuple[ChatInfo, bool]],
    ) -> None:
        """Handle '* <num>' or prompt for channel number."""
        rest = cmd.lstrip("*").strip()
        if rest.isdigit() and 1 <= int(rest) <= len(home_channels):
            chat, _ = home_channels[int(rest) - 1]
            now_fav = self.channel_manager.toggle_favorite(chat)
            state = "added to" if now_fav else "removed from"
            print(f"★ '{chat.display_name}' {state} favorites.")
            time.sleep(0.7)
        else:
            ch_num = input("Enter channel number (1-9) to toggle favorite: ").strip()
            if ch_num.isdigit() and 1 <= int(ch_num) <= len(home_channels):
                chat, _ = home_channels[int(ch_num) - 1]
                now_fav = self.channel_manager.toggle_favorite(chat)
                state = "added to" if now_fav else "removed from"
                print(f"★ '{chat.display_name}' {state} favorites.")
                time.sleep(0.7)

    def _handle_search(self, query: str, namespace: str) -> None:
        """Interactive search over all chats."""
        if not query:
            query = input("Search channels (/query): ").strip()
        if not query:
            return

        results = self.channel_manager.search_chats(query, namespace=namespace)
        if not results:
            print(f"No channels matching '{query}'.")
            input("\nPress Enter to return...")
            return

        print(f"\nFound {len(results)} channel(s) matching '{query}':")
        print("-" * 60)
        for i, chat in enumerate(results[:20], start=1):
            fav_marker = "★ " if self.config_manager.is_favorite(chat.id) else "  "
            print(f"  {fav_marker}{i}) {chat.display_name}  [ID: {chat.id}]")
        print("-" * 60)

        pick = input(f"Pick channel (1-{min(len(results), 20)}) or [b=back]: ").strip()
        if pick.isdigit() and 1 <= int(pick) <= min(len(results), 20):
            chosen = results[int(pick) - 1]
            self.channel_manager.record_recent(chosen)
            self.download_flow.run_channel_flow(chosen, namespace=namespace)

    def _switch_account_dialog(self) -> None:
        """Account selection / in-app login menu."""
        namespaces = self.account_manager.list_namespaces()
        current = self.account_manager.get_active_namespace()

        print("\n" + "=" * 40)
        print(" Telegram Accounts (Namespaces)")
        print("=" * 40)
        for i, ns in enumerate(namespaces, start=1):
            marker = " (active)" if ns == current else ""
            print(f"  {i}) {ns}{marker}")
        print("  n) Login to a new account")
        print("-" * 40)

        choice = input(f"Select account (1-{len(namespaces)}) or [n=new, b=back]: ").strip().lower()
        if choice == "b" or not choice:
            return
        if choice == "n":
            new_ns = input("Enter new account namespace name (e.g. 'work' or 'second'): ").strip()
            if not new_ns:
                return
            print("Login modes:")
            print("  1) Desktop client (automatic session import)")
            print("  2) Phone code (SMS / Telegram message code)")
            print("  3) QR code")
            m_pick = input("Select mode (1-3) [default=1]: ").strip()
            mode_map = {"1": "desktop", "2": "code", "3": "qr"}
            mode = mode_map.get(m_pick, "desktop")
            passcode = ""
            if mode == "desktop":
                passcode = input("Desktop passcode (leave empty if none): ").strip()
            self.account_manager.interactive_login(new_ns, mode=mode, passcode=passcode)
        elif choice.isdigit() and 1 <= int(choice) <= len(namespaces):
            selected = namespaces[int(choice) - 1]
            self.account_manager.set_active_namespace(selected)
            print(f"Switched active account to '{selected}'.")
            time.sleep(0.5)

    def _retry_failed_dialog(self, namespace: str) -> None:
        """Retry previously failed downloads."""
        fails = self.config_manager.get_failed_downloads()
        if not fails:
            print("\nNo failed downloads recorded.")
            time.sleep(1)
            return

        print(f"\n{len(fails)} failed download entries recorded.")
        choice = input("Retry failed downloads now? [y/N/clear]: ").strip().lower()
        if choice == "y":
            print("\nRetrying...")
            # For each failed item, attempt redownload
            # In tdl, repeating the last job with --continue retries failed files
            dest_dir = self.config_manager.get_download_root()
            cmd_args = self.tdl_client.build_dl_command(
                dest_dir=dest_dir,
                namespace=namespace,
                skip_same=True,
                resume=True,
            )
            summary = self.tdl_client.download_stream(cmd_args, namespace=namespace)
            if summary.failed == 0:
                self.config_manager.clear_failed_downloads()
                print("All items completed successfully!")
            else:
                self.config_manager.save_failed_downloads(summary.failed_items)
            input("\nPress Enter to continue...")
        elif choice == "clear":
            self.config_manager.clear_failed_downloads()
            print("Failed downloads list cleared.")
            time.sleep(0.5)

    def _settings_menu(self) -> None:
        """Application settings menu."""
        while True:
            cfg = self.config_manager.get_config()
            print("\n" + "=" * 45)
            print(" Settings")
            print("=" * 45)
            print(f"  1) Download Root Folder: {cfg.get('download_root')}")
            print(f"  2) Run Diagnostics (`tgd --doctor`)")
            print(f"  3) Backup Now (all accounts)")
            print(f"  4) Restore After PC Format")
            print(f"  5) Import Favorites from Old tdl Wrapper")
            print("-" * 45)
            choice = input("Select setting (1-5) or [b=back]: ").strip().lower()

            if choice == "b" or not choice:
                return
            elif choice == "1":
                current_resolved = self.config_manager.get_download_root()
                new_root = input(f"Enter new download folder path [current={current_resolved}]: ").strip()
                if new_root:
                    p = Path(new_root).expanduser()
                    p.mkdir(parents=True, exist_ok=True)
                    stored = format_download_root_for_config(p)
                    self.config_manager.update_config(download_root=stored)
                    print(f"Download folder updated! (stored as: {stored})")
                    time.sleep(0.5)
            elif choice == "2":
                run_doctor(self.tdl_client, self.account_manager, self.config_manager)
                input("\nPress Enter to return...")
            elif choice == "3":
                print("\nBacking up all accounts...")
                self.backup_manager.run_all_backups()
                print(f"Done! Backups stored in {self.config_manager.backups_dir}")
                input("\nPress Enter to continue...")
            elif choice == "4":
                self.backup_manager.restore_after_format()
            elif choice == "5":
                self._import_old_wrapper_favorites()

    def _check_import_prompt(self) -> None:
        """If old tdl wrapper exists and has channels, offer import once."""
        cfg = self.config_manager.get_config()
        if cfg.get("checked_old_wrapper_import", False):
            return
        self.config_manager.update_config(checked_old_wrapper_import=True)

        old_favs = self.channel_manager.check_old_wrapper_favorites()
        if old_favs:
            old_dir = Path(__file__).resolve().parents[3] / "tdl"
            print(f"\nFound saved channels from earlier tdl wrapper in {old_dir}.")
            imp = input(f"Import {len(old_favs)} favorite channels into tgd? [Y/n]: ").strip().lower()
            if imp in {"", "y", "yes"}:
                for f in old_favs:
                    self.config_manager.toggle_favorite(f)
                print("Favorites imported successfully!")
                time.sleep(1)

    def _import_old_wrapper_favorites(self) -> None:
        old_favs = self.channel_manager.check_old_wrapper_favorites()
        if not old_favs:
            old_dir = Path(__file__).resolve().parents[3] / "tdl"
            print(f"\nNo saved channels found in {old_dir}.")
            input("\nPress Enter to return...")
            return

        print(f"\nFound {len(old_favs)} saved channel(s) in earlier tdl wrapper.")
        imp = input("Import them into tgd favorites? [Y/n]: ").strip().lower()
        if imp in {"", "y", "yes"}:
            for f in old_favs:
                self.config_manager.toggle_favorite(f)
            print("Import completed!")
        input("\nPress Enter to return...")

    def _show_help(self) -> None:
        """Display help screen."""
        print("\n" + "=" * 55)
        print(" tgd Keyboard & Navigation Guide")
        print("=" * 55)
        print("  1-9          : Instantly pick favorite/recent channel")
        print("  <Enter>      : Accept highlighted/default action")
        print("  / <query>    : Search over all your Telegram chats")
        print("  * <#>        : Toggle favorite for channel number")
        print("  r            : Refresh channel cache from Telegram")
        print("  a            : Switch account or login to new account")
        print("  b            : Go back to previous menu")
        print("  q            : Quit application")
        print("  ?            : Show this help guide")
        print("-" * 55)
        print(" Repeat Download:")
        print("  Press channel number -> Enter -> Enter (3 keypresses)")
        print(" Links & IDs:")
        print("  Paste any t.me link, @username, or chat ID anywhere.")
        print("  Pasting a message link downloads that file directly.")
        print("-" * 55)
        input("Press Enter to return to menu...")

    def _on_exit(self) -> None:
        """Clean shutdown and auto-backup."""
        try:
            self.backup_manager.auto_backup_if_needed()
        except Exception:
            pass
