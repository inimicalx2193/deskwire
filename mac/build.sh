#!/bin/bash
# Builds Deskwire.app and Deskwire.dmg in the "dist" folder. Run on a Mac:
#   bash mac/build.sh
# With UNIVERSAL=1 the app runs on both Apple silicon and Intel Macs.
set -euo pipefail
cd "$(dirname "$0")/.."

if ! xcode-select -p >/dev/null 2>&1; then
    echo "Apple's command line tools are missing. Install them with:  xcode-select --install"
    exit 1
fi
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
if ! command -v cargo >/dev/null; then
    echo "Rust is missing. Install it from https://rustup.rs and run this again."
    exit 1
fi

cargo test --release -p deskwire-core
target="${CARGO_TARGET_DIR:-target}"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' mac/Cargo.toml | head -1)"
export MACOSX_DEPLOYMENT_TARGET=11.0
if [ -n "${UNIVERSAL:-}" ]; then
    cargo build --release --locked -p deskwire-mac --target aarch64-apple-darwin --target x86_64-apple-darwin
    mkdir -p "$target/release"
    lipo -create -output "$target/release/deskwire" "$target"/{aarch64,x86_64}-apple-darwin/release/deskwire
    lipo -info "$target/release/deskwire"
else
    cargo build --release -p deskwire-mac
fi
app="dist/Deskwire.app"
rm -rf "$app" dist/Deskwire.dmg dist/dmg
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" dist/dmg
cp "$target/release/deskwire" "$app/Contents/MacOS/deskwire"
cp icon/deskwire.icns "$app/Contents/Resources/deskwire.icns"
cp THIRD-PARTY.txt "$app/Contents/Resources/"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>deskwire</string>
    <key>CFBundleIconFile</key><string>deskwire</string>
    <key>CFBundleIdentifier</key><string>local.deskwire.mac</string>
    <key>CFBundleName</key><string>Deskwire</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>2</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSLocalNetworkUsageDescription</key><string>Deskwire connects to your Windows computer on this network.</string>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
# Signed for this Mac only; no Apple developer account is needed.
codesign --force --sign - "$app"
codesign --verify --strict "$app"

cp -R "$app" dist/dmg/
ln -s /Applications dist/dmg/Applications
hdiutil create -quiet -volname Deskwire -srcfolder dist/dmg -format UDZO dist/Deskwire.dmg
rm -rf dist/dmg
echo "Done: $PWD/dist/Deskwire.dmg"
