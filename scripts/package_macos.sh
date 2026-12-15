#!/usr/bin/env bash
# Build and sign the Reflet macOS application bundle.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="${REFLET_APP_PATH:-$ROOT/build/Reflet.app}"
BIN="$ROOT/target/release/reflet-ui"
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
cargo build --release -p reflet-ui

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

if [[ -f "$ROOT/build/AppIcon.iconset/icon_512x512@2x.png" ]]; then
  iconutil -c icns "$ROOT/build/AppIcon.iconset" -o "$APP/Contents/Resources/AppIcon.icns"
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
codesign --force --options runtime "${CODESIGN_KEYCHAIN_ARGS[@]}" --sign "$IDENTITY" "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

echo "built $APP"
echo "identity: $IDENTITY"
