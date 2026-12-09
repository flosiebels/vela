#!/bin/sh
# Builds Vela.app next to this script. Move it to /Applications to install.
set -e
cd "$(dirname "$0")"
cargo build --release
rm -rf Vela.app
mkdir -p Vela.app/Contents/MacOS
cp target/release/vela Vela.app/Contents/MacOS/vela
cat > Vela.app/Contents/Info.plist <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>Vela</string>
	<key>CFBundleIdentifier</key><string>local.vela</string>
	<key>CFBundleExecutable</key><string>vela</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>0.1.0</string>
	<key>CFBundleVersion</key><string>1</string>
	<key>LSMinimumSystemVersion</key><string>12.0</string>
	<key>LSUIElement</key><true/>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
codesign --force --sign - Vela.app 2>/dev/null || true
echo "Built $(pwd)/Vela.app"
