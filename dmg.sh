#!/bin/sh
# Makes Vela.dmg of the Vela.app next to this script, or of the one in the folder named, and
# puts it next to that app: the disk image whose window shows Vela beside the Applications
# folder, to be dragged there. Build the app first: ./bundle.sh && ./dmg.sh
#   VELA_SIGN="..."   signs the image with that certificate (see release.sh)
# The Finder arranges the window, so macOS asks once whether the terminal may control it.
set -e
# Where the app is, found before leaving the folder that a path like "." is meant from.
at="$(cd "${1:-$(dirname "$0")}" && pwd)"
cd "$(dirname "$0")"
stop() {
	echo "$1" >&2
	exit 1
}
app="$at/Vela.app"
[ -d "$app" ] || stop "No Vela.app in $at: ./bundle.sh builds it"
# The Finder finds the disk by its name, and a second Vela would be mounted as "Vela 1".
[ ! -e /Volumes/Vela ] || stop "A disk named Vela is mounted: eject it first"

# The window, in points: how large it is inside, and where the middles of the two icons are,
# as far from its sides as from each other, and a little above its middle, since their names
# hang below them. The arrow that Vela draws is halfway between them.
width=640
height=400
left=$((width / 4))
right=$((width - left))
middle=$((height / 2 - 14))
# The Finder is told how large the window is with its title bar, which is 28 points high or,
# from macOS 26 on, 32: the lower one is added, so that the picture reaches the bottom on every Mac.
bar=28

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
disk="$work/disk"
mkdir -p "$disk/.background"
ditto "$app" "$disk/Vela.app"
ln -s /Applications "$disk/Applications"
# What is behind the icons, drawn by Vela itself as its icon is: one file with the picture
# for plain and for Retina displays.
"$app/Contents/MacOS/vela" --backdrop "$work/backdrop@2x.png" $width $height $((width / 2)) $middle
[ -f "$work/backdrop@2x.png" ] || stop "This Vela.app does not draw the picture for the window: build it again"
sips -z $height $width "$work/backdrop@2x.png" --out "$work/backdrop.png" >/dev/null
tiffutil -cathidpicheck "$work/backdrop.png" "$work/backdrop@2x.png" -out "$disk/.background/backdrop.tiff" 2>/dev/null

# A disk that can be written to, for the Finder to note down how its window looks (.DS_Store).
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
		-- Closed and opened again, the Finder writes down what it was told.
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

# Read only and compressed, which is what is handed out.
rm -f "$at/Vela.dmg"
hdiutil convert -quiet "$work/draft.dmg" -format ULMO -o "$at/Vela.dmg"
if [ -n "$VELA_SIGN" ]; then
	codesign --force --timestamp --sign "$VELA_SIGN" "$at/Vela.dmg"
fi
echo "Built $at/Vela.dmg"
