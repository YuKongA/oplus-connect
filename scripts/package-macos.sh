#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${OUT_DIR:-${ROOT_DIR}/dist}"
APP_NAME="OPLUS Connect.app"
APP_DIR="${OUT_DIR}/${APP_NAME}"
GUI_MANIFEST="${ROOT_DIR}/oplus-connect-gui/Cargo.toml"
ICON_SRC="${ROOT_DIR}/oplus-connect-gui/assets/app-icon.png"
PLIST_SRC="${ROOT_DIR}/macos/Info.plist"
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:--}"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "error: scripts/package-macos.sh must be run on macOS" >&2
  exit 1
fi

plutil -lint "${PLIST_SRC}"

if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
  echo "Building oplus-connect-gui (release)..."
  cargo build --release --locked --manifest-path "${GUI_MANIFEST}"
fi

BIN_PATH="${BIN_PATH:-${ROOT_DIR}/oplus-connect-gui/target/release/oplus-connect-gui}"
if [[ ! -x "${BIN_PATH}" ]]; then
  echo "error: built binary not found at ${BIN_PATH}" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

ICONSET_DIR="${TMP_DIR}/AppIcon.iconset"
mkdir -p "${ICONSET_DIR}"

generate_icon() {
  local size="$1"
  local name="$2"
  sips -z "${size}" "${size}" "${ICON_SRC}" --out "${ICONSET_DIR}/${name}" >/dev/null
}

generate_icon 16   icon_16x16.png
generate_icon 32   icon_16x16@2x.png
generate_icon 32   icon_32x32.png
generate_icon 64   icon_32x32@2x.png
generate_icon 128  icon_128x128.png
generate_icon 256  icon_128x128@2x.png
generate_icon 256  icon_256x256.png
generate_icon 512  icon_256x256@2x.png
generate_icon 512  icon_512x512.png
generate_icon 1024 icon_512x512@2x.png

ICNS_PATH="${TMP_DIR}/AppIcon.icns"
iconutil -c icns "${ICONSET_DIR}" -o "${ICNS_PATH}"

rm -rf "${APP_DIR}"
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"
cp "${PLIST_SRC}" "${APP_DIR}/Contents/Info.plist"
cp "${BIN_PATH}" "${APP_DIR}/Contents/MacOS/oplus-connect-gui"
cp "${ICNS_PATH}" "${APP_DIR}/Contents/Resources/AppIcon.icns"
chmod +x "${APP_DIR}/Contents/MacOS/oplus-connect-gui"

echo "Signing ${APP_DIR} (identity: ${CODESIGN_IDENTITY})..."
codesign --force --deep --sign "${CODESIGN_IDENTITY}" "${APP_DIR}"
codesign --verify --deep --strict --verbose=2 "${APP_DIR}"

echo "Packaged macOS app bundle at: ${APP_DIR}"
