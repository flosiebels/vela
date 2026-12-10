#!/bin/sh
# Makes a release of the version in Cargo.toml: builds Vela as a release is built, has Apple
# notarize it, and publishes it on GitHub as v<version>, which is where every Vela that is
# out there looks for a newer one (see src/update.rs). Needs, once:
#   - a "Developer ID Application" certificate in the keychain
#   - xcrun notarytool store-credentials vela        (or another profile, named in VELA_NOTARY)
#   - gh auth login
#   - a yes when macOS asks whether the terminal may control the Finder (see dmg.sh)
# Every release has to be signed with the same certificate's team: Vela installs nothing else.
set -e
cd "$(dirname "$0")"
stop() {
	echo "$1" >&2
	exit 1
}
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
tag="v$version"
identity="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Developer ID Application: [^"]*\)".*/\1/p' | head -1)"
[ -n "$identity" ] || stop "No \"Developer ID Application\" certificate in the keychain"
[ -z "$(git status --porcelain)" ] || stop "There are changes that are not committed"
[ "$(git branch --show-current)" = main ] || stop "Releases are made from main"
git fetch --quiet --tags origin
commit="$(git rev-parse HEAD)"
[ "$commit" = "$(git rev-parse origin/main)" ] || stop "main is not what is on GitHub: push or pull first"
git rev-parse -q --verify "refs/tags/$tag" >/dev/null && stop "$tag exists already: raise the version in Cargo.toml"

out="$(mktemp -d)"
VELA_SIGN="$identity" VELA_FEATURES=updates VELA_UNIVERSAL=1 ./bundle.sh "$out"
app="$out/Vela.app"
# bundle.sh falls back to signing for this Mac only. That is no release.
codesign --verify --deep --strict "$app"
codesign -dvv "$app" 2>&1 | grep -q "^Authority=Developer ID Application" || stop "Vela.app is not signed with the Developer ID certificate"
# Nor is one without Apple's timestamp, which bundle.sh leaves out when it cannot be had.
codesign -dvv "$app" 2>&1 | grep -q "^Timestamp=" || stop "Vela.app's signature has no timestamp: Apple's server for them was not reached"

# Apple takes an archive and gives back a ticket, which is stapled to the app: what is
# published is made after that, so that the app in it has it.
ditto -c -k --keepParent "$app" "$out/Vela.zip"
xcrun notarytool submit "$out/Vela.zip" --keychain-profile "${VELA_NOTARY:-vela}" --wait
xcrun stapler staple "$app"
rm "$out/Vela.zip"
# Two things are published. The archive is what a Vela that is out there downloads. The disk
# image is what a person does: it opens as a window to drag Vela to Applications in, and being
# the first thing of Vela's that macOS sees, it is signed and gets a ticket of its own.
ditto -c -k --keepParent "$app" "$out/Vela.zip"
VELA_SIGN="$identity" ./dmg.sh "$out"
xcrun notarytool submit "$out/Vela.dmg" --keychain-profile "${VELA_NOTARY:-vela}" --wait
xcrun stapler staple "$out/Vela.dmg"

# The tag names what was checked and built above, whatever was committed while Apple took its time.
git tag "$tag" "$commit"
git push origin "$tag"
gh release create "$tag" "$out/Vela.dmg" "$out/Vela.zip" --title "Vela $version" --generate-notes
rm -rf "$out"
echo "Released Vela $version"
