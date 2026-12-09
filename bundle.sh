#!/bin/sh
# Builds Vela.app next to this script. Move it to /Applications to install.
set -e
cd "$(dirname "$0")"
cargo build --release
rm -rf Vela.app
mkdir -p Vela.app/Contents/MacOS
cp target/release/vela Vela.app/Contents/MacOS/vela

# The icon, which Vela draws itself, in every size macOS asks for.
mkdir -p Vela.app/Contents/Resources
icons="$(mktemp -d)/Vela.iconset"
mkdir "$icons"
target/release/vela --icon "$icons/icon_512x512@2x.png"
for size in 16 32 128 256 512; do
	sips -z $size $size "$icons/icon_512x512@2x.png" --out "$icons/icon_${size}x${size}.png" >/dev/null
	[ $size = 512 ] || sips -z $((size * 2)) $((size * 2)) "$icons/icon_512x512@2x.png" --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o Vela.app/Contents/Resources/Vela.icns

cat > Vela.app/Contents/Info.plist <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>Vela</string>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
	<key>CFBundleLocalizations</key>
	<array><string>en</string><string>de</string><string>fr</string><string>es</string><string>it</string><string>pt-BR</string><string>pt-PT</string><string>nl</string><string>sv</string><string>da</string><string>nb</string><string>fi</string><string>pl</string></array>
	<key>CFBundleIdentifier</key><string>local.vela</string>
	<key>CFBundleExecutable</key><string>vela</string>
	<key>CFBundleIconFile</key><string>Vela</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>0.1.0</string>
	<key>CFBundleVersion</key><string>1</string>
	<key>LSMinimumSystemVersion</key><string>12.0</string>
	<key>LSUIElement</key><true/>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
# macOS ties the permissions it gives (Accessibility, Full Disk Access) to the signature. Signed
# for this Mac only ("-"), every build counts as a new app and has to be allowed again; with a
# certificate of yours, VELA_SIGN="Apple Development: …" ./bundle.sh, the permissions stay.
# Attributes that Finder or a synced folder hang on the files would make signing fail.
xattr -cr Vela.app
codesign --force --sign "${VELA_SIGN:--}" Vela.app 2>/dev/null || codesign --force --sign - Vela.app || echo "Vela.app is not signed: macOS will not remember its permissions"
echo "Built $(pwd)/Vela.app"
