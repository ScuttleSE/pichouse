#!/usr/bin/env bash
# Install the latest rolling pichouse build into ~/.local/bin.
# Use --with-ptr-sync to install ptr-sync too.
set -euo pipefail

BASE_URL="https://github.com/ScuttleSE/pichouse/releases/download/rolling"
RAW_URL="https://raw.githubusercontent.com/ScuttleSE/pichouse/main"
BIN_DIR="$HOME/.local/bin"
APP_DIR="$HOME/.local/share/applications"
ICON_DIR="$HOME/.local/share/icons/hicolor/scalable/apps"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

with_ptr_sync=0
for arg in "$@"; do
    case "$arg" in
        --with-ptr-sync) with_ptr_sync=1 ;;
        *) echo "Unknown option: $arg" >&2; exit 1 ;;
    esac
done

mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"

install_bin() {
    local asset="$1" name="$2" tmp
    tmp="$(mktemp "$BIN_DIR/.$name.XXXXXX")"
    echo "Downloading $asset..."
    if ! curl -fL --progress-bar -o "$tmp" "$BASE_URL/$asset"; then
        rm -f "$tmp"
        echo "Download failed: $asset" >&2
        exit 1
    fi
    chmod 755 "$tmp"
    mv -f "$tmp" "$BIN_DIR/$name"
    echo "Installed $BIN_DIR/$name"
}

install_bin pichouse-linux-amd64 pichouse
if [ "$with_ptr_sync" -eq 1 ]; then
    install_bin ptr-sync-linux-amd64 ptr-sync
fi

# Use local files when present. Download them when the script runs from a pipe.
install_file() {
    local rel="$1" dest="$2"
    if [ -f "$SCRIPT_DIR/../$rel" ]; then
        install -m 644 "$SCRIPT_DIR/../$rel" "$dest"
    else
        curl -fsSL -o "$dest" "$RAW_URL/$rel"
        chmod 644 "$dest"
    fi
    echo "Installed $dest"
}

install_file assets/pichouse.svg "$ICON_DIR/pichouse.svg"
install_file scripts/pichouse.desktop "$APP_DIR/pichouse.desktop"
# Launchers do not see the shell PATH, so give the full path.
sed -i "s|^Exec=.*|Exec=$BIN_DIR/pichouse|" "$APP_DIR/pichouse.desktop"

command -v update-desktop-database >/dev/null && update-desktop-database "$APP_DIR" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" 2>/dev/null || true

case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) echo "Note: $BIN_DIR is not in your PATH." ;;
esac
echo "Done."
