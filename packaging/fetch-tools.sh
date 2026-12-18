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

fetch_url() {
  local url="$1" out="$2"
  local auth_args=()
  if [ -n "${GITHUB_TOKEN:-}" ] && [[ "$url" == https://github.com/* ]]; then
    auth_args=(-H "Authorization: Bearer ${GITHUB_TOKEN}")
  fi
  curl -fsSL --retry 5 --retry-delay 3 "${auth_args[@]}" -o "$out.tmp" "$url"
  mv "$out.tmp" "$out"
}

APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${APPIMAGE_ARCH}.AppImage"
APPIMAGETOOL_OUT="$VENDOR/appimagetool-${APPIMAGE_ARCH}.AppImage"

if [ ! -s "$APPIMAGETOOL_OUT" ]; then
  echo "==> fetching appimagetool (${APPIMAGE_ARCH})"
  fetch_url "$APPIMAGETOOL_URL" "$APPIMAGETOOL_OUT"
fi
chmod +x "$APPIMAGETOOL_OUT"

RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-${APPIMAGE_ARCH}"
RUNTIME_OUT="$VENDOR/runtime-${APPIMAGE_ARCH}"

if [ ! -s "$RUNTIME_OUT" ]; then
  echo "==> fetching type2-runtime (${APPIMAGE_ARCH})"
  fetch_url "$RUNTIME_URL" "$RUNTIME_OUT"
fi
chmod +x "$RUNTIME_OUT"

RUSTUP_URL="https://static.rust-lang.org/rustup/dist/${RUST_TRIPLE}/rustup-init"
RUSTUP_OUT="$VENDOR/rustup-init"

if [ ! -s "$RUSTUP_OUT" ]; then
  echo "==> fetching rustup-init (${RUST_TRIPLE})"
  fetch_url "$RUSTUP_URL" "$RUSTUP_OUT"
fi
chmod +x "$RUSTUP_OUT"

NODE_VERSION="22.11.0"
NODE_URL="https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-${NODE_ARCH}.tar.xz"
NODE_OUT="$VENDOR/node-linux-${NODE_ARCH}.tar.xz"

if [ ! -s "$NODE_OUT" ]; then
  echo "==> fetching node ${NODE_VERSION} (${NODE_ARCH})"
  fetch_url "$NODE_URL" "$NODE_OUT"
fi

(cd "$VENDOR" && sha256sum "appimagetool-${APPIMAGE_ARCH}.AppImage" "runtime-${APPIMAGE_ARCH}" rustup-init "node-linux-${NODE_ARCH}.tar.xz") > "$VENDOR/SHA256SUMS"
echo "==> vendored:"
cat "$VENDOR/SHA256SUMS"
