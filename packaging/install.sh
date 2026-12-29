#!/bin/sh
# Installs the hodei-boards binary and its versioned completion scripts
# under a prefix. The web client is embedded in the binary, so no asset
# files are installed next to it; the license texts of the embedded
# client (HDB-277) travel under share/hodei-boards/legal/.
#
# Usage: packaging/install.sh <built-binary> [prefix]
#   built-binary  path to the release binary (built with
#                 `cargo build --offline --release`)
#   prefix        install prefix (default: $HOME/.local)
set -eu

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    echo "usage: $0 <built-binary> [prefix]" >&2
    exit 2
fi

BIN_SRC=$1
PREFIX=${2:-"$HOME/.local"}
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(dirname -- "$SCRIPT_DIR")
COMPLETIONS_DIR="$REPO_ROOT/crates/hodei-boards/assets/completions"
LEGAL_DIR="$REPO_ROOT/crates/hodei-boards/assets/web"

if [ ! -x "$BIN_SRC" ]; then
    echo "error: binary not found or not executable: $BIN_SRC" >&2
    exit 1
fi

mkdir -p "$PREFIX/bin"
mkdir -p "$PREFIX/share/bash-completion/completions"
mkdir -p "$PREFIX/share/zsh/site-functions"
mkdir -p "$PREFIX/share/fish/vendor_completions.d"
mkdir -p "$PREFIX/share/hodei-boards/legal"

install -m 0755 "$BIN_SRC" "$PREFIX/bin/hodei-boards"
install -m 0644 "$COMPLETIONS_DIR/hodei-boards.bash" \
    "$PREFIX/share/bash-completion/completions/hodei-boards"
install -m 0644 "$COMPLETIONS_DIR/_hodei-boards" \
    "$PREFIX/share/zsh/site-functions/_hodei-boards"
install -m 0644 "$COMPLETIONS_DIR/hodei-boards.fish" \
    "$PREFIX/share/fish/vendor_completions.d/hodei-boards.fish"
install -m 0644 "$COMPLETIONS_DIR/hodei-boards.ps1" \
    "$PREFIX/share/powershell/hodei-boards-completion.ps1" 2>/dev/null || {
    mkdir -p "$PREFIX/share/powershell"
    install -m 0644 "$COMPLETIONS_DIR/hodei-boards.ps1" \
        "$PREFIX/share/powershell/hodei-boards-completion.ps1"
}

install -m 0644 "$REPO_ROOT/LICENSE" \
    "$PREFIX/share/hodei-boards/legal/LICENSE"
install -m 0644 "$LEGAL_DIR/NOTICE.md" \
    "$PREFIX/share/hodei-boards/legal/NOTICE-web.md"
install -m 0644 "$LEGAL_DIR/Geist-OFL.txt" \
    "$PREFIX/share/hodei-boards/legal/Geist-OFL.txt"

echo "Installed $PREFIX/bin/hodei-boards"
"$PREFIX/bin/hodei-boards" --version
