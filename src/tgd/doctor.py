"""Doctor and diagnostics utility for tgd."""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import sys
from typing import Any

from rich.console import Console
from rich.table import Table

from tgd.accounts import AccountManager
from tgd.config import ConfigManager, is_on_shared_drive
from tgd.tdl_client import TdlClient

console = Console()


def run_doctor(
    tdl_client: TdlClient,
    account_manager: AccountManager,
    config_manager: ConfigManager,
) -> bool:
    """Run diagnostics and display status table with inline fixes."""
    table = Table(title="tgd System Doctor Diagnostics")
    table.add_column("Component", style="cyan", no_wrap=True)
    table.add_column("Status", style="bold")
    table.add_column("Details", style="white")
    table.add_column("Fix / Action", style="yellow")

    all_passed = True

    # 1. tdl on PATH
    tdl_path = shutil.which("tdl") or tdl_client.tdl_bin
    is_avail = tdl_client.is_available()
    if is_avail:
        version = tdl_client.get_version()
        table.add_row("tdl CLI binary", "[green]OK[/green]", f"{tdl_path} (v{version})", "")
    else:
        all_passed = False
        table.add_row(
            "tdl CLI binary",
            "[red]FAIL[/red]",
            "tdl not found or not executable",
            "Download tdl from github.com/iyear/tdl and place on PATH",
        )

    # 2. Storage Directory & Namespaces
    storage_dir = account_manager.tdl_data_dir
    namespaces = account_manager.list_namespaces()
    if storage_dir.is_dir():
        ns_str = ", ".join(namespaces)
        table.add_row(
            "tdl Storage",
            "[green]OK[/green]",
            f"{storage_dir} ({len(namespaces)} ns: {ns_str})",
            "",
        )
    else:
        table.add_row(
            "tdl Storage",
            "[yellow]WARN[/yellow]",
            f"Not initialized yet ({storage_dir})",
            "Run 'a' to login or switch account",
        )

    # 3. Primary Data Folder (on the shared drive)
    data_dir = config_manager.data_dir
    if data_dir.is_dir() and is_on_shared_drive(data_dir):
        table.add_row("tgd Data Folder", "[green]OK[/green]", str(data_dir), "")
    elif data_dir.is_dir():
        table.add_row(
            "tgd Data Folder",
            "[yellow]WARN[/yellow]",
            f"{data_dir} (Not on shared drive)",
            "Configured outside the shared drive",
        )
    else:
        all_passed = False
        table.add_row(
            "tgd Data Folder",
            "[red]FAIL[/red]",
            f"{data_dir} missing",
            "Ensure the shared drive is mounted and accessible",
        )

    # 3b. Shared Download Root
    cfg = config_manager.get_config()
    raw_dl_root = cfg.get("download_root", "")
    resolved_dl_root = config_manager.get_download_root()
    if resolved_dl_root.is_dir() and is_on_shared_drive(resolved_dl_root):
        table.add_row("Download Root", "[green]OK[/green]", f"{resolved_dl_root} ({raw_dl_root})", "")
    elif is_on_shared_drive(resolved_dl_root):
        table.add_row(
            "Download Root",
            "[yellow]PENDING[/yellow]",
            f"{resolved_dl_root} ({raw_dl_root})",
            "Will be created on first download",
        )
    else:
        table.add_row(
            "Download Root",
            "[yellow]WARN[/yellow]",
            f"{resolved_dl_root} (Not on shared drive)",
            "Move download_root to a path on the shared drive",
        )

    # 4. Channel Cache Status
    active_ns = account_manager.get_active_namespace()
    cache_file = config_manager.cache_dir / f"channels_{active_ns}.json"
    if cache_file.is_file():
        mtime = cache_file.stat().st_mtime
        size_kb = cache_file.stat().st_size / 1024
        table.add_row(
            "Channel Cache",
            "[green]OK[/green]",
            f"{cache_file.name} ({size_kb:.1f} KB)",
            "",
        )
    else:
        table.add_row(
            "Channel Cache",
            "[yellow]PENDING[/yellow]",
            f"No cache yet for '{active_ns}'",
            "Press 'r' in tgd to fetch and cache channels",
        )

    # 5. Backups
    backups = sorted(list(config_manager.backups_dir.glob("*.tdl")) + list(config_manager.backups_dir.glob("*.zip")))
    if backups:
        table.add_row(
            "tdl Backups",
            "[green]OK[/green]",
            f"{len(backups)} backup(s) found in {config_manager.backups_dir.name}",
            "",
        )
    else:
        table.add_row(
            "tdl Backups",
            "[yellow]NONE[/yellow]",
            "No backup archives created yet",
            "Auto-runs daily or on exit",
        )

    console.print()
    console.print(table)
    console.print()

    if all_passed:
        console.print("[green]All core components are healthy.[/green]\n")
    else:
        console.print("[red]Some components require attention. See fixes above.[/red]\n")

    return all_passed
