#!/bin/bash
set -e
cd "$(dirname "$0")/.."
BUILD="${1:-build}"
APP="$BUILD/Reflet.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BUILD/reflet" "$APP/Contents/MacOS/reflet"

if command -v swift >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  swift tools/make_icon.swift "$BUILD" >/dev/null
  iconutil -c icns "$BUILD/AppIcon.iconset" -o "$APP/Contents/Resources/AppIcon.icns"
fi

# Brand marks: white for dark mode, black for light mode (supplied artwork).
cp assets/mark.png "$APP/Contents/Resources/mark.png"
cp assets/mark-dark.png "$APP/Contents/Resources/mark-dark.png"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>fr.reflet.client</string>
  <key>CFBundleName</key><string>Reflet</string>
  <key>CFBundleDisplayName</key><string>Reflet</string>
  <key>CFBundleExecutable</key><string>reflet</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key>
  <string>Reflet utilise le réseau local pour trouver et connecter votre console PlayStation.</string>
</dict>
</plist>
PLIST
codesign --force --sign - "$APP" >/dev/null 2>&1 || true
echo "packaged: $APP"
