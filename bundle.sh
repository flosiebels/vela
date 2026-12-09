#!/bin/sh
# Builds Vela.app next to this script, or in the folder named: ./bundle.sh /Applications
# installs it, replacing the one that is there.
set -e
cd "$(dirname "$0")"
to="${1:-$(pwd)}"
cargo build --release
# Put together and signed where nothing else touches it: a synced folder (Desktop, iCloud) hangs
# attributes on files as they appear, and signing refuses a bundle that has any.
work="$(mktemp -d)"
app="$work/Vela.app"
mkdir -p "$app/Contents/MacOS"
cp target/release/vela "$app/Contents/MacOS/vela"

# The icon, which Vela draws itself, in every size macOS asks for.
mkdir -p "$app/Contents/Resources"
icons="$work/Vela.iconset"
mkdir "$icons"
target/release/vela --icon "$icons/icon_512x512@2x.png"
for size in 16 32 128 256 512; do
	sips -z $size $size "$icons/icon_512x512@2x.png" --out "$icons/icon_${size}x${size}.png" >/dev/null
	[ $size = 512 ] || sips -z $((size * 2)) $((size * 2)) "$icons/icon_512x512@2x.png" --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/Vela.icns"

cat > "$app/Contents/Info.plist" <<'PLIST'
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
# macOS ties the permissions it gives (Accessibility, Full Disk Access, folders) to the signature.
# Signed for this Mac only ("-"), every build is a new app to it and has to be allowed again.
# Signed with a certificate, every build is the same app, and the permissions stay. So the
# certificate named in VELA_SIGN is used, or else the first "Apple Development" one in the keychain.
xattr -cr "$app"
identity="${VELA_SIGN:-$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Apple Development: [^"]*\)".*/\1/p' | head -1)}"
if [ -n "$identity" ] && codesign --force --sign "$identity" "$app" 2>/dev/null; then
	echo "Signed with a certificate: macOS keeps Vela's permissions across builds"
else
	codesign --force --sign - "$app" && echo "Signed for this Mac only: macOS will ask for Vela's permissions again" || echo "Vela.app is not signed: macOS will not remember its permissions"
fi
rm -rf "$to/Vela.app"
mv "$app" "$to/Vela.app"
rm -rf "$work"
echo "Built $to/Vela.app"
