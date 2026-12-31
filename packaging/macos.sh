#!/usr/bin/env bash
# Builds, signs and notarizes target/dist/Niuma-<version>-macos-<arch>.dmg, and
# builds and signs the daemon's target/dist/niumad-<target>.tar.gz.
#
#     packaging/macos.sh [arm64|x64]      (default: this Mac's)
#
# Signs with $SIGN_IDENTITY, else the Developer ID Application certificate in
# the keychain. Notarizes with an App Store Connect API key ($APPLE_API_KEY_PATH,
# $APPLE_API_KEY_ID, $APPLE_API_ISSUER_ID); without one the image is only signed,
# and Gatekeeper refuses it on other Macs.
set -euo pipefail
cd "$(dirname "$0")/.."
# The image keeps the files' modes, and every user must be able to open the app.
umask 022

case "${1:-$(uname -m)}" in
    arm64) arch=arm64 triple=aarch64-apple-darwin ;;
    x64 | x86_64) arch=x64 triple=x86_64-apple-darwin ;;
    *) echo "usage: packaging/macos.sh [arm64|x64]" >&2; exit 2 ;;
esac
identity=${SIGN_IDENTITY:-Developer ID Application}
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Apple's timestamp and notary services drop a connection now and then.
retry() {
    local n
    for n in 1 2 3 4; do
        "$@" && return
        echo "failed (attempt $n): $1 $2" >&2
        sleep $((n * 15))
    done
    "$@"
}

rustup target add "$triple"
cargo build --release --locked --target "$triple" -p niuma -p niumad

# An Intel build runs under Rosetta here, only to write the bundle.
"target/$triple/release/niuma" bundle --out "$work/bundle" --version "$version"
mkdir "$work/image"
app="$work/image/Niuma.app"
mv "$work"/bundle/*.app "$app"
retry codesign --force --options runtime --timestamp --sign "$identity" "$app"
codesign --verify --strict --verbose=2 "$app"

ln -s /Applications "$work/image/Applications"
mkdir -p target/dist

# install.sh and `niumad update` download it by this name. They set no
# quarantine flag, so it needs no notarization.
retry codesign --force --options runtime --timestamp --sign "$identity" "target/$triple/release/niumad"
tar -C "target/$triple/release" -czf "target/dist/niumad-$triple.tar.gz" niumad
dmg="target/dist/Niuma-$version-macos-$arch.dmg"
# hdiutil's own estimate of the size can fall short.
size=$(($(du -sm "$work/image" | cut -f1) + 64))
hdiutil create -volname "Niuma $version" -srcfolder "$work/image" -size "${size}m" -ov -format UDZO "$dmg"
retry codesign --force --timestamp --sign "$identity" "$dmg"

if [ -z "${APPLE_API_KEY_PATH:-}" ]; then
    echo "APPLE_API_KEY_PATH is not set: $dmg is not notarized" >&2
    exit
fi

notary=(--key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER_ID")
submit() { xcrun notarytool submit "$dmg" "${notary[@]}" --output-format json >"$work/submit.json"; }
info() { xcrun notarytool info "$id" "${notary[@]}" --output-format json >"$work/info.json"; }
# Submitted once, then waited for: a dropped connection does not upload again.
retry submit
id=$(plutil -extract id raw "$work/submit.json")
echo "notarization $id"
retry xcrun notarytool wait "$id" "${notary[@]}" --timeout 1h || true
retry info
if [ "$(plutil -extract status raw "$work/info.json")" != Accepted ]; then
    cat "$work/info.json"
    xcrun notarytool log "$id" "${notary[@]}" || true
    exit 1
fi
retry xcrun stapler staple "$dmg"
spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
echo "$dmg"
