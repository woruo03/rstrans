#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Linux)
      case "$arch" in
        x86_64|amd64) echo "linux-x64" ;;
        aarch64|arm64) echo "linux-arm64" ;;
        *) echo "Unsupported Linux arch: $arch" >&2; exit 1 ;;
      esac
      ;;
    Darwin)
      case "$arch" in
        x86_64|amd64) echo "darwin-x64" ;;
        arm64|aarch64) echo "darwin-arm64" ;;
        *) echo "Unsupported macOS arch: $arch" >&2; exit 1 ;;
      esac
      ;;
    MINGW*|MSYS*|CYGWIN*|Windows_NT)
      case "$arch" in
        x86_64|amd64) echo "win32-x64" ;;
        aarch64|arm64) echo "win32-arm64" ;;
        *) echo "Unsupported Windows arch: $arch" >&2; exit 1 ;;
      esac
      ;;
    *)
      echo "Unsupported OS: $os" >&2
      exit 1
      ;;
  esac
}

TARGET="${1:-$(detect_target)}"
RUST_TARGET="${2:-}"

EXE_NAME="rstrans-daemon"
if [[ "$TARGET" == win32-* ]]; then
  EXE_NAME="rstrans-daemon.exe"
fi

echo "==> Building rstrans-daemon (release) for target: $TARGET"
if [[ -n "$RUST_TARGET" ]]; then
  cargo build --release -p rstrans-daemon --target "$RUST_TARGET"
  BIN_SRC="$ROOT_DIR/target/$RUST_TARGET/release/$EXE_NAME"
else
  cargo build --release -p rstrans-daemon
  BIN_SRC="$ROOT_DIR/target/release/$EXE_NAME"
fi

if [[ ! -f "$BIN_SRC" ]]; then
  echo "ERROR: built binary not found at $BIN_SRC" >&2
  exit 1
fi

BIN_DEST_DIR="$ROOT_DIR/extension/bin/$TARGET"
rm -rf "$ROOT_DIR/extension/bin"
mkdir -p "$BIN_DEST_DIR"
cp "$BIN_SRC" "$BIN_DEST_DIR/$EXE_NAME"
if [[ "$TARGET" != win32-* ]]; then
  chmod +x "$BIN_DEST_DIR/$EXE_NAME"
fi

echo "==> Building VS Code extension bundle"
pnpm --dir extension run build:prod

echo "==> Packaging VSIX"
mkdir -p "$ROOT_DIR/dist"
OUT_VSIX="$ROOT_DIR/dist/rstrans-$TARGET.vsix"
pnpm --dir extension exec vsce package \
  --target "$TARGET" \
  --no-dependencies \
  --allow-missing-repository \
  -o "$OUT_VSIX"

echo "==> Packaged $OUT_VSIX"
