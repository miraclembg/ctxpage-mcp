#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/bin}"

echo "Building ctxpage-mcp (release)..."
cargo build --release --manifest-path "$DIR/Cargo.toml"

mkdir -p "$INSTALL_DIR"
cp "$DIR/target/release/ctxpage-mcp" "$INSTALL_DIR/ctxpage-mcp"
chmod +x "$INSTALL_DIR/ctxpage-mcp"

echo "Installed: $INSTALL_DIR/ctxpage-mcp"
"$INSTALL_DIR/ctxpage-mcp" --version
