# tgd — Fast, Robust Terminal Menu Wrapper for tdl

A lightweight, plain-text terminal wrapper around [tdl](https://github.com/iyear/tdl) designed for speed, zero friction, and error resilience.

## 10-Line Quickstart Guide

1. `tgd` — Launch the interactive home menu.
2. `1` to `9` — Instantly pick a favorite (★) or recent channel.
3. `<Enter>` — Accept default download mode and confirm (repeat downloads take only 3 keypresses: `1` -> `<Enter>` -> `<Enter>`).
4. `/keyword` — Type-to-filter fuzzy search across all joined Telegram channels.
5. `* <#>` — Toggle channel favorite status.
6. `r` — Refresh joined channels cache (auto-refreshed every 24 hours).
7. `a` — Switch Telegram account / namespace or login to a new account.
8. `tgd https://t.me/.../...` — Instantly download any single message link.
9. `tgd -c <channel> --latest 20 --type video` — Direct non-interactive CLI download.
10. `tgd --doctor` — Inspect tdl binary, namespaces, cache, and health status.

## Key Features

- **No Breakage**: All tdl calls are consolidated in `tdl_client.py` using only verified flags (`tdl v0.20.4`).
- **Namespace Locking**: Concurrency guards prevent "database is used by another process" collisions.
- **Auto-Retries**: 3x exponential backoff on interruptions and live countdown on Telegram `FLOOD_WAIT`.
- **PC Format Resilience**: All app data stored on `D:\tgd_data` (never `C:`), with daily auto-backups and 1-click restore.
- **Windows-Safe**: Long paths (`\\?\`) and invalid filename characters (`:`, `*`, `?`, etc.) sanitized automatically.
- **Learn While Using**: Displays equivalent `tdl` command before every download (and supports `--dry-run`).
