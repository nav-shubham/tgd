"""Configuration and persistent data management for tgd."""

from __future__ import annotations

import json
import logging
import os
from pathlib import Path
import re
import sys
import tempfile
import time
from typing import Any

# Primary data and shared paths (relative to project location on the shared drive)
PROJECT_ROOT = Path(__file__).resolve().parents[2]
_DRIVE_ROOT = PROJECT_ROOT.parents[1]
DEFAULT_DATA_DIR = _DRIVE_ROOT / "tgd_data"
DEFAULT_DOWNLOAD_ROOT_REL = "../../downloads/Telegram"
DEFAULT_DOWNLOAD_ROOT = (PROJECT_ROOT / DEFAULT_DOWNLOAD_ROOT_REL).resolve()
TDL_STORAGE_BASE_DIR = PROJECT_ROOT / "data" / "tdl"
WINDOWS_ABS_PATH_RE = re.compile(r"^[a-zA-Z]:[\\/]")


def get_os_name() -> str:
    """Return canonical OS folder name used for per-OS tdl storage."""
    return "windows" if sys.platform == "win32" else "linux"


def get_tdl_storage_dir(os_name: str | None = None) -> Path:
    """Return the per-OS tdl bolt storage directory inside the project."""
    target_os = os_name or get_os_name()
    return TDL_STORAGE_BASE_DIR / target_os


def is_on_shared_drive(path: Path) -> bool:
    """Return True if path resides on the same drive/mount root as the project."""
    try:
        resolved = path.resolve()
        drive_root = _DRIVE_ROOT.resolve()
        resolved.relative_to(drive_root)
        return True
    except (ValueError, OSError):
        return False


def _find_case_insensitive_path(base: Path, parts: list[str]) -> Path:
    """Resolve child path components matching existing on-disk casing when possible."""
    current = base
    for part in parts:
        exact = current / part
        if exact.exists():
            current = exact
            continue
        matched: Path | None = None
        if current.is_dir():
            part_l = part.lower()
            try:
                for entry in current.iterdir():
                    if entry.name.lower() == part_l:
                        matched = entry
                        break
            except OSError:
                pass
        current = matched if matched is not None else exact
    return current


def resolve_download_root(raw_path: str | Path | None) -> Path:
    """Resolve a stored download_root (project-relative POSIX or absolute) to a local Path."""
    if not raw_path or not str(raw_path).strip():
        return DEFAULT_DOWNLOAD_ROOT

    raw_str = str(raw_path).strip()

    # Handle legacy Windows drive-letter paths when running on Linux
    if sys.platform != "win32" and WINDOWS_ABS_PATH_RE.match(raw_str):
        rel_part = WINDOWS_ABS_PATH_RE.sub("", raw_str).replace("\\", "/")
        parts = [p for p in rel_part.split("/") if p]
        return _find_case_insensitive_path(_DRIVE_ROOT, parts)

    p = Path(raw_str).expanduser()
    if p.is_absolute():
        return p
    return (PROJECT_ROOT / p).resolve()


def format_download_root_for_config(path: str | Path) -> str:
    """Format a download root path relative to PROJECT_ROOT with POSIX slashes when on the same drive."""
    target = resolve_download_root(path).resolve()
    try:
        rel = os.path.relpath(target, PROJECT_ROOT.resolve())
        return Path(rel).as_posix()
    except ValueError:
        return str(target)

RESERVED_WINDOWS_NAMES = {
    "CON", "PRN", "AUX", "NUL",
    "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"
}

INVALID_CHARS_REGEX = re.compile(r'[<>:"/\\|?*\x00-\x1f]')


def sanitize_filename(name: str, max_length: int = 150) -> str:
    """Sanitize a string for safe use as a Windows file or directory name."""
    if not name:
        return "unnamed"
    cleaned = INVALID_CHARS_REGEX.sub("_", name)
    cleaned = cleaned.strip(". ")
    base = cleaned.upper().split(".")[0]
    if base in RESERVED_WINDOWS_NAMES:
        cleaned = f"_{cleaned}"
    if len(cleaned) > max_length:
        cleaned = cleaned[:max_length].rstrip(". ")
    return cleaned or "unnamed"


