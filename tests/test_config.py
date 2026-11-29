"""Tests for config and storage utilities."""

import json
from pathlib import Path
import tempfile
import pytest

from tgd.config import ConfigManager, sanitize_filename, to_windows_long_path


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
