#!/usr/bin/env bash
# Build and sign the Reflet macOS application bundle.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="${REFLET_TARGET:-}"
APP="${REFLET_APP_PATH:-$ROOT/build/Reflet.app}"
if [[ -n "$TARGET" ]]; then
  BIN="$ROOT/target/$TARGET/release/reflet-ui"
else
  BIN="$ROOT/target/release/reflet-ui"
fi
SIGNING_KEYCHAIN="${REFLET_SIGNING_KEYCHAIN:-$HOME/Library/Keychains/reflet-signing.keychain-db}"
SIGNING_KEYCHAIN_PASSWORD="${REFLET_SIGNING_KEYCHAIN_PASSWORD:-reflet}"
CODESIGN_KEYCHAIN_ARGS=()
if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
  IDENTITY="$CODESIGN_IDENTITY"
elif [[ -f "$SIGNING_KEYCHAIN" ]] && security find-identity -v -p codesigning "$SIGNING_KEYCHAIN" 2>/dev/null | grep -q "Reflet Local Code Signing"; then
  # Stable local identity: TCC keeps Input Monitoring across rebuilds.
  IDENTITY="Reflet Local Code Signing"
  CODESIGN_KEYCHAIN_ARGS=(--keychain "$SIGNING_KEYCHAIN")
  security unlock-keychain -p "$SIGNING_KEYCHAIN_PASSWORD" "$SIGNING_KEYCHAIN" 2>/dev/null || true
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s \
    -k "$SIGNING_KEYCHAIN_PASSWORD" "$SIGNING_KEYCHAIN" >/dev/null 2>&1 || true
elif security find-identity -v -p codesigning 2>/dev/null | grep -q "Reflet Local Code Signing"; then
  IDENTITY="Reflet Local Code Signing"
else
  IDENTITY="-"
fi
VERSION="${REFLET_BUNDLE_VERSION:-0.1.0}"
BUILD="${REFLET_BUNDLE_BUILD:-1}"

cd "$ROOT"
if [[ "${REFLET_SKIP_BUILD:-0}" != "1" ]]; then
  if [[ -n "$TARGET" ]]; then
    cargo build --release --target "$TARGET" -p reflet-ui
  else
    cargo build --release -p reflet-ui
  fi
fi

if [[ ! -x "$BIN" ]]; then
  echo "missing release binary: $BIN" >&2
  exit 1
fi

mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m 755 "$BIN" "$APP/Contents/MacOS/reflet"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDisplayName</key>
  <string>Reflet</string>
  <key>CFBundleExecutable</key>
  <string>reflet</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>fr.reflet.client</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Reflet</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>$VERSION</string>
  <key>CFBundleVersion</key>
  <string>$BUILD</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSLocalNetworkUsageDescription</key>
  <string>Reflet utilise le réseau local pour trouver et connecter votre console PlayStation.</string>
  <key>NSMicrophoneUsageDescription</key>
  <string>Reflet utilise le microphone pour le chat vocal pendant une session Remote Play.</string>
  <key>NSBluetoothAlwaysUsageDescription</key>
  <string>Reflet utilise le Bluetooth pour recevoir les commandes de la manette.</string>
</dict>
</plist>
PLIST

plutil -lint "$APP/Contents/Info.plist" >/dev/null

ICONSET="$ROOT/build/AppIcon.iconset"
if [[ ! -f "$ICONSET/icon_512x512@2x.png" && -f "$ROOT/assets/icon.png" ]]; then
  mkdir -p "$ICONSET"
  for spec in \
    "16 icon_16x16.png" "32 icon_16x16@2x.png" \
    "32 icon_32x32.png" "64 icon_32x32@2x.png" \
    "128 icon_128x128.png" "256 icon_128x128@2x.png" \
    "256 icon_256x256.png" "512 icon_256x256@2x.png" \
    "512 icon_512x512.png" "1024 icon_512x512@2x.png"; do
    set -- $spec
    sips -z "$1" "$1" "$ROOT/assets/icon.png" --out "$ICONSET/$2" >/dev/null
  done
fi
if [[ -f "$ICONSET/icon_512x512@2x.png" ]]; then
  iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
fi
if [[ -f "$ROOT/crates/reflet-ui/assets/mark.png" ]]; then
  cp "$ROOT/crates/reflet-ui/assets/mark.png" "$APP/Contents/Resources/mark.png"
fi
if [[ -f "$ROOT/crates/reflet-ui/assets/mark-dark.png" ]]; then
  cp "$ROOT/crates/reflet-ui/assets/mark-dark.png" "$APP/Contents/Resources/mark-dark.png"
fi

# Reflet is intentionally not sandboxed: its existing configuration and PSN
# registration live in the user's Application Support directory. Hardened
# runtime plus stable signing keeps TCC permissions attributable to the app.
TIMESTAMP_ARGS=()
if [[ "$IDENTITY" != "-" ]]; then
  # Notarization requires a secure timestamp on a Developer ID signature.
  TIMESTAMP_ARGS=(--timestamp)
fi
# bash 3.2 (macOS) treats an empty array expansion as unset under `set -u`.
if [[ ${#CODESIGN_KEYCHAIN_ARGS[@]} -gt 0 ]]; then
  codesign --force --options runtime \
    ${TIMESTAMP_ARGS[@]+"${TIMESTAMP_ARGS[@]}"} \
    "${CODESIGN_KEYCHAIN_ARGS[@]}" --sign "$IDENTITY" "$APP"
else
  codesign --force --options runtime \
    ${TIMESTAMP_ARGS[@]+"${TIMESTAMP_ARGS[@]}"} --sign "$IDENTITY" "$APP"
fi
codesign --verify --deep --strict --verbose=2 "$APP"

DMG="${REFLET_DMG_PATH:-}"
if [[ -n "$DMG" ]]; then
  STAGE="$(mktemp -d)"
  cp -R "$APP" "$STAGE/Reflet.app"
  ln -s /Applications "$STAGE/Applications"
  # Finder layout template: background picture and icon positions
  # (.DS_Store refers to the "Reflet" volume name, matching -volname below).
  if [[ -d "$ROOT/assets/dmg" ]]; then
    mkdir -p "$STAGE/.background"
    [[ -f "$ROOT/assets/dmg/background.png" ]] && \
      cp "$ROOT/assets/dmg/background.png" "$STAGE/.background/background.png"
    [[ -f "$ROOT/assets/dmg/.DS_Store" ]] && \
      cp "$ROOT/assets/dmg/.DS_Store" "$STAGE/.DS_Store"
  fi
  rm -f "$DMG"
  hdiutil create -volname "Reflet" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null
  rm -rf "$STAGE"
  echo "built $DMG"
fi

echo "built $APP"
echo "identity: $IDENTITY"
