"""Tests for config and storage utilities."""

import json
from pathlib import Path
import tempfile
import pytest

from tgd.config import (
    ConfigManager,
    PROJECT_ROOT,
    format_download_root_for_config,
    get_tdl_storage_dir,
    resolve_download_root,
    sanitize_filename,
    to_windows_long_path,
)
from tgd.accounts import detect_telegram_desktop_dir


def test_sanitize_filename() -> None:
    # Test illegal chars
    assert sanitize_filename('test:file*name?.mp4') == "test_file_name_.mp4"
    # Test reserved windows name
    assert sanitize_filename("CON") == "_CON"
    assert sanitize_filename("aux.txt") == "_aux.txt"
    # Test trailing dots and spaces
    assert sanitize_filename("  my_folder. . ") == "my_folder"
    # Empty string fallback
    assert sanitize_filename("") == "unnamed"


def test_safe_json_load_and_save() -> None:
    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        mgr = ConfigManager(data_dir=tmp_path)
        try:
            test_file = tmp_path / "test.json"
            data = {"hello": "world", "num": 42}
            assert mgr.save_json_safe(test_file, data)

            loaded = mgr.load_json_safe(test_file, default={})
            assert loaded == data
        finally:
            mgr.close()


def test_corrupt_json_renamed_to_bad() -> None:
    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        mgr = ConfigManager(data_dir=tmp_path)
        try:
            corrupt_file = tmp_path / "corrupt.json"
            with open(corrupt_file, "w", encoding="utf-8") as f:
                f.write("{ invalid json content ...")

            loaded = mgr.load_json_safe(corrupt_file, default={"fallback": True})
            assert loaded == {"fallback": True}
            # File should have been renamed to .bad
            bad_files = list(tmp_path.glob("corrupt.json.bad*"))
            assert len(bad_files) == 1
        finally:
            mgr.close()


def test_favorites_and_recents() -> None:
    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        mgr = ConfigManager(data_dir=tmp_path)
        try:
            chat1 = {"id": 100, "visible_name": "Chat One", "username": "chat1"}
            assert mgr.toggle_favorite(chat1) is True
            assert mgr.is_favorite(100) is True

            # Toggle off
            assert mgr.toggle_favorite(chat1) is False
            assert mgr.is_favorite(100) is False

            # Recents
            mgr.record_recent(chat1)
            recents = mgr.get_recents()
            assert len(recents) == 1
            assert recents[0]["id"] == 100
        finally:
            mgr.close()


def test_download_root_relative_and_legacy_resolution() -> None:
    rel = "../../downloads/Telegram"
    resolved = resolve_download_root(rel)
    assert resolved == (PROJECT_ROOT / rel).resolve()
    assert format_download_root_for_config(resolved) == rel

    # Legacy Windows path maps onto shared drive root on Linux
    legacy = resolve_download_root(r"D:\Downloads\Telegram")
    assert legacy.name == "Telegram"
    assert legacy.parent.name.lower() == "downloads"


def test_per_os_storage_dir() -> None:
    win_dir = get_tdl_storage_dir("windows")
    lin_dir = get_tdl_storage_dir("linux")
    assert win_dir == PROJECT_ROOT / "data" / "tdl" / "windows"
    assert lin_dir == PROJECT_ROOT / "data" / "tdl" / "linux"


def test_detect_telegram_desktop_dir(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    import tgd.accounts as accounts_mod

    monkeypatch.setattr(accounts_mod.sys, "platform", "linux")
    # None when nothing exists
    assert detect_telegram_desktop_dir(home=tmp_path) is None

    # Snap detected if only snap exists
    snap_dir = tmp_path / "snap" / "telegram-desktop" / "current" / ".local" / "share" / "TelegramDesktop"
    (snap_dir / "tdata").mkdir(parents=True)
    assert detect_telegram_desktop_dir(home=tmp_path) == snap_dir

    # Flatpak takes priority over Snap
    flatpak_dir = tmp_path / ".var" / "app" / "org.telegram.desktop" / "data" / "TelegramDesktop"
    (flatpak_dir / "tdata").mkdir(parents=True)
    assert detect_telegram_desktop_dir(home=tmp_path) == flatpak_dir

    # Standard ~/.local/share/TelegramDesktop takes highest priority
    std_dir = tmp_path / ".local" / "share" / "TelegramDesktop"
    (std_dir / "tdata").mkdir(parents=True)
    assert detect_telegram_desktop_dir(home=tmp_path) == std_dir
