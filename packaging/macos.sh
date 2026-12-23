#!/bin/sh
# Make Notifier.app from a built program: packaging/macos.sh PROGRAM VERSION OUTPUT_FOLDER
set -eu
here=$(cd "$(dirname "$0")" && pwd)
app="$3/Notifier.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$1" "$app/Contents/MacOS/notifier"
set_=$(mktemp -d)/icon.iconset
mkdir "$set_"
for s in 16 32 128 256 512; do
  sips -z $s $s "$here/icon.png" --out "$set_/icon_${s}x$s.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) "$here/icon.png" --out "$set_/icon_${s}x$s@2x.png" >/dev/null
done
iconutil -c icns "$set_" -o "$app/Contents/Resources/icon.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>io.github.gbrohammer.notifier</string>
  <key>CFBundleName</key><string>Notifier</string>
  <key>CFBundleExecutable</key><string>notifier</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$2</string>
  <key>CFBundleVersion</key><string>$2</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
# Without an Apple developer account, the signature only protects against damage.
codesign --force --sign - "$app"
