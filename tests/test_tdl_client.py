"""Tests for tdl_client parser, error mapping, and command building."""

import json
from pathlib import Path
import pytest

from tgd.config import ConfigManager
from tgd.tdl_client import TdlClient, TdlError, parse_media_type

FIXTURES_DIR = Path(__file__).parent / "fixtures"


def test_parse_media_type() -> None:
    assert parse_media_type("video/mp4", "lecture.mp4") == "Video"
    assert parse_media_type("audio/mpeg", "song.mp3") == "Audio"
    assert parse_media_type("application/pdf", "notes.pdf") == "PDF-Docs"
    assert parse_media_type("image/jpeg", "photo.jpg") == "Images"
    assert parse_media_type("application/zip", "bundle.zip") == "Archives"
    assert parse_media_type("application/octet-stream", "data.bin") == "Other"


def test_parse_export_simple_file() -> None:
    client = TdlClient()
    export_file = FIXTURES_DIR / "export_simple.json"
    messages = client.parse_export_file(export_file)

    assert len(messages) == 2
    assert messages[0].id == 4046
    assert messages[0].file_name == "FM Marathon Notes.pdf"
    assert messages[0].media_type == "PDF-Docs"
    assert messages[0].text == "Handwritten notes"

    assert messages[1].id == 4045
    assert messages[1].file_name == "FM MARATHON NOTES .pdf"


def test_parse_export_raw_file() -> None:
    client = TdlClient()
    export_file = FIXTURES_DIR / "export_raw.json"
    messages = client.parse_export_file(export_file)

    assert len(messages) == 3
    # Check PDF
    assert messages[0].id == 4046
    assert messages[0].size == 15460667
    assert messages[0].media_type == "PDF-Docs"
    assert messages[0].size_str == "14.7 MB"

    # Check Video
    assert messages[1].id == 4047
    assert messages[1].size == 327385906
    assert messages[1].media_type == "Video"
    assert messages[1].size_str == "312.2 MB"

    # Check Audio
    assert messages[2].id == 4048
    assert messages[2].size == 5242880
    assert messages[2].media_type == "Audio"
    assert messages[2].size_str == "5.0 MB"


def test_error_mapping() -> None:
    client = TdlClient()

    # Database lock
    err_lock = client._map_error(
        "Current database is used by another process, please terminate it first",
        "",
        "default",
    )
    assert "Storage locked" in err_lock.message

    # Flood wait
    err_flood = client._map_error("RPC error: FLOOD_WAIT_120 occurred", "", "default")
    assert "FLOOD_WAIT_120" in err_flood.message
    assert "120 seconds" in err_flood.fix

    # Not logged in
    err_login = client._map_error("Error: unauthorized, not login", "", "default")
    assert "not logged in" in err_login.message

    # Network error
    err_net = client._map_error("dial tcp: lookup api.telegram.org: no such host", "", "default")
    assert "Network connection" in err_net.message


def test_build_dl_command() -> None:
    client = TdlClient()
    cmd = client.build_dl_command(
        export_file=Path("D:/exports/test.json"),
        dest_dir=Path("D:/Downloads/Channel"),
        namespace="default",
        skip_same=True,
        resume=True,
        include_exts=["mp4", "mkv"],
    )
    assert "dl" in cmd
    assert "-n" in cmd and "default" in cmd
    assert "--skip-same" in cmd
    assert "--continue" in cmd
    assert "-i" in cmd and "mp4,mkv" in cmd
