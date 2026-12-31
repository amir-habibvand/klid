#!/bin/sh
# Builds Klid.app into the given folder (default: dist).
set -eu
cd "$(dirname "$0")/.."
out="${1:-dist}"
app="$out/Klid.app/Contents"
export MACOSX_DEPLOYMENT_TARGET=14.0
cargo build --release --locked --bin klid
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf "$out/Klid.app"
mkdir -p "$app/MacOS" "$app/Resources"
cp "${CARGO_TARGET_DIR:-target}/release/klid" "$app/MacOS/Klid"
cp packaging/Klid.icns "$app/Resources/"
cp -R skills "$app/Resources/"
sed "s/@VERSION@/$version/g" packaging/Info.plist > "$app/Info.plist"
# The hardened runtime stops other programs from reading the unlocked vault in memory.
# "-" signs without a certificate. Set SIGN_IDENTITY to use a real one.
codesign --force --options runtime --sign "${SIGN_IDENTITY:--}" "$out/Klid.app"
echo "Built $out/Klid.app"
