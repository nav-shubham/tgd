"""Tests for channel manager search, ranking, and resolution."""

import json
from pathlib import Path
import tempfile
import pytest

from tgd.channel_manager import ChannelManager
from tgd.config import ConfigManager
from tgd.tdl_client import ChatInfo, TdlClient

FIXTURES_DIR = Path(__file__).parent / "fixtures"


def test_channel_resolution() -> None:
    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        mgr = ConfigManager(data_dir=tmp_path)
        try:
            # Pre-seed cache to avoid network calls during test
            cache_file = tmp_path / "cache" / "channels_default.json"
            cache_file.parent.mkdir(parents=True, exist_ok=True)
            with open(FIXTURES_DIR / "chat_ls.json", "r", encoding="utf-8") as src, open(cache_file, "w", encoding="utf-8") as dst:
                dst.write(src.read())

            client = TdlClient(config_manager=mgr)
            ch_mgr = ChannelManager(tdl_client=client, config_manager=mgr)

            # Single message link
            chat, msg_url = ch_mgr.resolve_channel("https://t.me/c/1486549322/4046", "default")
            assert chat is None
            assert msg_url == "https://t.me/c/1486549322/4046"

            chat, msg_url = ch_mgr.resolve_channel("t.me/somechannel/123", "default")
            assert chat is None
            assert msg_url == "https://t.me/somechannel/123"

            # Numeric ID
            chat, msg_url = ch_mgr.resolve_channel("1486549322", "default")
            assert msg_url is None
            assert chat is not None
            assert chat.id == 1486549322

            # Username
            chat, msg_url = ch_mgr.resolve_channel("@testchannel", "default")
            assert msg_url is None
            assert chat is not None
            assert chat.username == "testchannel"
        finally:
            mgr.close()


def test_fuzzy_search() -> None:
    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        mgr = ConfigManager(data_dir=tmp_path)
        try:
            client = TdlClient(config_manager=mgr)
            ch_mgr = ChannelManager(tdl_client=client, config_manager=mgr)

            # Populate cache file
            cache_file = tmp_path / "cache" / "channels_default.json"
            cache_file.parent.mkdir(parents=True, exist_ok=True)
            with open(FIXTURES_DIR / "chat_ls.json", "r", encoding="utf-8") as src, open(cache_file, "w", encoding="utf-8") as dst:
                dst.write(src.read())

            # Search by partial name
            matches = ch_mgr.search_chats("sarda", namespace="default")
            assert len(matches) == 1
            assert matches[0].visible_name == "CA PRASHANT SARDA"

            # Search by username
            matches = ch_mgr.search_chats("thehindu", namespace="default")
            assert len(matches) == 1
            assert matches[0].username == "thehindu_newspapers_pdf"

            # Search by numeric ID
            matches = ch_mgr.search_chats("752824992", namespace="default")
            assert len(matches) == 1
            assert matches[0].visible_name == "Shubham Kadam"
        finally:
            mgr.close()
