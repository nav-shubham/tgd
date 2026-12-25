"""Access layer for tdl CLI.

All tdl calls, flag validations, process executions, error mappings,
locking safeguards, and retries are strictly contained in this module.
Validated against tdl v0.20.4.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime
import json
import logging
import os
from pathlib import Path
import queue
import re
import shutil
import subprocess
import sys
import threading
import time
from typing import Any, Callable

from tgd.config import ConfigManager, get_tdl_storage_dir, sanitize_filename

logger = logging.getLogger("tgd")

# Default tdl download filename template preserving filenamify for Windows-safe names
FILENAME_TEMPLATE = "{{ .DialogID }}_{{ .MessageID }}_{{ filenamify .FileName }}"

# Namespace concurrency locks to prevent DB collision
_NAMESPACE_LOCKS: dict[str, threading.Lock] = {}
_LOCKS_MUTEX = threading.Lock()


def _get_namespace_lock(namespace: str) -> threading.Lock:
    with _LOCKS_MUTEX:
        if namespace not in _NAMESPACE_LOCKS:
            _NAMESPACE_LOCKS[namespace] = threading.Lock()
        return _NAMESPACE_LOCKS[namespace]


class TdlError(Exception):
    """Clean, user-friendly exception with plain-English message and recommended fix."""

    def __init__(self, message: str, fix: str = "", raw_output: str = "") -> None:
        super().__init__(message)
        self.message = message
        self.fix = fix
        self.raw_output = raw_output

    def __str__(self) -> str:
        if self.fix:
            return f"{self.message}\n  -> Fix: {self.fix}"
        return self.message


@dataclass
class ChatInfo:
    id: int
    type: str  # "channel", "group", "private"
    visible_name: str
    username: str = ""

    @property
    def display_name(self) -> str:
        if self.visible_name:
            if self.username and self.username != "-":
                return f"{self.visible_name} (@{self.username})"
            return self.visible_name
        if self.username and self.username != "-":
            return f"@{self.username}"
        return f"Chat_{self.id}"


@dataclass
class ExportMessage:
    id: int
    file_name: str
    size: int = 0
    date_ts: int = 0
    media_type: str = "Unknown"  # "Video", "Audio", "PDF-Docs", "Images", "Archives", "Unknown"
    text: str = ""
    raw: dict[str, Any] = field(default_factory=dict)

    @property
    def date_str(self) -> str:
        if not self.date_ts:
            return "-"
        try:
            return datetime.fromtimestamp(self.date_ts).strftime("%Y-%m-%d %H:%M")
        except Exception:
            return "-"

    @property
    def size_str(self) -> str:
        if not self.size or self.size <= 0:
            return "-"
        size_f = float(self.size)
        for unit in ["B", "KB", "MB", "GB", "TB"]:
            if size_f < 1024.0:
                return f"{size_f:.1f} {unit}" if unit != "B" else f"{int(size_f)} B"
            size_f /= 1024.0
        return f"{size_f:.1f} PB"


@dataclass
class DownloadSummary:
    total: int = 0
    downloaded: int = 0
    skipped: int = 0
    failed: int = 0
    failed_items: list[dict[str, Any]] = field(default_factory=list)


def parse_media_type(mime: str, filename: str) -> str:
    """Classify file type into one of the user-facing categories."""
    ext = Path(filename).suffix.lower().lstrip(".")
    mime_l = (mime or "").lower()

    if ext in {"mp4", "mkv", "mov", "avi", "webm", "ts", "flv", "m4v"} or "video/" in mime_l:
        return "Video"
    if ext in {"mp3", "m4a", "flac", "wav", "ogg", "aac", "opus"} or "audio/" in mime_l:
        return "Audio"
    if ext in {"pdf", "epub", "mobi", "doc", "docx", "ppt", "pptx", "xls", "xlsx", "txt"} or "pdf" in mime_l:
        return "PDF-Docs"
    if ext in {"jpg", "jpeg", "png", "webp", "gif", "bmp", "svg"} or "image/" in mime_l:
        return "Images"
    if ext in {"zip", "rar", "7z", "tar", "gz", "bz2", "xz"} or "zip" in mime_l:
        return "Archives"
    return "Other"


class TdlClient:
    """Manages interaction with the tdl binary."""

    def __init__(self, config_manager: ConfigManager | None = None, storage_dir: Path | None = None) -> None:
        self.config_manager = config_manager or ConfigManager()
        self.tdl_bin = self._find_tdl_bin()
        self.storage_dir = (storage_dir or get_tdl_storage_dir()).resolve()
        self.tdl_log_path = self._find_tdl_log_path()

    def _find_tdl_log_path(self) -> Path:
        """Locate tdl's latest.log file."""
        return Path.home() / ".tdl" / "log" / "latest.log"

    def storage_args(self) -> list[str]:
        """Return global --storage flag targeting the current OS bolt storage."""
        self.storage_dir.mkdir(parents=True, exist_ok=True)
        return ["--storage", f"type=bolt,path={self.storage_dir.as_posix()}"]

    def _find_tdl_bin(self) -> str:
        found = shutil.which("tdl")
        if found:
            return found
        # Common install paths (cross-platform)
        candidates = [
            Path.home() / ".local" / "bin" / "tdl",
            Path.home() / "go" / "bin" / "tdl",
        ]
        if sys.platform == "win32":
            candidates.extend([
                Path.home() / ".local" / "bin" / "tdl.exe",
                Path.home() / "go" / "bin" / "tdl.exe",
                Path("C:/Program Files/tdl/tdl.exe"),
            ])
        for c in candidates:
            if c.is_file():
                return str(c)
        return "tdl"

    def is_available(self) -> bool:
        try:
            res = subprocess.run([self.tdl_bin, "version"], capture_output=True, text=True, timeout=5)
            return res.returncode == 0
        except Exception:
            return False

    def get_version(self) -> str:
        try:
            res = subprocess.run([self.tdl_bin, "version"], capture_output=True, text=True, timeout=5)
            if res.returncode == 0:
                for line in res.stdout.splitlines():
                    if "Version:" in line:
                        return line.split("Version:", 1)[1].strip()
                return res.stdout.strip().splitlines()[0]
        except Exception as e:
            logger.error(f"Failed to get tdl version: {e}")
        return "unknown"

    def _map_error(self, stderr: str, stdout: str, namespace: str) -> TdlError:
        combined = f"{stderr}\n{stdout}"
        logger.warning(f"tdl execution failed: {combined}")

        # Database locked
        if "database is used by another process" in combined or "resource temporarily unavailable" in combined:
            return TdlError(
                f"Storage locked for namespace '{namespace}'.",
                fix=f"Close any other terminal or download running on account '{namespace}'.",
                raw_output=combined
            )

        # Flood wait
        flood_match = re.search(r"FLOOD_WAIT_(\d+)", combined, re.IGNORECASE)
        if flood_match:
            sec = int(flood_match.group(1))
            return TdlError(
                f"Telegram rate limit reached (FLOOD_WAIT_{sec}).",
                fix=f"Wait {sec} seconds before trying again.",
                raw_output=combined
            )

        # Not logged in
        if "not login" in combined.lower() or "unauthorized" in combined.lower() or "session does not exist" in combined.lower():
            return TdlError(
                f"Account '{namespace}' is not logged in.",
                fix=f"Run login from the accounts menu ('a') to authorize tdl.",
                raw_output=combined
            )

        # Network errors
        if any(w in combined.lower() for w in ["connection reset", "no such host", "i/o timeout", "network is unreachable", "handshake failure"]):
            return TdlError(
                "Network connection to Telegram failed.",
                fix="Check your internet connection or proxy settings.",
                raw_output=combined
            )

        # Invalid chat / permission
        if any(w in combined.lower() for w in ["chat not found", "channel_invalid", "user_not_participant", "chat_admin_required"]):
            return TdlError(
                "Channel or chat not accessible.",
                fix="Make sure you have joined the channel in your Telegram app, or verify the channel ID.",
                raw_output=combined
            )

        # Fallback generic error
        lines = [line.strip() for line in combined.splitlines() if line.strip() and not line.startswith("WARN:")]
        clean_msg = lines[-1] if lines else "tdl command failed with unknown error."
        return TdlError(
            clean_msg,
            fix=f"Check tgd logs in {self.config_manager.log_file} for details.",
            raw_output=combined,
        )

    def run_command(
        self,
        args: list[str],
        namespace: str = "default",
        timeout: int | None = None,
        max_retries: int = 3,
        on_flood_wait: Callable[[int], None] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        """Run a tdl command safely with namespace locking, flood_wait handling, and error mapping."""
        lock = _get_namespace_lock(namespace)
        with lock:
            storage_prefix = [] if "--storage" in args else self.storage_args()
            full_cmd = [self.tdl_bin] + storage_prefix + args
            cmd_str = " ".join(full_cmd)
            logger.info(f"Executing: {cmd_str}")

            attempt = 0
            while attempt < max_retries:
                attempt += 1
                try:
                    res = subprocess.run(
                        full_cmd,
                        capture_output=True,
                        text=True,
                        encoding="utf-8",
                        errors="replace",
                        timeout=timeout,
                    )
                    if res.returncode == 0:
                        return res

                    # Check for FLOOD_WAIT
                    flood_match = re.search(r"FLOOD_WAIT_(\d+)", f"{res.stderr}\n{res.stdout}", re.IGNORECASE)
                    if flood_match:
                        sec = int(flood_match.group(1))
                        if on_flood_wait:
                            on_flood_wait(sec)
                        else:
                            time.sleep(sec + 1)
                        continue

                    # If not flood wait, analyze error
                    err = self._map_error(res.stderr, res.stdout, namespace)
                    raise err

                except subprocess.TimeoutExpired:
                    raise TdlError(
                        f"tdl command timed out after {timeout} seconds.",
                        fix="The operation took too long. Check your network connection and retry."
                    )
                except TdlError:
                    raise
                except Exception as e:
                    logger.exception(f"Unexpected error executing {cmd_str}: {e}")
                    raise TdlError(f"System error running tdl: {e}", fix="Verify tdl installation.")

            raise TdlError("Command failed after retrying.", fix="Check network connection and tdl logs.")

    def list_chats(self, namespace: str = "default") -> list[ChatInfo]:
        """Fetch list of user chats from Telegram via `tdl chat ls -o json -n <ns>`."""
        res = self.run_command(["chat", "ls", "-o", "json", "-n", namespace], namespace=namespace, timeout=60)
        try:
            data = json.loads(res.stdout)
        except Exception as e:
            logger.error(f"Failed to parse chat ls JSON output: {e}\nRaw output: {res.stdout[:500]}")
            raise TdlError("Invalid JSON returned by tdl chat ls.", fix="Run 'r' to refresh chats again.")

        if not isinstance(data, list):
            return []

        chats: list[ChatInfo] = []
        for item in data:
            if not isinstance(item, dict):
                continue
            cid = item.get("id")
            if cid is None:
                continue
            ctype = str(item.get("type", "channel"))
            name = str(item.get("visible_name") or "")
            username = str(item.get("username") or "")
            chats.append(ChatInfo(id=cid, type=ctype, visible_name=name, username=username))
        return chats

    def export_chat(
        self,
        chat: str | int,
        count: int = 50,
        raw: bool = True,
        with_content: bool = True,
        filter_expr: str = "",
        namespace: str = "default",
        export_type: str = "last",
    ) -> tuple[Path, list[ExportMessage]]:
        """Export messages from a chat to a JSON file and parse into ExportMessage objects."""
        out_file = self.config_manager.exports_dir / f"export_{sanitize_filename(str(chat))}_{int(time.time())}.json"
        args = [
            "chat", "export",
            "-c", str(chat),
            "-T", export_type,
            "-i", str(count),
            "-o", str(out_file),
            "-n", namespace,
        ]
        if raw:
            args.append("--raw")
        if with_content:
            args.append("--with-content")
        if filter_expr:
            args.extend(["-f", filter_expr])

        self.run_command(args, namespace=namespace, timeout=120)

        if not out_file.is_file():
            raise TdlError(f"Export output file was not created: {out_file}", fix="Try exporting with a smaller count.")

        messages = self.parse_export_file(out_file)
        return out_file, messages

    def parse_export_file(self, export_file: Path) -> list[ExportMessage]:
        """Safely parse an exported JSON file into ExportMessage objects."""
        try:
            with open(export_file, "r", encoding="utf-8", errors="replace") as f:
                data = json.load(f)
        except Exception as e:
            logger.error(f"Failed to parse export file {export_file}: {e}")
            return []

        raw_msgs = data.get("messages", [])
        if not isinstance(raw_msgs, list):
            return []

        result: list[ExportMessage] = []
        for m in raw_msgs:
            if not isinstance(m, dict):
                continue
            mid = m.get("id", 0)
            file_name = m.get("file", "")
            date_ts = m.get("date", 0)
            text = m.get("text", "")
            raw = m.get("raw") or {}

            # Extract details from raw Telegram MTProto structure if available
            size = 0
            mime = ""
            if isinstance(raw, dict):
                if not date_ts:
                    date_ts = raw.get("Date", 0)
                if not text:
                    text = raw.get("Message", "")
                media = raw.get("Media") or {}
                if isinstance(media, dict):
                    doc = media.get("Document") or {}
                    if isinstance(doc, dict):
                        size = doc.get("Size", 0)
                        mime = doc.get("MimeType", "")
                        attrs = doc.get("Attributes") or []
                        if isinstance(attrs, list):
                            for a in attrs:
                                if isinstance(a, dict) and "FileName" in a and not file_name:
                                    file_name = a["FileName"]

            # Fallback filename if empty
            if not file_name:
                if mime:
                    ext = mime.split("/")[-1]
                    file_name = f"message_{mid}.{ext}"
                else:
                    file_name = f"message_{mid}"

            mtype = parse_media_type(mime, file_name)
            result.append(
                ExportMessage(
                    id=mid,
                    file_name=file_name,
                    size=size,
                    date_ts=date_ts,
                    media_type=mtype,
                    text=text,
                    raw=raw,
                )
            )
        return result

    def write_filtered_export(self, original_export: Path, selected_ids: set[int]) -> Path:
        """Create a filtered export JSON containing only the selected message IDs."""
        with open(original_export, "r", encoding="utf-8") as f:
            data = json.load(f)

        chat_id = data.get("id")
        orig_msgs = data.get("messages", [])
        filtered_msgs = [m for m in orig_msgs if isinstance(m, dict) and m.get("id") in selected_ids]

        filtered_path = self.config_manager.exports_dir / f"job_{sanitize_filename(str(chat_id))}_{int(time.time())}.json"
        filtered_data = {
            "id": chat_id,
            "messages": filtered_msgs,
        }
        with open(filtered_path, "w", encoding="utf-8") as f:
            json.dump(filtered_data, f, ensure_ascii=False)
        return filtered_path

    def _get_tdl_log_offset(self) -> int:
        """Return current byte size of tdl's latest.log, or 0 if unavailable."""
        try:
            if self.tdl_log_path.is_file():
                return self.tdl_log_path.stat().st_size
        except OSError:
            pass
        return 0

    def _read_tdl_log_since(self, offset: int) -> str:
        """Read text appended to tdl's latest.log since byte offset."""
        try:
            if not self.tdl_log_path.is_file():
                return ""
            size = self.tdl_log_path.stat().st_size
            if size <= offset:
                return ""
            with open(self.tdl_log_path, "r", encoding="utf-8", errors="replace") as f:
                f.seek(offset)
                return f.read()
        except OSError:
            return ""

    def build_dl_command(
        self,
        export_file: Path | None = None,
        url: str | None = None,
        dest_dir: Path | None = None,
        namespace: str = "default",
        skip_same: bool = True,
        resume: bool = True,
        include_exts: list[str] | None = None,
        exclude_exts: list[str] | None = None,
        takeout: bool = False,
        template: str = FILENAME_TEMPLATE,
    ) -> list[str]:
        """Construct the exact tdl dl command line arguments."""
        args = [self.tdl_bin] + self.storage_args() + ["dl", "-n", namespace]
        if dest_dir:
            args.extend(["-d", str(dest_dir)])
        if template:
            args.extend(["--template", template])
        if export_file:
            args.extend(["-f", str(export_file)])
        if url:
            args.extend(["-u", url])
        if skip_same:
            args.append("--skip-same")
        if resume:
            args.append("--continue")
        if include_exts:
            args.extend(["-i", ",".join(include_exts)])
        if exclude_exts:
            args.extend(["-e", ",".join(exclude_exts)])
        if takeout:
            args.append("--takeout")
        return args

    def download_stream(
        self,
        cmd_args: list[str],
        namespace: str = "default",
        max_retries: int = 3,
        on_flood_wait: Callable[[int], None] | None = None,
    ) -> DownloadSummary:
        """Stream download progress live to stdout and retry on failure."""
        lock = _get_namespace_lock(namespace)
        summary = DownloadSummary()
        current_cmd = list(cmd_args)
        cdn_fallback_used = False

        with lock:
            attempt = 0
            while attempt < max_retries:
                attempt += 1
                logger.info(f"Download attempt {attempt}/{max_retries}: {' '.join(current_cmd)}")
                log_offset = self._get_tdl_log_offset()

                try:
                    # Stream live output to user terminal via reader thread so stalled CDN redirects can be detected
                    proc = subprocess.Popen(
                        current_cmd,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.STDOUT,
                        text=True,
                        encoding="utf-8",
                        errors="replace",
                        bufsize=1,
                    )

                    line_queue: queue.Queue[str | None] = queue.Queue()

                    def _pump_stdout() -> None:
                        try:
                            if proc.stdout:
                                for line in proc.stdout:
                                    line_queue.put(line)
                        finally:
                            line_queue.put(None)

                    reader = threading.Thread(target=_pump_stdout, daemon=True)
                    reader.start()

                    output_lines: list[str] = []
                    cdn_redirect_detected = False
                    last_log_check = 0.0

                    while True:
                        try:
                            item = line_queue.get(timeout=1.0)
                        except queue.Empty:
                            item = ""

                        if item is None:
                            break

                        if item:
                            sys.stdout.write(item)
                            sys.stdout.flush()
                            output_lines.append(item)

                        if not cdn_fallback_used and "--takeout" not in current_cmd:
                            now = time.monotonic()
                            if "redirect to CDN DC" in item or (now - last_log_check >= 1.0):
                                last_log_check = now
                                new_log = self._read_tdl_log_since(log_offset)
                                if "redirect to CDN DC" in item or "redirect to CDN DC" in new_log:
                                    cdn_redirect_detected = True
                                    logger.warning("Detected Telegram CDN DC redirect; switching to --takeout.")
                                    print("\n[CDN Redirect] Telegram redirected download to a CDN DC. Retrying with --takeout...")
                                    proc.terminate()
                                    try:
                                        proc.wait(timeout=3)
                                    except subprocess.TimeoutExpired:
                                        proc.kill()
                                        proc.wait()
                                    break

                    reader.join(timeout=1.0)
                    if cdn_redirect_detected:
                        cdn_fallback_used = True
                        current_cmd.append("--takeout")
                        attempt -= 1
                        continue

                    proc.wait()
                    full_output = "".join(output_lines)

                    if not cdn_fallback_used and "--takeout" not in current_cmd:
                        new_log = self._read_tdl_log_since(log_offset)
                        if "redirect to CDN DC" in full_output or "redirect to CDN DC" in new_log:
                            logger.warning("Detected Telegram CDN DC redirect; switching to --takeout.")
                            print("\n[CDN Redirect] Telegram redirected download to a CDN DC. Retrying with --takeout...")
                            cdn_fallback_used = True
                            current_cmd.append("--takeout")
                            attempt -= 1
                            continue

                    # Check for rate limit
                    flood_match = re.search(r"FLOOD_WAIT_(\d+)", full_output, re.IGNORECASE)
                    if flood_match:
                        sec = int(flood_match.group(1))
                        if on_flood_wait:
                            on_flood_wait(sec)
                        else:
                            print(f"\n[Flood Wait] Rate limited by Telegram. Waiting {sec}s...")
                            time.sleep(sec + 1)
                        continue

                    # Parse output lines for statistics
                    downloaded = 0
                    skipped = 0
                    failed = 0
                    failed_items = []

                    for line in output_lines:
                        line_l = line.lower()
                        if "done!" in line_l or "100%" in line:
                            downloaded += 1
                        elif "skip" in line_l:
                            skipped += 1
                        elif "fail" in line_l or "error" in line_l:
                            failed += 1
                            failed_items.append({"line": line.strip()})

                    if proc.returncode == 0:
                        summary.downloaded = downloaded
                        summary.skipped = skipped
                        summary.failed = failed
                        summary.total = downloaded + skipped + failed
                        summary.failed_items = failed_items
                        return summary
                    else:
                        if attempt < max_retries:
                            backoff = 2 ** attempt
                            print(f"\n[Retry] Download interrupted (code {proc.returncode}). Retrying in {backoff}s...")
                            time.sleep(backoff)
                            continue
                        else:
                            summary.failed = max(failed, 1)
                            summary.failed_items = failed_items or [{"line": full_output[-200:]}]
                            return summary

                except Exception as e:
                    logger.exception(f"Exception during download stream: {e}")
                    if attempt < max_retries:
                        time.sleep(2)
                        continue
                    raise TdlError(f"Download failed: {e}", fix="Check disk space and connection.")

        return summary

    def backup_namespace(self, dst_file: Path, namespace: str = "default") -> bool:
        """Run `tdl backup -n <ns> -d <dst>`."""
        try:
            self.run_command(["backup", "-n", namespace, "-d", str(dst_file)], namespace=namespace, timeout=60)
            return dst_file.is_file()
        except Exception as e:
            logger.error(f"Failed to backup namespace {namespace}: {e}")
            return False

    def recover_namespace(self, backup_file: Path, namespace: str = "default") -> bool:
        """Run `tdl recover -n <ns> -f <file>`."""
        try:
            self.run_command(["recover", "-n", namespace, "-f", str(backup_file)], namespace=namespace, timeout=60)
            return True
        except Exception as e:
            logger.error(f"Failed to recover namespace {namespace}: {e}")
            raise
