"""Download flow orchestrator for tgd.

Implements the single action menu, inline filter configuration,
Browse & Pick interactive paginated table, equivalent command printing,
dry-run support, and Windows destination path handling.
"""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
import sys
from typing import Any

from rich.console import Console
from rich.table import Table

from tgd.config import ConfigManager, sanitize_filename, to_windows_long_path
from tgd.tdl_client import ChatInfo, DownloadSummary, ExportMessage, TdlClient, TdlError

console = Console()

TYPE_EXTENSIONS = {
    "All": None,
    "Video": ["mp4", "mkv", "mov", "avi", "webm", "ts", "flv", "m4v"],
    "Audio": ["mp3", "m4a", "flac", "wav", "ogg", "aac", "opus"],
    "PDF-Docs": ["pdf", "epub", "mobi", "doc", "docx", "ppt", "pptx", "xls", "xlsx", "txt"],
    "Images": ["jpg", "jpeg", "png", "webp", "gif", "bmp", "svg"],
    "Archives": ["zip", "rar", "7z", "tar", "gz", "bz2", "xz"],
}


def parse_selection_string(sel_str: str, max_item: int) -> set[int]:
    """Parse selection expressions like '1,3,5-9' into a set of 1-based indices."""
    selected: set[int] = set()
    parts = sel_str.split(",")
    for part in parts:
        p = part.strip()
        if not p:
            continue
        if "-" in p:
            sub = p.split("-", 1)
            if sub[0].strip().isdigit() and sub[1].strip().isdigit():
                start = int(sub[0].strip())
                end = int(sub[1].strip())
                for i in range(min(start, end), max(start, end) + 1):
                    if 1 <= i <= max_item:
                        selected.add(i)
        elif p.isdigit():
            val = int(p)
            if 1 <= val <= max_item:
                selected.add(val)
    return selected


