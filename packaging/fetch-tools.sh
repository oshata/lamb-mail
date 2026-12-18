#!/usr/bin/env bash
# Vendor build tools into packaging/vendor/ before building the base image.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VENDOR="$HERE/vendor"
mkdir -p "$VENDOR"

ARCH="${ARCH:-x86_64}"
case "$ARCH" in
  aarch64|arm64)
    APPIMAGE_ARCH="aarch64"
    RUST_TRIPLE="aarch64-unknown-linux-gnu"
    NODE_ARCH="arm64"
    ;;
  *)
    APPIMAGE_ARCH="x86_64"
    RUST_TRIPLE="x86_64-unknown-linux-gnu"
    NODE_ARCH="x64"
    ;;
esac

APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${APPIMAGE_ARCH}.AppImage"
APPIMAGETOOL_OUT="$VENDOR/appimagetool-${APPIMAGE_ARCH}.AppImage"

if [ ! -s "$APPIMAGETOOL_OUT" ]; then
  echo "==> fetching appimagetool (${APPIMAGE_ARCH})"
  curl -sSL --retry 3 --retry-delay 2 -o "$APPIMAGETOOL_OUT.tmp" "$APPIMAGETOOL_URL"
  mv "$APPIMAGETOOL_OUT.tmp" "$APPIMAGETOOL_OUT"
fi
chmod +x "$APPIMAGETOOL_OUT"

RUSTUP_URL="https://static.rust-lang.org/rustup/dist/${RUST_TRIPLE}/rustup-init"
RUSTUP_OUT="$VENDOR/rustup-init"

if [ ! -s "$RUSTUP_OUT" ]; then
  echo "==> fetching rustup-init (${RUST_TRIPLE})"
  curl -sSL --retry 3 --retry-delay 2 -o "$RUSTUP_OUT.tmp" "$RUSTUP_URL"
  mv "$RUSTUP_OUT.tmp" "$RUSTUP_OUT"
fi
chmod +x "$RUSTUP_OUT"

NODE_VERSION="22.11.0"
NODE_URL="https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-${NODE_ARCH}.tar.xz"
NODE_OUT="$VENDOR/node-linux-${NODE_ARCH}.tar.xz"

if [ ! -s "$NODE_OUT" ]; then
  echo "==> fetching node ${NODE_VERSION} (${NODE_ARCH})"
  curl -sSL --retry 3 --retry-delay 2 -o "$NODE_OUT.tmp" "$NODE_URL"
  mv "$NODE_OUT.tmp" "$NODE_OUT"
fi

(cd "$VENDOR" && sha256sum "appimagetool-${APPIMAGE_ARCH}.AppImage" rustup-init "node-linux-${NODE_ARCH}.tar.xz") > "$VENDOR/SHA256SUMS"
echo "==> vendored:"
cat "$VENDOR/SHA256SUMS"
