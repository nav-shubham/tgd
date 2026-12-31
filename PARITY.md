# tgd Python -> Rust Parity Specification

Validated against installed `tdl v0.20.4` (`Commit: 9d7d49e`, `Date: 2026-08-23T17:15:46Z`).
Python source remains untouched until every item below passes on both Linux and Windows.

---

## 1. CLI Interface (`tgd`)

| Flag / Argument | Type | Default | Behaviour |
|---|---|---|---|
| `[link]` | positional (optional) | `None` | Direct Telegram message link (`t.me/c/<id>/<msg>` or `t.me/<user>/<msg>`) -> immediate single-link download. Channel link / `@username` / numeric ID -> opens channel action menu. |
| `--doctor` | bool flag | `false` | Runs diagnostics (`tdl` binary & version, storage dir & namespaces, data dir, download root, channel cache, backups). Exits `0` if core checks pass (`tdl` available + data dir exists), `1` otherwise. |
| `--dry-run` | bool flag | `false` | Simulates downloads; prints equivalent `tdl` command without executing `tdl dl` (still exports chat in channel mode, matching Python). |
| `-c`, `--channel <CHANNEL>` | optional string | `None` | Direct non-interactive channel download mode (ID, username, link, or name). |
| `--latest <N>` | optional integer | `20` (in `-c` mode) | Number of latest messages/files to export and download in direct CLI mode. |
| `--type <TYPE>` | string | `"All"` | File type filter: `All`, `Video`, `Audio`, `PDF-Docs`, `Images`, `Archives`. (Rust matches case-insensitively — see Bug #1.) |
| `--dir <PATH>` | optional path | `<download_root>/<sanitized_channel_name>` | Custom destination directory override for direct CLI download. |
| `-n`, `--ns <NAMESPACE>` | optional string | auto-detected active namespace | Telegram account namespace passed to `tdl -n <ns>`. |
| `--takeout` | bool flag | `false` | Appends `--takeout` to `tdl dl` to bypass CDN DC redirects / reduce flood wait limits. |
| `-h`, `--help` | bool flag | — | Print help (via `clap`). |
| `-V`, `--version` | bool flag | — | Print version (via `clap`). |

---

## 2. Interactive Menus & Keyboard Flow

### 2.1 Home Screen (`tgd`)
Displays active account namespace (notes `'a'` when multiple namespaces exist), up to 9 channels (`★` favorites first, then recents, deduplicated by `id`), and failed download count if > 0.

| Action / Input | Behaviour |
|---|---|
| `1`–`9` (or `inquire` pick) | Select favorite/recent channel, record in `recents.json`, open Channel Action menu. |
| `/` or `/ <query>` | Type-to-filter fuzzy/substring search across all cached chats (name, username, ID). Uses `inquire::Select` interactive filtering. |
| `*` or `* <#>` | Toggle favorite status for a home channel (updates `favorites.json`). |
| `r` | Force refresh channel list from Telegram via `tdl chat ls -o json -n <ns>`, update `cache/channels_<ns>.json`. |
| `a` | Account/namespace menu: switch active namespace or log in to a new account (`desktop`, `code`, or `qr`). |
| `s` | Settings menu (see 2.5). |
| `failed` / `retry` | Retry previously failed downloads or clear `failed_downloads.json`. |
| `t.me/...`, `@username`, numeric ID | Paste anywhere on home menu: message link downloads immediately; channel/ID opens Channel Action menu. |
| `?` | Help guide screen. |
| `q` / Ctrl+C at menu | Run daily auto-backup if enabled and due, then exit cleanly (`0`). |

### 2.2 Channel Action Menu
Remembered per channel in `channel_history.json` (`mode`: `1` = Latest N, `2` = Browse & Pick, `3` = Everything). Default / Enter selects last-used mode.

- **Mode 1: Latest N files (`count`, default `20`)**
  - Confirmation prompt showing count, type, channel name, destination folder name.
  - Options: Go (`Enter`/`go`/`y`), Edit Filters (`f`), Back (`b`).
  - Filters: File Type (`All`, `Video`, `Audio`, `PDF-Docs`, `Images`, `Archives`), Count `N`, Date From (`YYYY-MM-DD`), Date To (`YYYY-MM-DD`), Min Message ID, Max Message ID. (Rust also allows clearing existing date/ID filters — see Bug #8.)
  - Saves updated `mode`, `count`, `filter_type`, `date_from`, `date_to`, `id_min`, `id_max` to `channel_history.json`.
  - Runs `tdl chat export` -> prints equivalent `tdl dl` command -> runs `tdl dl` (unless `--dry-run`).
- **Mode 2: Browse & Pick**
  - Exports last `100` messages with `--raw --with-content`.
  - Interactive multi-select (`inquire::MultiSelect` with type-to-filter, page size 25, showing name, size, date, type, msg ID).
  - Writes filtered export JSON containing only selected message IDs (`job_<chat_id>_<ts>.json`).
  - Prints equivalent `tdl dl` command -> runs `tdl dl` (unless `--dry-run`).
- **Mode 3: Everything**
  - Confirmation prompt showing file type, channel name, destination folder name.
  - Options: Go (`Enter`/`go`/`y`), Change File Type (`f`), Back (`b`).
  - Exports all messages using `-T time` (fixed in Rust — see Bug #2) -> prints equivalent `tdl dl` command -> runs `tdl dl` (unless `--dry-run`).

### 2.3 Account Switch & Login Menu (`a`)
- Lists detected namespaces from `data/tdl/<os>/` (falls back to `["default"]` if directory empty or missing). Marks active namespace.
- Selecting a namespace saves `last_namespace` in `config.json`.
- `Login to a new account`:
  - Prompts for namespace name.
  - Modes: `1` = Desktop client (`desktop`), `2` = Phone code (`code`), `3` = QR code (`qr`).
  - For `desktop` mode on Linux: auto-detects Telegram Desktop data dir in order:
    1. `$HOME/.local/share/TelegramDesktop`
    2. `$HOME/.var/app/org.telegram.desktop/data/TelegramDesktop`
    3. `$HOME/snap/telegram-desktop/current/.local/share/TelegramDesktop`
    (Prefers a candidate containing `tdata/`.)
  - For `desktop` mode on Windows: omits `-d` unless explicitly provided so `tdl` uses built-in auto-detection.
  - Prompts for optional desktop passcode (masked input in Rust, redacted in logs/stdout — see Bug #4).
  - Runs `tdl login` with inherited stdin/stdout/stderr; on exit code `0`, sets active namespace.

### 2.4 Retry Failed Downloads (`failed` / `retry`)
- Lists count of recorded failed entries.
- Options: Retry now, Clear list, Back.
- Retries using stored export file/URL if available, otherwise `tdl dl --continue` with active namespace and download root. (See Bug #6.)

### 2.5 Settings Menu (`s`)
1. **Download Root Folder**: displays stored value & resolved path; lets user enter a new path (creates dir, saves POSIX relative path when on the same drive as project root).
2. **Run Diagnostics (`tgd --doctor`)**: runs full doctor table.
3. **Backup Now (all accounts)**: runs `tdl backup` for each namespace with a session file, keeps newest 3 per namespace.
4. **Restore After PC Format**: shows one-time security notice (`warned_backup_credentials`), lists `*.tdl` and `*.zip` in `backups/` sorted newest first, infers namespace from filename, asks user to confirm/override namespace, runs `tdl recover`, invalidates `cache/channels_<ns>.json`.
5. **Import Favorites from Old `tdl` Wrapper**: checks sibling `<drive>/PythonTools/tdl/data/*.json` for `presets.*.chat` and imports into `favorites.json`.
- Back.

### 2.6 File Type Extension Filter Map

| Category | Extensions |
|---|---|
| `All` | none (no `-i` flag) |
| `Video` | `mp4,mkv,mov,avi,webm,ts,flv,m4v` |
| `Audio` | `mp3,m4a,flac,wav,ogg,aac,opus` |
| `PDF-Docs` | `pdf,epub,mobi,doc,docx,ppt,pptx,xls,xlsx,txt` |
| `Images` | `jpg,jpeg,png,webp,gif,bmp,svg` |
| `Archives` | `zip,rar,7z,tar,gz,bz2,xz` |

Media type detection (`parse_media_type`) also checks MIME substrings: `video/`, `audio/`, `pdf`, `image/`, `zip`, returning `"Other"` if unmatched.

---

## 3. Config, Data & Storage Files (No Migration)

Base paths are derived from `PROJECT_ROOT` (the `tgd` directory on the shared drive, e.g. `D:\PythonTools\tgd` on Windows, `/mnt/d/PythonTools/tgd` on Linux).
- `DRIVE_ROOT` = `PROJECT_ROOT.parent.parent` (e.g. `D:\` / `/mnt/d`).
- `DATA_DIR` = `DRIVE_ROOT/tgd_data` (survives OS format). Override with `TGD_DATA_DIR`.
- `TDL_STORAGE_DIR` = `PROJECT_ROOT/data/tdl/<os>` where `<os>` is `windows` or `linux`. Override with `TGD_STORAGE_DIR`.
- `DEFAULT_DOWNLOAD_ROOT` = `PROJECT_ROOT/../../downloads/Telegram` (e.g. `D:\downloads\Telegram` / `/mnt/d/downloads/Telegram`).

| File | Windows Path | Linux Path | Format |
|---|---|---|---|
| Config | `D:\tgd_data\config.json` | `/mnt/d/tgd_data/config.json` | JSON object: `download_root` (string, POSIX relative or abs), `last_namespace` (string), `auto_backup` (bool), `last_backup_date` (`YYYY-MM-DD`), `warned_backup_credentials` (bool), `checked_old_wrapper_import` (bool) |
| Favorites | `D:\tgd_data\favorites.json` | `/mnt/d/tgd_data/favorites.json` | JSON array of `{ id, visible_name, username, type }` |
| Recents | `D:\tgd_data\recents.json` | `/mnt/d/tgd_data/recents.json` | JSON array (max 20, newest first) of `{ id, visible_name, username, type, timestamp }` |
| Channel history | `D:\tgd_data\channel_history.json` | `/mnt/d/tgd_data/channel_history.json` | JSON object keyed by `str(chat_id)` (legacy `"0"` for uncached usernames): `{ mode, count, filter_type, date_from, date_to, id_min, id_max }` |
| Failed downloads | `D:\tgd_data\failed_downloads.json` | `/mnt/d/tgd_data/failed_downloads.json` | JSON array of entries (legacy `{ "line": "..." }` or structured `{ "line", "export_file", "url", "dest_dir", "namespace", "takeout" }`) |
| Channel cache | `D:\tgd_data\cache\channels_<ns>.json` | `/mnt/d/tgd_data/cache/channels_<ns>.json` | JSON array of `{ id, type, visible_name, username }` (24h TTL) |
| Exports | `D:\tgd_data\exports\export_<chat>_<ts>.json` and `job_<chat>_<ts>.json` | `/mnt/d/tgd_data/exports/...` | `tdl chat export` JSON (`{ id, messages: [...] }`) |
| Backups | `D:\tgd_data\backups\backup_<ns>_<YYYYMMDD_HHMMSS>.tdl` | `/mnt/d/tgd_data/backups/...` | `tdl backup` archive (newest 3 kept per namespace) |
| Log | `D:\tgd_data\logs\tgd.log` | `/mnt/d/tgd_data/logs/tgd.log` | Plain text timestamped log |
| tdl session DB | `D:\PythonTools\tgd\data\tdl\windows\<ns>` | `/mnt/d/PythonTools/tgd/data/tdl/linux/<ns>` | `tdl` bolt DB (never committed; ignored in `.gitignore`) |
| tdl internal log | `%USERPROFILE%\.tdl\log\latest.log` | `$HOME/.tdl/log/latest.log` | `tdl` log monitored for `"redirect to CDN DC"` |

Corrupt JSON files are renamed to `<name>.bad_<unix_ts>` and replaced with default values on load.
All JSON writes are atomic (write temp file in same directory -> flush & `sync_all` -> rename).
Legacy Windows drive-letter `download_root` values (e.g. `D:\Downloads\Telegram`) resolve case-insensitively under `DRIVE_ROOT` on Linux.
Filenames/folder names are sanitized for Windows: illegal chars (`<>:"/\|?*\x00-\x1f`) -> `_`, strip leading/trailing `.` and spaces, prefix `_` for reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`), cap length to 150 chars, fallback `"unnamed"`. Long paths (`>= 240` chars) get `\\?\` prefix on Windows.

---

## 4. `tdl` Commands (Verified Against `tdl v0.20.4`)

All commands are invoked via `std::process::Command` with separate arguments (never via shell) and strictly constructed/executed inside `src/tdl.rs`.
Global storage prefix on every session command: `--storage type=bolt,path=<storage_dir_posix>`.

| Purpose | Exact Arguments | Verified Flags (`tdl v0.20.4`) | I/O Mode |
|---|---|---|---|
| Version check | `["version"]` | `tdl version` | Captured stdout |
| List chats | `["--storage", "type=bolt,path=<dir>", "chat", "ls", "-o", "json", "-n", "<ns>"]` | `-o json`, global `-n`, `--storage` | Captured stdout (JSON parsed) |
| Export latest N | `["--storage", "type=bolt,path=<dir>", "chat", "export", "-c", "<chat>", "-T", "last", "-i", "<count>", "-o", "<out_file>", "-n", "<ns>", "--raw", "--with-content", ("-f", "<expr>")]` | `-c`, `-T last`, `-i`, `-o`, `--raw`, `--with-content`, `-f`, global `-n`, `--storage` | Captured stderr/stdout |
| Export all (Everything) | `["--storage", "type=bolt,path=<dir>", "chat", "export", "-c", "<chat>", "-T", "time", "-o", "<out_file>", "-n", "<ns>", "--raw", "--with-content", ("-f", "<expr>")]` | `-T time` (omitting `-i` exports full time range — see Bug #2) | Captured stderr/stdout |
| Download from export | `["--storage", "type=bolt,path=<dir>", "dl", "-n", "<ns>", "-d", "<dest_dir>", "--template", "{{ .DialogID }}_{{ .MessageID }}_{{ filenamify .FileName }}", "-f", "<export_file>", "--skip-same", "--continue", ("-i", "<exts>"), ("-e", "<exts>"), ("--takeout")]` | `dl` alias for `download`; `-d`, `--template`, `-f`, `--skip-same`, `--continue`, `-i`, `-e`, `--takeout`, global `-n`, `--storage` | Inherited stdin/stdout/stderr |
| Download single link | `["--storage", "type=bolt,path=<dir>", "dl", "-n", "<ns>", "-d", "<dest_dir>", "--template", "{{ .DialogID }}_{{ .MessageID }}_{{ filenamify .FileName }}", "-u", "<url>", "--skip-same", "--continue", ("--takeout")]` | `-u`, `-d`, `--template`, `--skip-same`, `--continue`, `--takeout`, global `-n`, `--storage` | Inherited stdin/stdout/stderr |
| Retry / resume last | `["--storage", "type=bolt,path=<dir>", "dl", "-n", "<ns>", "-d", "<dest_dir>", "--template", "{{ .DialogID }}_{{ .MessageID }}_{{ filenamify .FileName }}", "--skip-same", "--continue"]` | `--continue`, `-d`, `--template`, `--skip-same`, global `-n`, `--storage` | Inherited stdin/stdout/stderr |
| Login | `["--storage", "type=bolt,path=<dir>", "login", "-n", "<ns>", "-T", "<desktop|code|qr>", ("-d", "<desktop_path>"), ("-p", "<passcode>")]` | `-T [desktop, code, qr]`, `-d`, `-p`, global `-n`, `--storage` | Inherited stdin/stdout/stderr |
| Backup | `["--storage", "type=bolt,path=<dir>", "backup", "-n", "<ns>", "-d", "<dst_file>"]` | `-d`, global `-n`, `--storage` | Captured |
| Recover | `["--storage", "type=bolt,path=<dir>", "recover", "-n", "<ns>", "-f", "<backup_file>"]` | `-f`, global `-n`, `--storage` | Captured |

Notes on `tdl v0.20.4` verification:
- `chat ls` supports `-o [table, json]` and returns a JSON array with `id`, `type`, optional `visible_name`, optional `username`.
- `chat export` supports `-T [time, id, last]`, `-i ints`, `-c`, `-f`, `-o`, `--raw`, `--with-content`.
- `dl` is an explicit alias of `download` and supports `--continue`, `--skip-same`, `--takeout`, `--template`, `-d`, `-f`, `-u`, `-i`, `-e`.
- `login` supports `-T [desktop, code, qr]`, `-d`, `-p`.
- `backup` supports `-d`; `recover` supports `-f`.

---

## 5. Retry, Resume, Login, Ctrl+C & Error Handling

- **Namespace Concurrency Lock**: Per-namespace mutex prevents two operations in the same process colliding on a bolt DB.
- **FLOOD_WAIT**: Parses `FLOOD_WAIT_<seconds>` and sleeps `<seconds> + 1` with live countdown message, then retries (up to 3 attempts).
- **CDN Redirect Auto-Fallback**: Watches `~/.tdl/log/latest.log` for `"redirect to CDN DC"` appended after the download starts (without piping stdout/stderr so TTY progress bars stay native). If detected and `--takeout` wasn't passed, gracefully interrupts `tdl`, waits for exit, and retries once with `--takeout` (does not consume a retry attempt).
- **Interrupted Downloads**: Up to 3 attempts with exponential backoff (`2s`, `4s`) on non-zero exit (unless interrupted by Ctrl+C).
- **Ctrl+C Handling**: Installs a `ctrlc` handler setting an `AtomicBool`. While a `tdl` child runs with inherited stdio, the OS delivers `SIGINT` / `CTRL_C_EVENT` directly to `tdl`. `tgd` does **not** exit early: it waits for `tdl` to save resume state and exit, prints a paused/resumable message, and returns to the menu.
- **Plain-English Error Mapping (with Fix)**:
  1. `tdl` binary not found (`ErrorKind::NotFound`) -> install `tdl` and add to `PATH`.
  2. Session expired / not logged in (`not login`, `not authorized`, `unauthorized`, `session does not exist`, `AUTH_KEY_UNREGISTERED`, `AUTH_KEY_DUPLICATED`, `SESSION_REVOKED`, `SESSION_EXPIRED`, `USER_DEACTIVATED`) -> re-login from Accounts menu (`a`).
  3. Database locked (`database is used by another process`, `resource temporarily unavailable`, `locked`) -> close other terminals/downloads using that namespace.
  4. Network failure (`connection reset`, `no such host`, `i/o timeout`, `network is unreachable`, `handshake failure`, `connection refused`, `broken pipe`, `EOF`) -> check internet/proxy.
  5. Disk full (`no space left on device`, `enospc`, `not enough space on the disk`, `disk full`) -> free disk space on download/data drive.
  6. Rate limit (`FLOOD_WAIT_<n>`) -> wait `<n>` seconds.
  7. Channel inaccessible (`chat not found`, `channel_invalid`, `user_not_participant`, `chat_admin_required`) -> join channel or verify ID.

---

## 6. Bugs Found in Python Version & Fixed in Rust

| # | File | Bug in Python | Fix in Rust |
|---|---|---|---|
| 1 | `download_flow.py` / `cli.py` | `--type` lookup is case-sensitive (`TYPE_EXTENSIONS.get("video")` returns `None`), so README example `--type video` silently downloads **All** files. | Case-insensitive type matching with aliases (`pdf`/`doc`/`docs` -> `PDF-Docs`, `img`/`image` -> `Images`, `archive`/`zip` -> `Archives`). |
| 2 | `download_flow.py` / `tdl_client.py` | Mode 3 ("Everything") runs `tdl chat export -T time -i 999999`, which treats `999999` as a Unix timestamp (~Jan 12, 1970) instead of exporting all messages. | Omit `-i` when `export_type == "time"` so `tdl` exports the full message history (only pass `-i` for `-T last` / `-T id`). |
| 3 | `tdl_client.py` | `download_stream()` pipes `stdout=PIPE, stderr=STDOUT`, breaking `tdl` TTY progress bars, and counts any line containing `"error"`/`"fail"` (including filenames like `Error.pdf`) as a failure and counts `"100%"`/`"done!"` progress lines repeatedly. | Inherit stdin/stdout/stderr for `login` and `dl`; watch `~/.tdl/log/latest.log` in a background thread for `"redirect to CDN DC"` so `--takeout` fallback still works without breaking progress bars. |
| 4 | `accounts.py` | `interactive_login()` prints the full command including `-p <passcode>` in plain text to stdout. | Redact `-p <passcode>` as `-p ***` before printing or logging, and use masked password input (`inquire::Password`). |
| 5 | `tdl_client.py` | Ctrl+C raises `KeyboardInterrupt` without waiting for `tdl` to save resume state, potentially corrupting bolt DB or losing resume progress. | `ctrlc` flag ignores early exit while `tdl` is running; waits for `tdl` child to finish saving resume state, then returns to the menu. |
| 6 | `ui.py` / `tdl_client.py` | `_retry_failed_dialog()` runs `tdl dl --continue` with no `-f`/`-u`, and `failed_downloads.json` accumulated 25,585 noisy progress-bar lines from Bug #3. | Keep reading legacy `{ "line": "..." }` entries; save structured job info on failure (only one entry per failed command, never stdout spam) and pass `-f`/`-u` when retrying if available. |
| 7 | `config.py` | `ensure_directories()` updates `self.data_dir` on fallback without updating derived fields (`backups_dir`, `cache_dir`, `exports_dir`, `logs_dir`, `config_file`, etc.). | Recompute all derived paths cleanly when falling back to local `./tgd_data`. |
| 8 | `download_flow.py` | `_edit_filters()` provides no way to clear previously set `date_from`, `date_to`, `id_min`, `id_max`, and `_build_filter_expression()` silently ignores invalid date formats and adds `86400` instead of end-of-day. | Accept `clear` or `-` to clear date/ID filters; validate `YYYY-MM-DD` and warn on invalid dates; use end-of-day (`23:59:59`) UTC timestamp for `date_to`. |
| 9 | `config.py` | `save_json_safe()` uses `with_suffix(".tmp_...")` (strips `.json`), doesn't `fsync`, leaves orphan temp files on error, and callers ignore write failure. | Write `<filename>.<pid>.<nanos>.tmp` in the same dir, `flush` + `sync_all`, atomic `rename`, delete temp file on error, and propagate errors (reporting disk-full clearly). |
| 10 | `accounts.py` | `list_namespaces()` includes hidden dotfiles (e.g. `.DS_Store`, `.gitkeep`) even though `setup_linux.sh` skips `.*`. | Skip entries starting with `.` as well as `*.lock` and `*.tmp`. |
| 11 | `backup_manager.py` | `auto_backup_if_needed()` marks `last_backup_date = today` even when all backups failed; `run_all_backups()` attempts backing up `"default"` even when no session file exists; `restore_after_format()` splits stem on `_` and truncates namespace names containing underscores (`my_work` -> `my`). | Only update `last_backup_date` when backups succeed (or no session exists); only back up namespaces with real session files; extract namespace by stripping `backup_` prefix and `_YYYYMMDD_HHMMSS` suffix. |
| 12 | `tdl_client.py` | `export_chat()` and `write_filtered_export()` use 1-second Unix timestamps, so two exports in the same second overwrite each other. | Use millisecond timestamps (and avoid collisions). |
| 13 | `tdl_client.py` | `get_version()` indexes `splitlines()[0]` without bounds checking (crashes on empty stdout). | Handle empty stdout safely and return `"unknown"`. |
| 14 | `tdl_client.py` | Missing explicit error handling for `tdl` not found, expired/revoked Telegram sessions (`AUTH_KEY_UNREGISTERED`, `SESSION_REVOKED`, etc.), and disk full (`ENOSPC` / `no space left on device`). | Explicit plain-English error messages and fixes for all five required failure categories plus rate limits and chat permissions. |
| 15 | `config.py` | All uncached `@username` channels share key `"0"` in `channel_history.json`. | Keep reading `"0"` as legacy fallback, and key uncached channels with non-empty username by `@<username_lower>` so they don't overwrite each other. |
| 16 | `doctor.py` | Calls `tdl version` twice (`is_available()` then `get_version()`). | Calls `tdl version` once and reuses the result. |
| 17 | `download_flow.py` | `download_single_link()` does not handle `TdlError` cleanly or validate `dest_dir` creation errors. | Surfaces plain-English error with fix and handles disk-full / permission errors on directory creation. |