class DownloadFlow:
    """Manages channel download choices, filters, browse-and-pick, and execution."""

    def __init__(
        self,
        tdl_client: TdlClient,
        config_manager: ConfigManager,
        dry_run: bool = False,
        takeout: bool = False,
    ) -> None:
        self.tdl_client = tdl_client
        self.config_manager = config_manager
        self.dry_run = dry_run
        self.takeout = takeout

    def get_destination_folder(self, chat: ChatInfo) -> Path:
        """Construct <download_root>/<sanitized_channel_name>/."""
        cfg = self.config_manager.get_config()
        root = Path(cfg.get("download_root", "D:/Downloads/Telegram"))
        folder_name = sanitize_filename(chat.visible_name or chat.username or f"chat_{chat.id}")
        dest = root / folder_name
        dest.mkdir(parents=True, exist_ok=True)
        return dest

    def run_channel_flow(self, chat: ChatInfo, namespace: str) -> None:
        """Handle the action menu and download workflow for a channel."""
        history = self.config_manager.get_channel_history(chat.id)
        last_mode = history.get("mode", 1)
        count = history.get("count", 20)
        filter_type = history.get("filter_type", "All")
        date_from = history.get("date_from", "")
        date_to = history.get("date_to", "")
        id_min = history.get("id_min")
        id_max = history.get("id_max")

        dest_dir = self.get_destination_folder(chat)

        while True:
            # ONE action menu where Enter = last-used choice
            mode_names = {
                1: f"Latest N files (default {count})",
                2: "Browse & pick",
                3: "Everything",
            }
            default_label = f"[{last_mode}]"

            print("\n" + "=" * 55)
            print(f" Channel: {chat.display_name}")
            print(f" Target Folder: {dest_dir}")
            print("=" * 55)
            print(f"  1) Latest N files ({count})")
            print("  2) Browse & pick")
            print("  3) Everything")
            print("-" * 55)

            choice = input(f"Select action (1-3) or [Enter={last_mode}, b=back, q=quit]: ").strip().lower()

            if choice == "b":
                return
            if choice == "q":
                sys.exit(0)
            if not choice:
                selected_mode = last_mode
            elif choice in {"1", "2", "3"}:
                selected_mode = int(choice)
            else:
                print("Invalid choice.")
                continue

            # Update remembered mode
            last_mode = selected_mode
            self.config_manager.save_channel_history(chat.id, {"mode": last_mode})

            if selected_mode == 1:
                # Mode 1: Latest N files
                self._handle_latest_flow(
                    chat=chat,
                    namespace=namespace,
                    dest_dir=dest_dir,
                    count=count,
                    filter_type=filter_type,
                    date_from=date_from,
                    date_to=date_to,
                    id_min=id_min,
                    id_max=id_max,
                )
                return
            elif selected_mode == 2:
                # Mode 2: Browse & pick
                self._handle_browse_flow(
                    chat=chat,
                    namespace=namespace,
                    dest_dir=dest_dir,
                    filter_type=filter_type,
                )
                return
            elif selected_mode == 3:
                # Mode 3: Everything
                self._handle_everything_flow(
                    chat=chat,
                    namespace=namespace,
                    dest_dir=dest_dir,
                    filter_type=filter_type,
                )
                return

    def _handle_latest_flow(
        self,
        chat: ChatInfo,
        namespace: str,
        dest_dir: Path,
        count: int,
        filter_type: str,
        date_from: str,
        date_to: str,
        id_min: int | None,
        id_max: int | None,
    ) -> None:
        """Confirmation and execution for Latest N files."""
        current_count = count
        current_type = filter_type
        current_d_from = date_from
        current_d_to = date_to
        current_id_min = id_min
        current_id_max = id_max

        while True:
            type_str = f" {current_type.lower()}" if current_type != "All" else " files"
            confirm_prompt = (
                f"\nDownload {current_count}{type_str} from '{chat.visible_name or chat.display_name}' "
                f"to '{dest_dir.name}'? [Enter=go, f=filters, b=back]: "
            )
            ans = input(confirm_prompt).strip().lower()

            if ans == "b":
                return
            elif ans == "f":
                # Edit filters inline
                (
                    current_count,
                    current_type,
                    current_d_from,
                    current_d_to,
                    current_id_min,
                    current_id_max,
                ) = self._edit_filters(
                    current_count,
                    current_type,
                    current_d_from,
                    current_d_to,
                    current_id_min,
                    current_id_max,
                )
                self.config_manager.save_channel_history(
                    chat.id,
                    {
                        "count": current_count,
                        "filter_type": current_type,
                        "date_from": current_d_from,
                        "date_to": current_d_to,
                        "id_min": current_id_min,
                        "id_max": current_id_max,
                    },
                )
                continue
            elif ans == "" or ans == "go" or ans == "y":
                # Go! Run export then download
                self._execute_channel_download(
                    chat=chat,
                    namespace=namespace,
                    dest_dir=dest_dir,
                    count=current_count,
                    filter_type=current_type,
                    date_from=current_d_from,
                    date_to=current_d_to,
                    id_min=current_id_min,
                    id_max=current_id_max,
                )
                return
            else:
                print("Unknown option. Press Enter to proceed, 'f' to modify filters, or 'b' to go back.")

    def _handle_everything_flow(
        self,
        chat: ChatInfo,
        namespace: str,
        dest_dir: Path,
        filter_type: str,
    ) -> None:
        """Handle downloading all available files from a channel."""
        current_type = filter_type
        while True:
            type_str = f" {current_type.lower()}" if current_type != "All" else " files"
            confirm_prompt = (
                f"\nDownload ALL{type_str} from '{chat.visible_name or chat.display_name}' "
                f"to '{dest_dir.name}'? [Enter=go, f=filters, b=back]: "
            )
            ans = input(confirm_prompt).strip().lower()

            if ans == "b":
                return
            elif ans == "f":
                _, current_type, _, _, _, _ = self._edit_filters(999999, current_type, "", "", None, None)
                self.config_manager.save_channel_history(chat.id, {"filter_type": current_type})
                continue
            elif ans == "" or ans == "go" or ans == "y":
                self._execute_channel_download(
                    chat=chat,
                    namespace=namespace,
                    dest_dir=dest_dir,
                    count=999999,
                    filter_type=current_type,
                    date_from="",
                    date_to="",
                    id_min=None,
                    id_max=None,
                    export_type="time",
                )
                return
            else:
                print("Unknown option. Press Enter to proceed, 'f' to change type, or 'b' to go back.")

    def _edit_filters(
        self,
        count: int,
        filter_type: str,
        date_from: str,
        date_to: str,
        id_min: int | None,
        id_max: int | None,
    ) -> tuple[int, str, str, str, int | None, int | None]:
        """Interactively edit download filters."""
        print("\n--- Filter Settings ---")
        # 1. File type
        types = list(TYPE_EXTENSIONS.keys())
        print(f"Current File Type: {filter_type}")
        print("Available Types: " + " / ".join(f"{i+1}:{t}" for i, t in enumerate(types)))
        type_input = input(f"Choose file type (1-{len(types)}) [Enter to keep '{filter_type}']: ").strip()
        if type_input.isdigit() and 1 <= int(type_input) <= len(types):
            filter_type = types[int(type_input) - 1]

        # 2. Count N
        count_input = input(f"Number of files to download [Enter={count}]: ").strip()
        if count_input.isdigit() and int(count_input) > 0:
            count = int(count_input)

        # 3. Date range
        d_from_input = input(f"Date from (YYYY-MM-DD) [Enter='{date_from}']: ").strip()
        if d_from_input:
            date_from = d_from_input

        d_to_input = input(f"Date to (YYYY-MM-DD) [Enter='{date_to}']: ").strip()
        if d_to_input:
            date_to = d_to_input

        # 4. Message ID range
        id_min_input = input(f"Min Message ID [Enter={id_min or 'none'}]: ").strip()
        if id_min_input.isdigit():
            id_min = int(id_min_input)

        id_max_input = input(f"Max Message ID [Enter={id_max or 'none'}]: ").strip()
        if id_max_input.isdigit():
            id_max = int(id_max_input)

        print("Filters updated!\n")
        return count, filter_type, date_from, date_to, id_min, id_max

    def _build_filter_expression(
        self,
        date_from: str,
        date_to: str,
        id_min: int | None,
        id_max: int | None,
    ) -> str:
        """Build tdl export filter expression."""
        conds: list[str] = []
        if id_min is not None:
            conds.append(f"ID >= {id_min}")
        if id_max is not None:
            conds.append(f"ID <= {id_max}")
        if date_from:
            try:
                ts = int(datetime.strptime(date_from, "%Y-%m-%d").timestamp())
                conds.append(f"Date >= {ts}")
            except Exception:
                pass
        if date_to:
            try:
                ts = int(datetime.strptime(date_to, "%Y-%m-%d").timestamp()) + 86400
                conds.append(f"Date <= {ts}")
            except Exception:
                pass
        return " && ".join(conds) if conds else ""

    def _execute_channel_download(
        self,
        chat: ChatInfo,
        namespace: str,
        dest_dir: Path,
        count: int,
        filter_type: str,
        date_from: str,
        date_to: str,
        id_min: int | None,
        id_max: int | None,
        export_type: str = "last",
        interactive: bool = True,
    ) -> None:
        """Run export and then stream download."""
        filter_expr = self._build_filter_expression(date_from, date_to, id_min, id_max)
        print(f"\n[1/2] Exporting channel messages (count={count})...")

        try:
            target_id = chat.id if chat.id != 0 else (chat.username or chat.visible_name)
            export_file, messages = self.tdl_client.export_chat(
                chat=target_id,
                count=count,
                raw=True,
                with_content=True,
                filter_expr=filter_expr,
                namespace=namespace,
                export_type=export_type,
            )
        except TdlError as e:
            print(f"\n[Error] {e}")
            if interactive:
                input("\nPress Enter to return...")
            return

        include_exts = TYPE_EXTENSIONS.get(filter_type)

        # Build download command
        cmd_args = self.tdl_client.build_dl_command(
            export_file=export_file,
            dest_dir=dest_dir,
            namespace=namespace,
            skip_same=True,
            resume=True,
            include_exts=include_exts,
            takeout=self.takeout,
        )

        cmd_display = " ".join(f'"{a}"' if " " in a else a for a in cmd_args)
        print("\n" + "=" * 60)
        print("Equivalent tdl command:")
        print(f"  {cmd_display}")
        print("=" * 60 + "\n")

        if self.dry_run:
            print("[dry-run] Download simulated. Command not executed.")
            if interactive:
                input("\nPress Enter to return...")
            return

        print(f"[2/2] Starting download to {dest_dir}...")
        summary = self.tdl_client.download_stream(cmd_args, namespace=namespace)

        print("\n" + "-" * 40)
        print(f"Download Summary: {summary.downloaded} downloaded, {summary.skipped} skipped, {summary.failed} failed.")
        print("-" * 40)

        if summary.failed > 0:
            # Save failed items
            self.config_manager.save_failed_downloads(summary.failed_items)
            print("Failed items have been saved. You can retry them from the main menu.")

        if interactive:
            input("\nPress Enter to return to menu...")

    def _handle_browse_flow(
        self,
        chat: ChatInfo,
        namespace: str,
        dest_dir: Path,
        filter_type: str,
    ) -> None:
        """Interactive Browse & Pick with paginated Rich table."""
        print(f"\nFetching recent messages from {chat.display_name}...")
        try:
            target_id = chat.id if chat.id != 0 else (chat.username or chat.visible_name)
            export_file, messages = self.tdl_client.export_chat(
                chat=target_id,
                count=100,
                raw=True,
                with_content=True,
                namespace=namespace,
                export_type="last",
            )
        except TdlError as e:
            print(f"\n[Error] {e}")
            input("\nPress Enter to return...")
            return

        if not messages:
            print("\nNo downloadable messages found in this channel.")
            input("\nPress Enter to return...")
            return

        page_size = 25
        current_page = 0
        total_pages = (len(messages) + page_size - 1) // page_size
        selected_ids: set[int] = set()

        while True:
            start_idx = current_page * page_size
            end_idx = min(start_idx + page_size, len(messages))
            page_items = messages[start_idx:end_idx]

            # Render Rich Table
            table = Table(title=f"Browse & Pick: {chat.display_name} (Page {current_page + 1}/{total_pages})")
            table.add_column("#", style="cyan", no_wrap=True)
            table.add_column("Sel", style="green", no_wrap=True)
            table.add_column("Name", style="bold", max_width=40)
            table.add_column("Size", justify="right")
            table.add_column("Date", justify="center")
            table.add_column("Type", style="magenta")
            table.add_column("Msg ID", justify="right", style="dim")

            for idx, msg in enumerate(page_items, start=start_idx + 1):
                is_sel = "[x]" if msg.id in selected_ids else "[ ]"
                table.add_row(
                    str(idx),
                    is_sel,
                    msg.file_name or "(No filename)",
                    msg.size_str,
                    msg.date_str,
                    msg.media_type,
                    str(msg.id),
                )

            console.print()
            console.print(table)
            print(f"Selected: {len(selected_ids)} file(s)")
            print("-" * 60)
            print("Options:")
            print("  <numbers> : Select items (e.g. '1,3,5-9')")
            print("  a         : Toggle select all on this page")
            print("  n / p     : Next / Previous page")
            print("  d         : Done (proceed with download)")
            print("  b         : Back / Cancel")
            print("-" * 60)

            inp = input("Choice: ").strip().lower()

            if inp == "b":
                return
            elif inp == "n":
                if current_page < total_pages - 1:
                    current_page += 1
            elif inp == "p":
                if current_page > 0:
                    current_page -= 1
            elif inp == "a":
                # Toggle select all on current page
                page_ids = {m.id for m in page_items}
                if page_ids.issubset(selected_ids):
                    selected_ids.difference_update(page_ids)
                else:
                    selected_ids.update(page_ids)
            elif inp == "d":
                if not selected_ids:
                    print("No items selected. Select items first, or press 'b' to cancel.")
                    continue
                # Proceed to download
                self._execute_browse_download(
                    chat=chat,
                    namespace=namespace,
                    dest_dir=dest_dir,
                    original_export=export_file,
                    selected_ids=selected_ids,
                )
                return
            else:
                # Parse selection string
                picked_indices = parse_selection_string(inp, len(messages))
                if picked_indices:
                    for p_idx in picked_indices:
                        msg_id = messages[p_idx - 1].id
                        if msg_id in selected_ids:
                            selected_ids.remove(msg_id)
                        else:
                            selected_ids.add(msg_id)
                else:
                    print("Invalid input.")

    def _execute_browse_download(
        self,
        chat: ChatInfo,
        namespace: str,
        dest_dir: Path,
        original_export: Path,
        selected_ids: set[int],
    ) -> None:
        """Create filtered JSON and stream download for selected items."""
        filtered_file = self.tdl_client.write_filtered_export(original_export, selected_ids)
        cmd_args = self.tdl_client.build_dl_command(
            export_file=filtered_file,
            dest_dir=dest_dir,
            namespace=namespace,
            skip_same=True,
            resume=True,
            takeout=self.takeout,
        )

        cmd_display = " ".join(f'"{a}"' if " " in a else a for a in cmd_args)
        print("\n" + "=" * 60)
        print("Equivalent tdl command:")
        print(f"  {cmd_display}")
        print("=" * 60 + "\n")

        if self.dry_run:
            print("[dry-run] Download simulated. Command not executed.")
            input("\nPress Enter to return...")
            return

        print(f"Downloading {len(selected_ids)} selected files to {dest_dir}...")
        summary = self.tdl_client.download_stream(cmd_args, namespace=namespace)

        print("\n" + "-" * 40)
        print(f"Download Summary: {summary.downloaded} downloaded, {summary.skipped} skipped, {summary.failed} failed.")
        print("-" * 40)
        if summary.failed > 0:
            self.config_manager.save_failed_downloads(summary.failed_items)
            print("Failed items have been saved. You can retry them from the main menu.")

        input("\nPress Enter to return to menu...")

    def download_single_link(self, link: str, namespace: str) -> None:
        """Directly download a single message link."""
        cfg = self.config_manager.get_config()
        dest_dir = Path(cfg.get("download_root", "D:/Downloads/Telegram"))
        dest_dir.mkdir(parents=True, exist_ok=True)

        cmd_args = self.tdl_client.build_dl_command(
            url=link,
            dest_dir=dest_dir,
            namespace=namespace,
            skip_same=True,
            resume=True,
            takeout=self.takeout,
        )

        cmd_display = " ".join(f'"{a}"' if " " in a else a for a in cmd_args)
        print("\n" + "=" * 60)
        print(f"Single link download: {link}")
        print(f"Saving to: {dest_dir}")
        print("Equivalent tdl command:")
        print(f"  {cmd_display}")
        print("=" * 60 + "\n")

        if self.dry_run:
            print("[dry-run] Link download simulated.")
            return

        summary = self.tdl_client.download_stream(cmd_args, namespace=namespace)
        print(f"\nDone: {summary.downloaded} downloaded, {summary.skipped} skipped, {summary.failed} failed.")
