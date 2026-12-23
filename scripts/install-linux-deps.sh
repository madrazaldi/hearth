#!/bin/sh
# Installs what GPUI, the keychain (libdbus) and the packaging tools need on a
# Debian/Ubuntu machine. CI uses it; developers can too.
#
#   scripts/install-linux-deps.sh            build and test dependencies
#   scripts/install-linux-deps.sh packaging  also what cargo-packager needs for an AppImage
set -eu

sudo=""
[ "$(id -u)" -eq 0 ] || sudo="sudo"

packages="
  build-essential clang pkg-config
  libfontconfig-dev libwayland-dev libxkbcommon-x11-dev libx11-xcb-dev libxcb1-dev
  libssl-dev libzstd-dev libasound2-dev libdbus-1-dev libvulkan1
"
if [ "${1:-}" = "packaging" ]; then
  # The AppImage tools are themselves AppImages and need FUSE (or extraction).
  packages="$packages libfuse2 file xdg-utils squashfs-tools ca-certificates curl"
fi

$sudo apt-get update
# shellcheck disable=SC2086
$sudo apt-get install -y --no-install-recommends $packages

# cargo-packager makes the AppRun it downloads executable for its owner only, and
# appimagetool refuses to package that. A copy that is already there is used as it is.
if [ "${1:-}" = "packaging" ] && [ "$(uname -m)" = "x86_64" ]; then
  tools="${XDG_CACHE_HOME:-$HOME/.cache}/.cargo-packager/AppImage"
  mkdir -p "$tools"
  curl -fsSL --retry 3 -o "$tools/AppRun-x86_64" https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-x86_64
  echo "f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f  $tools/AppRun-x86_64" | sha256sum -c -
  chmod 755 "$tools/AppRun-x86_64"
fi
