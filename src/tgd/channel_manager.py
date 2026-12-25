"""Channel cache, search, favorite, and link resolution management."""

from __future__ import annotations

import json
from pathlib import Path
import re
import time
from typing import Any

from tgd.config import ConfigManager
from tgd.tdl_client import ChatInfo, TdlClient, TdlError


# Pattern for single Telegram message link
# Examples:
# https://t.me/c/1486549322/4046
# https://t.me/mychannel/123
MSG_LINK_PATTERN = re.compile(
    r"(?:https?://)?t\.me/(?:c/(\d+)|([a-zA-Z0-9_]+))/(\d+)/?"
)

# Pattern for channel / chat link
# Examples:
# https://t.me/caprashantsarda
# https://t.me/joinchat/...
# t.me/caprashantsarda
CHAT_LINK_PATTERN = re.compile(
    r"(?:https?://)?t\.me/([a-zA-Z0-9_]+)/?"
)


class ChannelManager:
    """Manages chat caching, resolution, favorites, recents, and fuzzy searching."""

    def __init__(self, tdl_client: TdlClient, config_manager: ConfigManager) -> None:
        self.tdl_client = tdl_client
        self.config_manager = config_manager
        self.cache_ttl_seconds = 24 * 3600  # 24 hours

    def _get_cache_file(self, namespace: str) -> Path:
        return self.config_manager.cache_dir / f"channels_{namespace}.json"

    def get_chats(self, namespace: str, force_refresh: bool = False) -> list[ChatInfo]:
        """Get chats for namespace from cache if fresh, otherwise fetch from tdl."""
        cache_file = self._get_cache_file(namespace)
        if not force_refresh and cache_file.is_file():
            try:
                mtime = cache_file.stat().st_mtime
                if time.time() - mtime < self.cache_ttl_seconds:
                    with open(cache_file, "r", encoding="utf-8") as f:
                        data = json.load(f)
                    if isinstance(data, list):
                        return [
                            ChatInfo(
                                id=c["id"],
                                type=c.get("type", "channel"),
                                visible_name=c.get("visible_name", ""),
                                username=c.get("username", ""),
                            )
                            for c in data
                            if "id" in c
                        ]
            except Exception:
                pass

        # Fetch fresh chats
        chats = self.tdl_client.list_chats(namespace=namespace)
        # Save to cache
        cache_data = [
            {
                "id": c.id,
                "type": c.type,
                "visible_name": c.visible_name,
                "username": c.username,
            }
            for c in chats
        ]
        self.config_manager.save_json_safe(cache_file, cache_data)
        return chats

    def get_home_channels(self, namespace: str) -> list[tuple[ChatInfo, bool]]:
        """Return up to 9 channels combining ★ favorites first, then recents.

        Returns list of (ChatInfo, is_favorite).
        """
        all_chats = {str(c.id): c for c in self.get_chats(namespace)}
        favs = self.config_manager.get_favorites()
        recents = self.config_manager.get_recents()

        results: list[tuple[ChatInfo, bool]] = []
        seen_ids: set[str] = set()

        # 1. Add favorites
        for f in favs:
            cid_str = str(f.get("id"))
            if cid_str not in seen_ids:
                seen_ids.add(cid_str)
                chat = all_chats.get(
                    cid_str,
                    ChatInfo(
                        id=f.get("id", 0),
                        type=f.get("type", "channel"),
                        visible_name=f.get("visible_name", ""),
                        username=f.get("username", ""),
                    ),
                )
                results.append((chat, True))
                if len(results) >= 9:
                    return results

        # 2. Add recents
        for r in recents:
            cid_str = str(r.get("id"))
            if cid_str not in seen_ids:
                seen_ids.add(cid_str)
                chat = all_chats.get(
                    cid_str,
                    ChatInfo(
                        id=r.get("id", 0),
                        type=r.get("type", "channel"),
                        visible_name=r.get("visible_name", ""),
                        username=r.get("username", ""),
                    ),
                )
                results.append((chat, False))
                if len(results) >= 9:
                    break

        return results

    def search_chats(self, query: str, namespace: str) -> list[ChatInfo]:
        """Fuzzy/substring search chats by name, username, or id."""
        q = query.strip().lower()
        if not q:
            return []
        all_chats = self.get_chats(namespace)
        matched: list[ChatInfo] = []

        for c in all_chats:
            name_l = (c.visible_name or "").lower()
            user_l = (c.username or "").lower()
            id_s = str(c.id)

            if q in name_l or q in user_l or q in id_s:
                matched.append(c)

        return matched

    def resolve_channel(self, input_str: str, namespace: str) -> tuple[ChatInfo | None, str | None]:
        """Resolve an arbitrary user input into either a ChatInfo or a single message URL.

        Returns (ChatInfo, None) if resolved to channel, or (None, msg_url) if single message link.
        """
        s = input_str.strip()
        if not s:
            return None, None

        # Check for single message link
        msg_match = MSG_LINK_PATTERN.match(s)
        if msg_match:
            # Matches single message link
            if not s.startswith("http"):
                s = f"https://{s}"
            return None, s

        all_chats = self.get_chats(namespace)

        # Check if direct numeric ID
        clean_num = s.lstrip("-")
        if clean_num.isdigit():
            target_id = int(s)
            for c in all_chats:
                if c.id == target_id or abs(c.id) == abs(target_id):
                    return c, None
            # Channel not in cached list but user provided direct ID
            return ChatInfo(id=target_id, type="channel", visible_name=f"Chat {target_id}"), None

        # Check if username or t.me link
        user_match = CHAT_LINK_PATTERN.match(s)
        username = user_match.group(1) if user_match else s.lstrip("@")
        username_l = username.lower()

        for c in all_chats:
            if c.username and c.username.lower() == username_l:
                return c, None

        # Fallback to direct ChatInfo with username
        return ChatInfo(id=0, type="channel", visible_name=f"@{username}", username=username), None

    def toggle_favorite(self, chat: ChatInfo) -> bool:
        """Toggle favorite status of a chat."""
        chat_dict = {
            "id": chat.id,
            "visible_name": chat.visible_name,
            "username": chat.username,
            "type": chat.type,
        }
        return self.config_manager.toggle_favorite(chat_dict)

    def record_recent(self, chat: ChatInfo) -> None:
        """Record chat visit in recents."""
        chat_dict = {
            "id": chat.id,
            "visible_name": chat.visible_name,
            "username": chat.username,
            "type": chat.type,
        }
        self.config_manager.record_recent(chat_dict)

    def check_old_wrapper_favorites(self) -> list[dict[str, Any]]:
        """Check if earlier tdl wrapper exists and has saved favorite channels."""
        old_data = Path(__file__).resolve().parents[3] / "tdl" / "data"
        found: list[dict[str, Any]] = []
        if old_data.is_dir():
            # Check presets or accounts or jobs
            for json_file in old_data.glob("*.json"):
                try:
                    with open(json_file, "r", encoding="utf-8") as f:
                        content = json.load(f)
                    if isinstance(content, dict):
                        # If presets had channels
                        presets = content.get("presets", {})
                        if isinstance(presets, dict):
                            for k, v in presets.items():
                                if isinstance(v, dict) and "chat" in v:
                                    found.append({"visible_name": k, "id": v.get("chat")})
                except Exception:
                    pass
        return found
