"""Backup and format recovery management for tgd."""

from __future__ import annotations

from datetime import datetime
import logging
from pathlib import Path
import time
from typing import Any

from tgd.accounts import AccountManager
from tgd.config import ConfigManager
from tgd.tdl_client import TdlClient, TdlError

logger = logging.getLogger("tgd")


class BackupManager:
    """Automates daily / exit tdl backups and handles post-format recovery."""

    def __init__(
        self,
        tdl_client: TdlClient,
        account_manager: AccountManager,
        config_manager: ConfigManager,
    ) -> None:
        self.tdl_client = tdl_client
        self.account_manager = account_manager
        self.config_manager = config_manager

    def auto_backup_if_needed(self) -> None:
        """Run daily auto-backup if not already performed today."""
        cfg = self.config_manager.get_config()
        if not cfg.get("auto_backup", True):
            return

        today_str = datetime.now().strftime("%Y-%m-%d")
        last_backup_date = cfg.get("last_backup_date", "")

        if last_backup_date != today_str:
            self.run_all_backups()
            self.config_manager.update_config(last_backup_date=today_str)

    def run_all_backups(self) -> None:
        """Run tdl backup for each detected namespace and retain only the last 3."""
        namespaces = self.account_manager.list_namespaces()
        timestamp = datetime.now().strftime("%Y%m%d_%H%M%S")

        for ns in namespaces:
            backup_file = self.config_manager.backups_dir / f"backup_{ns}_{timestamp}.tdl"
            try:
                success = self.tdl_client.backup_namespace(backup_file, namespace=ns)
                if success:
                    logger.info(f"Auto-backup succeeded for '{ns}': {backup_file.name}")
                    self._prune_old_backups(ns, keep=3)
            except Exception as e:
                logger.error(f"Failed to backup namespace '{ns}': {e}")

    def _prune_old_backups(self, namespace: str, keep: int = 3) -> None:
        """Keep only the newest `keep` backups for a given namespace."""
        pattern = f"backup_{namespace}_*.tdl"
        files = sorted(self.config_manager.backups_dir.glob(pattern), key=lambda p: p.stat().st_mtime)
        while len(files) > keep:
            to_remove = files.pop(0)
            try:
                to_remove.unlink()
                logger.info(f"Pruned old backup: {to_remove.name}")
            except Exception:
                pass

    def list_available_backups(self) -> list[Path]:
        """List all available backup files in backups folder."""
        if not self.config_manager.backups_dir.is_dir():
            return []
        files = sorted(
            list(self.config_manager.backups_dir.glob("*.tdl")) + list(self.config_manager.backups_dir.glob("*.zip")),
            key=lambda p: p.stat().st_mtime,
            reverse=True,
        )
        return files

    def restore_after_format(self) -> None:
        """Interactive restore workflow to recover tdl sessions from backup."""
        cfg = self.config_manager.get_config()
        if not cfg.get("warned_backup_credentials", False):
            print("\n" + "!" * 60)
            print(" SECURITY NOTICE:")
            print(" Backup archives contain your active Telegram login sessions.")
            print(f" Keep '{self.config_manager.backups_dir}' secure and private.")
            print("!" * 60)
            self.config_manager.update_config(warned_backup_credentials=True)

        backups = self.list_available_backups()
        if not backups:
            print(f"\nNo backup files found in {self.config_manager.backups_dir}")
            input("\nPress Enter to return...")
            return

        print("\nAvailable Backups:")
        print("-" * 50)
        for i, b in enumerate(backups, start=1):
            mtime = datetime.fromtimestamp(b.stat().st_mtime).strftime("%Y-%m-%d %H:%M")
            size_kb = b.stat().st_size / 1024
            print(f"  {i}) {b.name} ({size_kb:.1f} KB) - {mtime}")
        print("-" * 50)

        choice = input(f"Select backup to restore (1-{len(backups)}) or [b=cancel]: ").strip()
        if choice.lower() == "b" or not choice:
            return

        if not choice.isdigit() or not (1 <= int(choice) <= len(backups)):
            print("Invalid choice.")
            return

        selected_backup = backups[int(choice) - 1]

        # Extract namespace name from filename if possible
        ns = "default"
        parts = selected_backup.stem.split("_")
        if len(parts) >= 2 and parts[0] == "backup":
            ns = parts[1]

        ns_input = input(f"Restore into namespace [Enter='{ns}']: ").strip()
        if ns_input:
            ns = ns_input

        print(f"\nRestoring {selected_backup.name} into namespace '{ns}'...")
        try:
            self.tdl_client.recover_namespace(selected_backup, namespace=ns)
            print(f"Successfully recovered namespace '{ns}'!")
            # Invalidate channel cache to force refresh
            cache_file = self.config_manager.cache_dir / f"channels_{ns}.json"
            if cache_file.exists():
                cache_file.unlink()
        except Exception as e:
            print(f"Recovery failed: {e}")

        input("\nPress Enter to return...")
