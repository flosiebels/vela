#!/bin/sh
# Builds Vela.app next to this script, or in the folder named: ./bundle.sh /Applications
# installs it, replacing the one that is there.
#   VELA_FEATURES=updates   builds it as a release is built: looking for newer versions of itself
#   VELA_UNIVERSAL=1        builds it for Intel as well as for Apple Silicon (needs both targets:
#                           rustup target add aarch64-apple-darwin x86_64-apple-darwin)
#   VELA_SIGN="..."         signs it with that certificate (see below)
set -e
cd "$(dirname "$0")"
to="${1:-$(pwd)}"
# The version is said once, in Cargo.toml.
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
# Put together and signed where nothing else touches it: a synced folder (Desktop, iCloud) hangs
# attributes on files as they appear, and signing refuses a bundle that has any.
work="$(mktemp -d)"
app="$work/Vela.app"
mkdir -p "$app/Contents/MacOS"
if [ -n "$VELA_UNIVERSAL" ]; then
	# One file with a part for each kind of Mac. A Mac runs its own part and never reads the
	# other: measured, Vela starts and answers exactly as fast as built for that Mac alone.
	for target in aarch64-apple-darwin x86_64-apple-darwin; do
		cargo build --release --target "$target" ${VELA_FEATURES:+--features "$VELA_FEATURES"}
	done
	lipo -create -output "$app/Contents/MacOS/vela" target/aarch64-apple-darwin/release/vela target/x86_64-apple-darwin/release/vela
else
	cargo build --release ${VELA_FEATURES:+--features "$VELA_FEATURES"}
	cp target/release/vela "$app/Contents/MacOS/vela"
fi

# The icon, which Vela draws itself, in every size macOS asks for.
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
# macOS ties the permissions it gives (Accessibility, Full Disk Access, folders) to the signature.
# Signed for this Mac only ("-"), every build is a new app to it and has to be allowed again.
# Signed with a certificate, every build is the same app, and the permissions stay. So the
# certificate named in VELA_SIGN is used, or else the first "Apple Development" one in the keychain.
# A release is signed with a "Developer ID Application" one (see release.sh). Apple notarizes only
# what runs hardened, and hardened, Vela has to be entitled to the commands it has osascript send.
xattr -cr "$app"
identity="${VELA_SIGN:-$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Apple Development: [^"]*\)".*/\1/p' | head -1)}"
case "$identity" in
"Developer ID Application"*) set -- --options runtime --timestamp --entitlements vela.entitlements ;;
*) set -- ;;
esac
if [ -n "$identity" ] && codesign --force "$@" --sign "$identity" "$app" 2>/dev/null; then
	echo "Signed with a certificate: macOS keeps Vela's permissions across builds"
else
	codesign --force --sign - "$app" && echo "Signed for this Mac only: macOS will ask for Vela's permissions again" || echo "Vela.app is not signed: macOS will not remember its permissions"
fi
rm -rf "$to/Vela.app"
mv "$app" "$to/Vela.app"
rm -rf "$work"
echo "Built $to/Vela.app"
