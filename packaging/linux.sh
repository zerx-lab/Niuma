#!/usr/bin/env bash
# Builds target/dist/Niuma-<version>-linux-<arch>.{deb,rpm,tar.gz} and the
# daemon's niumad-<target>.tar.gz for this machine's architecture. Needs nfpm
# (https://nfpm.goreleaser.com).
set -euo pipefail
cd "$(dirname "$0")/.."
umask 022

case "$(uname -m)" in
    x86_64) arch=x64 NFPM_ARCH=amd64 triple=x86_64-unknown-linux-gnu ;;
    aarch64 | arm64) arch=arm64 NFPM_ARCH=arm64 triple=aarch64-unknown-linux-gnu ;;
    *) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;;
esac
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
export VERSION NFPM_ARCH

cargo build --release --locked -p niuma -p niumad

mkdir -p target/dist
out="target/dist/Niuma-$VERSION-linux-$arch"
nfpm package --config packaging/linux/nfpm.yaml --packager deb --target "$out.deb"
nfpm package --config packaging/linux/nfpm.yaml --packager rpm --target "$out.rpm"

# The archive holds the same files, in one folder.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
folder="$work/niuma-$VERSION"
mkdir "$folder"
cp target/release/niuma packaging/linux/com.zerxlab.niuma.desktop LICENSE THIRD-PARTY-NOTICES.md "$folder/"
cp assets/icon/png/niuma-512.png "$folder/com.zerxlab.niuma.png"
tar -C "$work" -czf "$out.tar.gz" "niuma-$VERSION"

# install.sh and `niumad update` download it by this name.
daemon="target/dist/niumad-$triple.tar.gz"
tar -C target/release -czf "$daemon" niumad
ls -l "$out".* "$daemon"
