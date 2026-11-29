#!/usr/bin/env bash
# tauri-action runs this on Linux in place of `bun tauri`, as
# `bash scripts/ci/tauri-linux.sh build <args>`. After the build it removes
# libwayland-client.so from the AppImage, writes the notices of every library
# linuxdeploy copied into it (scripts/ci/appimage-licenses.ts), after packing
# their sources into the appimage-sources release asset
# (scripts/ci/source-asset.ts, which exports APPIMAGE_SOURCES_ASSET), and,
# when the build made updater artifacts, signs the repacked AppImage again. tauri-action then uploads the
# repacked bytes and puts that signature in latest.json, so the AppImage
# people download and the one the in-app updater installs are the same file.
set -euo pipefail

# The AppImage tools tauri-bundler would otherwise download, the gtk and
# gstreamer plugins from their master branch, pinned and checked by SHA-256.
if [ "${1:-}" = "build" ]; then
  bun scripts/ci/appimage-tools.ts
fi

bun tauri "$@"

[ "${1:-}" = "build" ] || exit 0

profile=release
for arg in "$@"; do
  if [ "$arg" = "--debug" ]; then profile=debug; fi
done

appimage="$(find src-tauri/target -path "*/$profile/bundle/appimage/*.AppImage" -type f | head -1)"
if [ -z "$appimage" ]; then
  echo "No AppImage built, nothing to repack"
  exit 0
fi

root="$(pwd)"
main_binary="$(node -p "require('./src-tauri/tauri.conf.json').mainBinaryName")"
echo "Repacking $appimage without libwayland-client.so, with its library notices"
dir="$(cd "$(dirname "$appimage")" && pwd)"
name="$(basename "$appimage")"
(
  cd "$dir"
  chmod +x "$name"
  rm -rf squashfs-root
  "./$name" --appimage-extract > /dev/null
  find squashfs-root -name "libwayland-client.so*" -type f -print -delete

  # Package, exact source and copyright of every bundled library. Fails
  # when a library no Ubuntu package owns would ship. The sources tar is
  # packed and named by its SHA-256 before the notices that point at it.
  provenance="${RUNNER_TEMP:?}/gpl/appimage-provenance.json"
  bun "$root/scripts/ci/appimage-licenses.ts" inventory squashfs-root "$provenance" \
    --main-binary "$main_binary"
  asset="$(bun "$root/scripts/ci/source-asset.ts" "$provenance" \
    --kind appimage-sources --without-espeak-data \
    --prefix "${SOURCE_ASSET_PREFIX:?}" \
    --out-dir "${RUNNER_TEMP:?}/gpl" \
    --env-out "${GITHUB_ENV:?}")"
  bun "$root/scripts/ci/appimage-licenses.ts" notices squashfs-root "$provenance" \
    --asset-url "${RELEASE_DOWNLOAD:?}/$asset"

  if [ "$(uname -m)" = "aarch64" ]; then tool_arch=aarch64; else tool_arch=x86_64; fi
  tool="appimagetool-${tool_arch}.AppImage"
  wget -q "https://github.com/AppImage/AppImageKit/releases/download/continuous/${tool}"
  chmod +x "$tool"
  ARCH="$tool_arch" "./$tool" --no-appstream squashfs-root "$name"
  rm -rf squashfs-root "$tool"
)

if [ -f "$appimage.sig" ]; then
  rm "$appimage.sig"
  TAURI_PRIVATE_KEY="${TAURI_SIGNING_PRIVATE_KEY:?updater artifacts without a signing key}" \
    TAURI_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}" \
    bun tauri signer sign "$appimage" > /dev/null
  node scripts/release/verify-updater.mjs file "$appimage" "$appimage.sig"
fi

echo "libwayland-client.so removed from the AppImage"
