#!/usr/bin/env bash
# Setup script for tgd on Linux (safe to re-run, works after a Linux format).
# Run with: bash setup_linux.sh
set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WIN_STORAGE="$PROJECT_ROOT/data/tdl/windows"
LINUX_STORAGE="$PROJECT_ROOT/data/tdl/linux"
PYTOOL_VENV_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/pytool/venvs/$(basename "$PROJECT_ROOT")"
CMD_NAME="tgd"

echo "========================================================"
echo " [tgd] Linux Setup ($PROJECT_ROOT)"
echo "========================================================"

# 1. Check shared drive is mounted read-write
echo
echo "[1/5] Checking shared drive is mounted read-write..."
if command -v findmnt >/dev/null 2>&1; then
    mount_opts="$(findmnt -no OPTIONS -T "$PROJECT_ROOT" 2>/dev/null || true)"
    if [[ ",$mount_opts," == *",ro,"* ]]; then
        echo "ERROR: Shared drive at $PROJECT_ROOT is mounted read-only ($mount_opts)." >&2
        echo "Disable Windows Fast Startup (Control Panel -> Power Options) and shut Windows down fully, then boot Linux again." >&2
        exit 1
    fi
fi

probe_file="$PROJECT_ROOT/.tgd_rw_check.$$"
if ! touch "$probe_file" 2>/dev/null; then
    echo "ERROR: Cannot write to $PROJECT_ROOT (drive may be mounted read-only)." >&2
    echo "Disable Windows Fast Startup (Control Panel -> Power Options) and shut Windows down fully, then boot Linux again." >&2
    exit 1
fi
rm -f "$probe_file"
echo "  -> Shared drive is mounted read-write."

# 2. Install tdl if missing
echo
echo "[2/5] Checking tdl CLI..."
if command -v tdl >/dev/null 2>&1; then
    echo "  -> tdl already installed at $(command -v tdl)"
else
    echo "  -> Installing tdl..."
    curl -sSL https://docs.iyear.me/tdl/install.sh | sudo bash
fi
tdl version | head -n 1 || true

# 3. Install Python dependencies without touching Windows .venv
echo
echo "[3/5] Installing Python dependencies (per-OS venv)..."
if command -v pytool >/dev/null 2>&1; then
    echo "  -> Using pytool per-OS venv convention: $PYTOOL_VENV_DIR"
    pytool env "$CMD_NAME"
elif command -v uv >/dev/null 2>&1; then
    echo "  -> Using uv with UV_PROJECT_ENVIRONMENT=$PYTOOL_VENV_DIR"
    mkdir -p "$(dirname "$PYTOOL_VENV_DIR")"
    UV_PROJECT_ENVIRONMENT="$PYTOOL_VENV_DIR" UV_CACHE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/uv" uv sync --directory "$PROJECT_ROOT"
else
    echo "ERROR: Neither 'pytool' nor 'uv' was found on PATH." >&2
    echo "Install uv (https://docs.astral.sh/uv/) or bootstrap pytool first." >&2
    exit 1
fi

# 4. Login only for namespaces missing from Linux storage
echo
echo "[4/5] Checking Telegram sessions in Linux storage..."
mkdir -p "$LINUX_STORAGE"

detect_desktop_dir() {
    local candidates=(
        "$HOME/.local/share/TelegramDesktop"
        "$HOME/.var/app/org.telegram.desktop/data/TelegramDesktop"
        "$HOME/snap/telegram-desktop/current/.local/share/TelegramDesktop"
    )
    local c
    for c in "${candidates[@]}"; do
        if [[ -d "$c/tdata" ]]; then
            printf '%s\n' "$c"
            return 0
        fi
    done
    for c in "${candidates[@]}"; do
        if [[ -d "$c" ]]; then
            printf '%s\n' "$c"
            return 0
        fi
    done
    return 1
}

# Collect namespace names from Windows storage (fall back to "default")
namespaces=()
if [[ -d "$WIN_STORAGE" ]]; then
    while IFS= read -r -d '' entry; do
        name="$(basename "$entry")"
        case "$name" in
            .*|*.lock|*.tmp) continue ;;
        esac
        namespaces+=("$name")
    done < <(find "$WIN_STORAGE" -maxdepth 1 -type f -print0 | sort -z)
fi

if [[ "${#namespaces[@]}" -eq 0 ]]; then
    namespaces=("default")
fi

DESKTOP_DIR="$(detect_desktop_dir || true)"
if [[ -n "$DESKTOP_DIR" ]]; then
    echo "  -> Detected Telegram Desktop data: $DESKTOP_DIR"
else
    echo "  -> Telegram Desktop data dir not auto-detected in standard/Flatpak/Snap locations."
fi

for ns in "${namespaces[@]}"; do
    ns_file="$LINUX_STORAGE/$ns"
    if [[ -f "$ns_file" ]] && tdl --storage "type=bolt,path=$LINUX_STORAGE" chat ls -n "$ns" -o json >/dev/null 2>&1; then
        echo "  -> Namespace '$ns' already logged in (skipping)."
        continue
    fi

    echo "  -> Logging in namespace '$ns'..."
    login_cmd=(tdl --storage "type=bolt,path=$LINUX_STORAGE" login -n "$ns" -T desktop)
    if [[ -n "$DESKTOP_DIR" ]]; then
        login_cmd+=(-d "$DESKTOP_DIR")
    fi

    read -r -s -p "     Telegram Desktop local passcode for '$ns' (Enter if none): " tg_pass || true
    echo
    if [[ -n "${tg_pass:-}" ]]; then
        login_cmd+=(-p "$tg_pass")
    fi

    "${login_cmd[@]}"
done

# 5. Register with pytool under the same command name
echo
echo "[5/5] Registering '$CMD_NAME' with pytool..."
if command -v pytool >/dev/null 2>&1; then
    if ! pytool info "$CMD_NAME" >/dev/null 2>&1; then
        pytool add "$CMD_NAME" "$PROJECT_ROOT" --entry main.py --platforms windows,linux
    else
        echo "  -> '$CMD_NAME' is already registered in pytool config."
    fi
    pytool install "$CMD_NAME"
    echo "  -> Shim ready. Run '$CMD_NAME' from any terminal."
else
    echo "  -> pytool not found; skipping registration. Run pytool/bootstrap.sh later to register '$CMD_NAME'."
fi

echo
echo "========================================================"
echo " [tgd] Setup complete! Run 'tgd --doctor' to verify."
echo "========================================================"