def to_windows_long_path(path: Path | str) -> str:
    """Convert path to extended-length Windows path if needed."""
    p_str = os.path.abspath(str(path))
    if sys.platform == "win32" and len(p_str) >= 240 and not p_str.startswith("\\\\?\\"):
        return f"\\\\?\\{p_str}"
    return p_str


class ConfigManager:
    """Manages all app configurations, caches, favorites, and histories in tgd_data."""

    def __init__(self, data_dir: Path | None = None) -> None:
        self.data_dir = data_dir or DEFAULT_DATA_DIR
        self.backups_dir = self.data_dir / "backups"
        self.cache_dir = self.data_dir / "cache"
        self.exports_dir = self.data_dir / "exports"
        self.logs_dir = self.data_dir / "logs"

        self.config_file = self.data_dir / "config.json"
        self.favorites_file = self.data_dir / "favorites.json"
        self.recents_file = self.data_dir / "recents.json"
        self.history_file = self.data_dir / "channel_history.json"
        self.failed_file = self.data_dir / "failed_downloads.json"
        self.log_file = self.logs_dir / "tgd.log"
        self._log_handler: logging.Handler | None = None

        self.ensure_directories()
        self._setup_logging()

    def close(self) -> None:
        """Close open log handlers to allow clean directory cleanup on Windows."""
        if self._log_handler:
            logger = logging.getLogger("tgd")
            logger.removeHandler(self._log_handler)
            self._log_handler.close()
            self._log_handler = None

    def ensure_directories(self) -> None:
        """Create necessary data subdirectories."""
        for d in (self.data_dir, self.backups_dir, self.cache_dir, self.exports_dir, self.logs_dir):
            try:
                d.mkdir(parents=True, exist_ok=True)
            except Exception as e:
                # If shared drive is not available, fallback to local directory as ultimate safeguard
                if not d.exists():
                    fallback = Path.cwd() / "tgd_data"
                    fallback.mkdir(parents=True, exist_ok=True)
                    self.data_dir = fallback

    def _setup_logging(self) -> None:
        """Initialize logger to append to log_file."""
        logger = logging.getLogger("tgd")
        logger.setLevel(logging.DEBUG)
        if not self._log_handler:
            try:
                fh = logging.FileHandler(self.log_file, encoding="utf-8")
                fmt = logging.Formatter("[%(asctime)s] [%(levelname)s] %(message)s")
                fh.setFormatter(fmt)
                logger.addHandler(fh)
                self._log_handler = fh
            except Exception:
                pass

    def load_json_safe(self, file_path: Path, default: Any) -> Any:
        """Load JSON safely. If corrupt, rename to .bad and return default."""
        if not file_path.is_file():
            return default
        try:
            with open(file_path, "r", encoding="utf-8") as f:
                return json.load(f)
        except Exception as e:
            logger = logging.getLogger("tgd")
            logger.warning(f"Corrupt JSON file {file_path}: {e}. Renaming to .bad")
            bad_path = file_path.with_name(f"{file_path.name}.bad_{int(time.time())}")
            try:
                if file_path.exists():
                    file_path.rename(bad_path)
            except Exception:
                pass
            return default

    def save_json_safe(self, file_path: Path, data: Any) -> bool:
        """Save JSON safely using an atomic temporary file."""
        try:
            file_path.parent.mkdir(parents=True, exist_ok=True)
            temp_file = file_path.with_suffix(f".tmp_{int(time.time()*1000)}")
            with open(temp_file, "w", encoding="utf-8") as f:
                json.dump(data, f, indent=2, ensure_ascii=False)
            temp_file.replace(file_path)
            return True
        except Exception as e:
            logger = logging.getLogger("tgd")
            logger.error(f"Failed to save JSON to {file_path}: {e}")
            return False

    # --- Config ---
    def get_config(self) -> dict[str, Any]:
        default = {
            "download_root": DEFAULT_DOWNLOAD_ROOT_REL,
            "last_namespace": "default",
            "auto_backup": True,
            "last_backup_date": "",
            "warned_backup_credentials": False,
        }
        data = self.load_json_safe(self.config_file, default)
        if not isinstance(data, dict):
            return default
        return {**default, **data}

    def get_download_root(self) -> Path:
        """Return the resolved local Path for the configured download_root."""
        cfg = self.get_config()
        return resolve_download_root(cfg.get("download_root", DEFAULT_DOWNLOAD_ROOT_REL))

    def update_config(self, **kwargs: Any) -> None:
        cfg = self.get_config()
        cfg.update(kwargs)
        self.save_json_safe(self.config_file, cfg)

    # --- Favorites ---
    def get_favorites(self) -> list[dict[str, Any]]:
        favs = self.load_json_safe(self.favorites_file, [])
        return favs if isinstance(favs, list) else []

    def save_favorites(self, favs: list[dict[str, Any]]) -> None:
        self.save_json_safe(self.favorites_file, favs)

    def is_favorite(self, chat_id: int | str) -> bool:
        cid_str = str(chat_id)
        return any(str(f.get("id")) == cid_str for f in self.get_favorites())

    def toggle_favorite(self, chat: dict[str, Any]) -> bool:
        """Toggle favorite. Returns True if now favorite, False if removed."""
        favs = self.get_favorites()
        cid_str = str(chat.get("id"))
        existing = [f for f in favs if str(f.get("id")) == cid_str]
        if existing:
            favs = [f for f in favs if str(f.get("id")) != cid_str]
            self.save_favorites(favs)
            return False
        else:
            favs.append({
                "id": chat.get("id"),
                "visible_name": chat.get("visible_name", ""),
                "username": chat.get("username", ""),
                "type": chat.get("type", "channel"),
            })
            self.save_favorites(favs)
            return True

    # --- Recents ---
    def get_recents(self) -> list[dict[str, Any]]:
        recents = self.load_json_safe(self.recents_file, [])
        return recents if isinstance(recents, list) else []

    def record_recent(self, chat: dict[str, Any]) -> None:
        recents = self.get_recents()
        cid_str = str(chat.get("id"))
        # Remove if already in list
        recents = [r for r in recents if str(r.get("id")) != cid_str]
        # Insert at beginning
        recents.insert(0, {
            "id": chat.get("id"),
            "visible_name": chat.get("visible_name", ""),
            "username": chat.get("username", ""),
            "type": chat.get("type", "channel"),
            "timestamp": time.time(),
        })
        # Keep top 20
        self.save_json_safe(self.recents_file, recents[:20])

    # --- Channel History / Preferences ---
    def get_channel_history(self, chat_id: int | str) -> dict[str, Any]:
        """Get remembered settings for a channel (mode, N, filters)."""
        history = self.load_json_safe(self.history_file, {})
        cid_str = str(chat_id)
        default_hist = {
            "mode": 1,  # 1 = Latest N, 2 = Browse & pick, 3 = Everything
            "count": 20,
            "filter_type": "All",  # All, Video, Audio, PDF-Docs, Images, Archives
            "date_from": "",
            "date_to": "",
            "id_min": None,
            "id_max": None,
        }
        if isinstance(history, dict) and cid_str in history:
            return {**default_hist, **history[cid_str]}
        return default_hist

    def save_channel_history(self, chat_id: int | str, data: dict[str, Any]) -> None:
        history = self.load_json_safe(self.history_file, {})
        if not isinstance(history, dict):
            history = {}
        cid_str = str(chat_id)
        current = self.get_channel_history(chat_id)
        current.update(data)
        history[cid_str] = current
        self.save_json_safe(self.history_file, history)

    # --- Failed Downloads ---
    def get_failed_downloads(self) -> list[dict[str, Any]]:
        fails = self.load_json_safe(self.failed_file, [])
        return fails if isinstance(fails, list) else []

    def save_failed_downloads(self, fails: list[dict[str, Any]]) -> None:
        self.save_json_safe(self.failed_file, fails)

    def clear_failed_downloads(self) -> None:
        self.save_json_safe(self.failed_file, [])
