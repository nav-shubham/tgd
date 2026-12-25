"""Account and namespace management for tgd."""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys
from typing import Any

from tgd.config import ConfigManager
from tgd.tdl_client import TdlClient, TdlError


def detect_telegram_desktop_dir(home: Path | None = None) -> Path | None:
    """Detect Telegram Desktop data directory on Linux.

    Checks standard install path, Flatpak, then Snap.
    Returns None on Windows so tdl uses its built-in auto-detection.
    """
    if sys.platform == "win32":
        return None
    base = home or Path.home()
    candidates = [
        base / ".local" / "share" / "TelegramDesktop",
        base / ".var" / "app" / "org.telegram.desktop" / "data" / "TelegramDesktop",
        base / "snap" / "telegram-desktop" / "current" / ".local" / "share" / "TelegramDesktop",
    ]
    for candidate in candidates:
        if (candidate / "tdata").is_dir():
            return candidate
    for candidate in candidates:
        if candidate.is_dir():
            return candidate
    return None


class AccountManager:
    """Manages Telegram account namespaces configured in tdl."""

    def __init__(self, tdl_client: TdlClient, config_manager: ConfigManager) -> None:
        self.tdl_client = tdl_client
        self.config_manager = config_manager
        self.tdl_data_dir = self._detect_tdl_storage_path()

    def _detect_tdl_storage_path(self) -> Path:
        return self.tdl_client.storage_dir

    def list_namespaces(self) -> list[str]:
        """Detect all existing namespaces in tdl storage."""
        if not self.tdl_data_dir.is_dir():
            return ["default"]
        namespaces: list[str] = []
        try:
            for item in self.tdl_data_dir.iterdir():
                if item.is_file() and not item.name.endswith((".lock", ".tmp")):
                    namespaces.append(item.name)
        except Exception:
            pass

        if not namespaces:
            namespaces.append("default")
        return sorted(list(set(namespaces)))

    def get_active_namespace(self) -> str:
        """Return the active namespace. If only one exists, use it silently."""
        namespaces = self.list_namespaces()
        if len(namespaces) == 1:
            return namespaces[0]

        cfg = self.config_manager.get_config()
        last_ns = cfg.get("last_namespace", "default")
        if last_ns in namespaces:
            return last_ns
        return namespaces[0]

    def set_active_namespace(self, namespace: str) -> None:
        self.config_manager.update_config(last_namespace=namespace)

    def interactive_login(
        self,
        namespace: str,
        mode: str = "desktop",
        passcode: str = "",
        desktop_path: Path | str | None = None,
    ) -> bool:
        """Run interactive tdl login using per-OS bolt storage."""
        cmd = [self.tdl_client.tdl_bin] + self.tdl_client.storage_args() + ["login", "-n", namespace, "-T", mode]
        if mode == "desktop":
            chosen_desktop = Path(desktop_path) if desktop_path else detect_telegram_desktop_dir()
            if chosen_desktop:
                cmd.extend(["-d", str(chosen_desktop)])
            if passcode:
                cmd.extend(["-p", passcode])

        print(f"\nRunning: {' '.join(cmd)}")
        print("Please follow any prompt instructions below (press Ctrl+C to cancel):\n")
        try:
            res = subprocess.run(cmd)
            if res.returncode == 0:
                self.set_active_namespace(namespace)
                return True
            return False
        except KeyboardInterrupt:
            print("\nLogin cancelled.")
            return False
        except Exception as e:
            print(f"\nLogin error: {e}")
            return False
