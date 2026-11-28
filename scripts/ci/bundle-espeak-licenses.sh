#!/usr/bin/env bash
# Puts the license texts and the source pointer of the bundled espeak-ng
# (and pcaudiolib, when its library was bundled) next to the binaries in
# <dest>, so every installer ships them alongside the GPL-3 code.
#
# usage: bundle-espeak-licenses.sh <dest> <packager>
#   <dest>      directory holding espeak-ng or espeak-ng.exe
#   <packager>  homebrew | debian | msi (where the binaries came from)
#
# Versions are read from the bundled binary and the package manager.
# ESPEAK_VERSION and PCAUDIO_VERSION override the detection (tests use them).
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $0 <dest> <homebrew|debian|msi>" >&2
  exit 2
fi
DEST="$1"
PACKAGER="$2"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
LICENSES="$ROOT/licenses"

case "$PACKAGER" in
  homebrew | debian | msi) ;;
  *)
    echo "unknown packager: $PACKAGER" >&2
    exit 2
    ;;
esac

BIN=""
for candidate in "$DEST/espeak-ng" "$DEST/espeak-ng.exe"; do
  if [ -f "$candidate" ]; then
    BIN="$candidate"
    break
  fi
done
if [ -z "$BIN" ]; then
  echo "no espeak-ng binary in $DEST" >&2
  exit 1
fi

version_of() {
  grep -oE '[0-9]+\.[0-9]+(\.[0-9]+)?' | head -1
}

ESPEAK_VERSION="${ESPEAK_VERSION:-$("$BIN" --version 2>/dev/null | version_of || true)}"
if [ -z "$ESPEAK_VERSION" ]; then
  echo "could not read the espeak-ng version from $BIN" >&2
  exit 1
fi

for f in COPYING COPYING.APACHE COPYING.BSD2 COPYING.UCD; do
  cp "$LICENSES/espeak-ng/$f" "$DEST/$f"
done

HAS_PCAUDIO=0
for lib in "$DEST"/libpcaudio*; do
  if [ -f "$lib" ]; then
    HAS_PCAUDIO=1
    break
  fi
done

if [ "$HAS_PCAUDIO" = 1 ]; then
  cp "$LICENSES/pcaudiolib/COPYING" "$DEST/COPYING.pcaudiolib"
  if [ -z "${PCAUDIO_VERSION:-}" ]; then
    case "$PACKAGER" in
      homebrew) PCAUDIO_VERSION="$(brew list --versions pcaudiolib 2>/dev/null | awk '{print $2}' || true)" ;;
      debian) PCAUDIO_VERSION="$(dpkg-query -W -f='${Version}' libpcaudio0 2>/dev/null || true)" ;;
    esac
  fi
  PCAUDIO_VERSION="${PCAUDIO_VERSION:-unknown}"
fi

case "$PACKAGER" in
  homebrew) ORIGIN="Built by Homebrew (formula espeak-ng): https://formulae.brew.sh/formula/espeak-ng" ;;
  debian) ORIGIN="Debian/Ubuntu package espeak-ng, whose source is available with 'apt-get source espeak-ng' and at https://launchpad.net/ubuntu/+source/espeak-ng" ;;
  msi) ORIGIN="Official Windows installer: https://github.com/espeak-ng/espeak-ng/releases/tag/$ESPEAK_VERSION" ;;
esac

{
  echo "Third-party software bundled in this directory"
  echo
  echo "eSpeak NG $ESPEAK_VERSION"
  echo "License: GPL-3.0-or-later (COPYING). Parts under BSD-2-Clause (COPYING.BSD2),"
  echo "Unicode data license (COPYING.UCD) and Apache-2.0 (COPYING.APACHE)."
  echo "Source: https://github.com/espeak-ng/espeak-ng/archive/refs/tags/$ESPEAK_VERSION.tar.gz"
  echo "$ORIGIN"
  echo "fazer.ai reader runs espeak-ng as a separate program. The source code is not modified."
  case "$PACKAGER" in
    homebrew) echo "The only change to the binaries is the library search path (install_name_tool), so they load the libraries in this directory." ;;
    debian) echo "The only change to the binary is the library search path (patchelf --set-rpath), so it loads the libraries in this directory." ;;
  esac
  if [ "$HAS_PCAUDIO" = 1 ]; then
    echo
    echo "pcaudiolib $PCAUDIO_VERSION"
    echo "License: GPL-3.0-or-later (COPYING.pcaudiolib)."
    PCAUDIO_TAG="$(printf '%s' "$PCAUDIO_VERSION" | version_of || true)"
    if [ -n "$PCAUDIO_TAG" ]; then
      echo "Source: https://github.com/espeak-ng/pcaudiolib/archive/refs/tags/$PCAUDIO_TAG.tar.gz"
    else
      echo "Source: https://github.com/espeak-ng/pcaudiolib"
    fi
  fi
} >"$DEST/SOURCE.txt"

echo "espeak-ng $ESPEAK_VERSION licenses written to $DEST (pcaudiolib: $HAS_PCAUDIO)"
