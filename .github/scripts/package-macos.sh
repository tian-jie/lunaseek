#!/bin/sh
set -eu

target="$1"
archive="$2"
version="${3#v}"

app="dist/LunaSeek.app"
mkdir -p "$app/Contents/MacOS"
cp "target/${target}/release/lunaseek" "$app/Contents/MacOS/lunaseek"
chmod +x "$app/Contents/MacOS/lunaseek"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>LunaSeek</string>
  <key>CFBundleDisplayName</key>
  <string>LunaSeek</string>
  <key>CFBundleIdentifier</key>
  <string>com.lunaseek.app</string>
  <key>CFBundleVersion</key>
  <string>${version}</string>
  <key>CFBundleShortVersionString</key>
  <string>${version}</string>
  <key>CFBundleExecutable</key>
  <string>lunaseek</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
EOF

ditto -c -k --keepParent "$app" "$archive"
