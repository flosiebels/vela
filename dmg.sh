#!/bin/sh
# ./dmg.sh [folder] packages Vela.app. Finder automation arranges the window. VELA_SIGN signs the image.
set -e
at="$(cd "${1:-$(dirname "$0")}" && pwd)"
cd "$(dirname "$0")"
stop() {
	echo "$1" >&2
	exit 1
}
app="$at/Vela.app"
[ -d "$app" ] || stop "No Vela.app in $at: ./bundle.sh builds it"
[ ! -e /Volumes/Vela ] || stop "A disk named Vela is mounted: eject it first"

width=640
height=400
left=$((width / 4))
right=$((width - left))
middle=$((height / 2 - 14))
# Use the shorter title bar so the background reaches the bottom on every macOS version.
bar=28

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
disk="$work/disk"
mkdir -p "$disk/.background"
ditto "$app" "$disk/Vela.app"
ln -s /Applications "$disk/Applications"
"$app/Contents/MacOS/vela" --backdrop "$work/backdrop@2x.png" $width $height $((width / 2)) $middle
[ -f "$work/backdrop@2x.png" ] || stop "This Vela.app does not draw the picture for the window: build it again"
sips -z $height $width "$work/backdrop@2x.png" --out "$work/backdrop.png" >/dev/null
tiffutil -cathidpicheck "$work/backdrop.png" "$work/backdrop@2x.png" -out "$disk/.background/backdrop.tiff" 2>/dev/null

hdiutil create -quiet -srcfolder "$disk" -volname Vela -fs HFS+ -format UDRW "$work/draft.dmg"
hdiutil attach -quiet -readwrite -noverify -noautoopen "$work/draft.dmg"
trap 'hdiutil detach -quiet /Volumes/Vela 2>/dev/null; rm -rf "$work"' EXIT
osascript >/dev/null <<SCRIPT || stop "The Finder did not arrange the window. If it was not allowed to: System Settings, Privacy & Security, Automation"
tell application "Finder"
	tell disk "Vela"
		open
		tell container window
			set current view to icon view
			set toolbar visible to false
			set statusbar visible to false
			set bounds to {200, 140, 200 + $width, 140 + $bar + $height}
		end tell
		set look to icon view options of container window
		set arrangement of look to not arranged
		set icon size of look to 128
		set text size of look to 13
		set background picture of look to file ".background:backdrop.tiff"
		set position of item "Vela.app" to {$left, $middle}
		set position of item "Applications" to {$right, $middle}
		close
		open
		delay 1
		close
	end tell
end tell
SCRIPT
sync
rm -rf /Volumes/Vela/.fseventsd
hdiutil detach -quiet /Volumes/Vela
trap 'rm -rf "$work"' EXIT

rm -f "$at/Vela.dmg"
hdiutil convert -quiet "$work/draft.dmg" -format ULMO -o "$at/Vela.dmg"
if [ -n "$VELA_SIGN" ]; then
	codesign --force --timestamp --sign "$VELA_SIGN" "$at/Vela.dmg"
fi
echo "Built $at/Vela.dmg"
