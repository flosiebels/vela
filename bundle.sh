#!/bin/sh
# ./bundle.sh [destination] replaces Vela.app. VELA_FEATURES=updates enables the updater.
# VELA_UNIVERSAL=1 requires both Darwin targets. VELA_SIGN overrides the signing identity.
set -e
to="$(cd "${1:-$(dirname "$0")}" && pwd)"
cd "$(dirname "$0")"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
# Build outside synced folders to avoid extended attributes that break signing.
work="$(mktemp -d)"
app="$work/Vela.app"
mkdir -p "$app/Contents/MacOS"
if [ -n "$VELA_UNIVERSAL" ]; then
	for target in aarch64-apple-darwin x86_64-apple-darwin; do
		cargo build --release --locked --target "$target" ${VELA_FEATURES:+--features "$VELA_FEATURES"}
	done
	lipo -create -output "$app/Contents/MacOS/vela" target/aarch64-apple-darwin/release/vela target/x86_64-apple-darwin/release/vela
else
	cargo build --release --locked ${VELA_FEATURES:+--features "$VELA_FEATURES"}
	cp target/release/vela "$app/Contents/MacOS/vela"
fi

mkdir -p "$app/Contents/Resources"
icons="$work/Vela.iconset"
mkdir "$icons"
"$app/Contents/MacOS/vela" --icon "$icons/icon_512x512@2x.png"
for size in 16 32 128 256 512; do
	sips -z $size $size "$icons/icon_512x512@2x.png" --out "$icons/icon_${size}x${size}.png" >/dev/null
	[ $size = 512 ] || sips -z $((size * 2)) $((size * 2)) "$icons/icon_512x512@2x.png" --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/Vela.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>Vela</string>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
	<key>CFBundleLocalizations</key>
	<array><string>en</string><string>de</string><string>fr</string><string>es</string><string>it</string><string>pt-BR</string><string>pt-PT</string><string>nl</string><string>sv</string><string>da</string><string>nb</string><string>fi</string><string>pl</string></array>
	<key>CFBundleIdentifier</key><string>com.siebels.vela</string>
	<key>CFBundleExecutable</key><string>vela</string>
	<key>CFBundleIconFile</key><string>Vela</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>$version</string>
	<key>CFBundleVersion</key><string>$version</string>
	<key>LSMinimumSystemVersion</key><string>12.0</string>
	<key>LSUIElement</key><true/>
	<key>NSHighResolutionCapable</key><true/>
	<key>NSAppleEventsUsageDescription</key><string>Vela's commands for the system, such as Empty Trash and Toggle Dark Mode, are carried out by Finder and System Events.</string>
</dict>
</plist>
PLIST
# Reuse the release identity so macOS retains permissions across builds.
xattr -cr "$app"
certificate() {
	security find-identity -v -p codesigning 2>/dev/null | sed -n "s/.*\"\($1: [^\"]*\)\".*/\1/p" | head -1
}
identity="${VELA_SIGN:-$(certificate "Developer ID Application")}"
identity="${identity:-$(certificate "Apple Development")}"
case "$identity" in
"Developer ID Application"*) set -- --options runtime --entitlements vela.entitlements --timestamp ;;
*) set -- ;;
esac
if [ -n "$identity" ] && { codesign --force "$@" --sign "$identity" "$app" 2>/dev/null || codesign --force "$@" --timestamp=none --sign "$identity" "$app" 2>/dev/null; }; then
	echo "Signed as $identity: macOS keeps Vela's permissions across builds"
else
	codesign --force --sign - "$app" && echo "Signed for this Mac only: macOS will ask for Vela's permissions again" || echo "Vela.app is not signed: macOS will not remember its permissions"
fi
if [ -d "$to/Vela.app" ]; then
	was="$(codesign -d -r- "$to/Vela.app" 2>/dev/null | sed -n 's/^designated => //p')"
	[ -z "$was" ] || codesign --verify -R="$was" "$app" 2>/dev/null || echo "Not signed as the Vela it replaces: macOS will ask for its permissions again"
fi
rm -rf "$to/Vela.app"
mv "$app" "$to/Vela.app"
rm -rf "$work"
echo "Built $to/Vela.app"
