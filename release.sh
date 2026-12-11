#!/bin/sh
# Requires a Developer ID Application certificate, gh auth login and Finder automation.
# Store notarytool credentials as vela or set VELA_NOTARY. Keep the signing team stable.
# Publishes the Cargo.toml version as a GitHub release.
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
codesign --verify --deep --strict "$app"
codesign -dvv "$app" 2>&1 | grep -q "^Authority=Developer ID Application" || stop "Vela.app is not signed with the Developer ID certificate"
codesign -dvv "$app" 2>&1 | grep -q "^Timestamp=" || stop "Vela.app's signature has no timestamp: Apple's server for them was not reached"

ditto -c -k --keepParent "$app" "$out/Vela.zip"
xcrun notarytool submit "$out/Vela.zip" --keychain-profile "${VELA_NOTARY:-vela}" --wait
xcrun stapler staple "$app"
# Rebuild the update archive after stapling the ticket.
rm "$out/Vela.zip"
ditto -c -k --keepParent "$app" "$out/Vela.zip"
VELA_SIGN="$identity" ./dmg.sh "$out"
xcrun notarytool submit "$out/Vela.dmg" --keychain-profile "${VELA_NOTARY:-vela}" --wait
xcrun stapler staple "$out/Vela.dmg"

git tag "$tag" "$commit"
git push origin "$tag"
gh release create "$tag" "$out/Vela.dmg" "$out/Vela.zip" --title "Vela $version" --generate-notes
rm -rf "$out"
echo "Released Vela $version"
