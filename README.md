# tgd — Fast, Robust Terminal Menu Wrapper for `tdl`

A lightweight, cross-platform Rust terminal wrapper around [tdl](https://github.com/iyear/tdl) for Windows and Linux. It does not reimplement the Telegram protocol — every session, listing, export, login, download, backup, and recover operation delegates to the `tdl` CLI.

> See [PARITY.md](PARITY.md) for the complete Python -> Rust parity spec, exact `tdl` commands, file formats, and bugs fixed.

## Quickstart

1. `tgd` — Launch the interactive home menu (type anywhere to filter).
2. Select a favorite (★) or recent channel -> `Enter` -> `Enter` for repeat downloads in 3 keypresses.
3. `[/]` — Type-to-filter search across all joined Telegram channels.
4. `[*]` — Toggle channel favorite status.
5. `[r]` — Refresh joined channels cache (auto-refreshed every 24 hours).
6. `[a]` — Switch Telegram account / namespace or log in to a new account (`desktop`, `code`, or `qr`).
7. `tgd https://t.me/.../...` — Directly download a single message link.
8. `tgd -c <channel> --latest 20 --type video` — Direct non-interactive CLI download (case-insensitive `--type`).
9. `tgd --dry-run ...` — Print the equivalent `tdl` command without downloading.
10. `tgd --doctor` — Check `tdl` binary, storage, data folder, download root, cache, and backups.

All `tdl` calls live exclusively in `src/tdl.rs` using `std::process::Command` with separate arguments (never via a shell). Downloads and logins inherit stdin/stdout/stderr so `tdl`'s native prompts and progress bars work. Pressing `Ctrl+C` during a download waits for `tdl` to save resume state, then returns to the menu.

## Data & Session Locations (Shared Drive, Format-Safe)

Assuming the project lives at `D:\PythonTools\tgd` (Windows) / `/mnt/d/PythonTools/tgd` (Linux):

- **Config, favorites, recents, history, cache, exports, backups, logs:** `D:\tgd_data` / `/mnt/d/tgd_data` (override with `TGD_DATA_DIR`)
- **Per-OS `tdl` sessions (bolt DB):** `data/tdl/windows/<ns>` and `data/tdl/linux/<ns>` (override with `TGD_STORAGE_DIR`)
- **Default downloads folder:** `D:\downloads\Telegram` / `/mnt/d/downloads/Telegram` (relative `../../downloads/Telegram` in `config.json`)

Sessions, backups, personal config, and downloads are never committed to Git.

## Install

### Prerequisites
- Install [`tdl`](https://github.com/iyear/tdl) and ensure `tdl` is on your `PATH`.

### Linux (`x86_64-unknown-linux-musl`)
```bash
mkdir -p /mnt/d/PythonTools/tgd/bin
cd /mnt/d/PythonTools/tgd/bin
curl -fLO https://github.com/nav-shubham/tgd/releases/latest/download/tgd-x86_64-unknown-linux-musl
curl -fLO https://github.com/nav-shubham/tgd/releases/latest/download/tgd-x86_64-unknown-linux-musl.sha256
sha256sum -c tgd-x86_64-unknown-linux-musl.sha256
mv tgd-x86_64-unknown-linux-musl tgd
chmod +x tgd
rm -f tgd-x86_64-unknown-linux-musl.sha256
```

### Windows (`x86_64-pc-windows-msvc`)
```powershell
New-Item -ItemType Directory -Force -Path D:\PythonTools\tgd\bin | Out-Null
Set-Location D:\PythonTools\tgd\bin
Invoke-WebRequest -Uri "https://github.com/nav-shubham/tgd/releases/latest/download/tgd-x86_64-pc-windows-msvc.exe" -OutFile "tgd-x86_64-pc-windows-msvc.exe"
Invoke-WebRequest -Uri "https://github.com/nav-shubham/tgd/releases/latest/download/tgd-x86_64-pc-windows-msvc.exe.sha256" -OutFile "tgd.sha256"
$expected = (Get-Content tgd.sha256).Split()[0].ToLower()
$actual = (Get-FileHash -Algorithm SHA256 tgd-x86_64-pc-windows-msvc.exe).Hash.ToLower()
if ($expected -ne $actual) { throw "SHA-256 mismatch!" }
Move-Item -Force tgd-x86_64-pc-windows-msvc.exe tgd.exe
Remove-Item tgd.sha256
```

### Register with `runbox`
```bash
runbox add tgd /mnt/d/PythonTools/tgd --type exec --target-windows bin/tgd.exe --target-linux bin/tgd --platforms windows,linux
runbox install tgd
```
*(On Windows: run the same `runbox add tgd D:\PythonTools\tgd ...` and `runbox install tgd` if needed to refresh the local shim.)*

## Update

Re-run the **Install** commands above to overwrite `bin/tgd` (Linux) and `bin/tgd.exe` (Windows) with the latest verified GitHub release. Existing `tgd_data/` files and `data/tdl/<os>/` sessions are read in place with no migration step.

## Restore After OS Format

Because `tgd_data/` (config, favorites, recents, channel history, backups) and `data/tdl/<os>/` live on the shared drive (`D:` / `/mnt/d`):

1. Reinstall `tdl` and add it to `PATH`.
2. Reinstall `runbox` (if not already present) and run `runbox sync` / `runbox install tgd`.
3. Download the latest `tgd` release binary into `bin/` (if not already present on the shared drive).
4. Run `tgd --doctor` to verify `tdl`, storage, data folder, download root, cache, and backups.
5. **If your `tdl` session DB is intact:** you're done — no re-login required!
6. **If a session DB is missing or expired:**
   - Open `tgd` -> `[s] Settings` -> `4) Restore After PC Format` to recover from the newest `backup_<ns>_*.tdl` archive in `tgd_data/backups/`.
   - Or open `[a] Switch account / login` -> `Login to a new account` to authorize again.

## Rollback to Python Version

The original Python implementation (`main.py`, `src/tgd/`, `pyproject.toml`, `tests/`) is preserved until parity is confirmed on both OSes. To switch `runbox` back to Python:

```bash
runbox add tgd /mnt/d/PythonTools/tgd --entry main.py --platforms windows,linux
runbox install tgd
```
