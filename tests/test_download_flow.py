"""Tests for download flow selection parsing and filter expressions."""

from pathlib import Path
import tempfile
import pytest

from tgd.config import ConfigManager
from tgd.download_flow import DownloadFlow, parse_selection_string
from tgd.tdl_client import ChatInfo, TdlClient


def test_parse_selection_string() -> None:
    # Single and comma
    assert parse_selection_string("1, 3, 5", 10) == {1, 3, 5}
    # Range
    assert parse_selection_string("2-5", 10) == {2, 3, 4, 5}
    # Mixed comma and range
    assert parse_selection_string("1, 3, 5-8, 10", 10) == {1, 3, 5, 6, 7, 8, 10}
    # Out of bounds ignored
    assert parse_selection_string("1, 15", 10) == {1}
    # Empty
    assert parse_selection_string("", 10) == set()


def test_build_filter_expression() -> None:
    with tempfile.TemporaryDirectory() as tmp_dir:
        mgr = ConfigManager(data_dir=Path(tmp_dir))
        try:
            client = TdlClient(config_manager=mgr)
            flow = DownloadFlow(tdl_client=client, config_manager=mgr)

            # ID min and max
            expr = flow._build_filter_expression(date_from="", date_to="", id_min=100, id_max=500)
            assert "ID >= 100" in expr
            assert "ID <= 500" in expr

            # Date range
            expr_date = flow._build_filter_expression(date_from="2026-01-01", date_to="2026-01-02", id_min=None, id_max=None)
            assert "Date >=" in expr_date
            assert "Date <=" in expr_date
        finally:
            mgr.close()
