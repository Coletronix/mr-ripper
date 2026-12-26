#!/bin/sh
# Makes "Mr. Ripper.app" and a .dmg in dist/ from finished release builds; run on a Mac.
# usage: packaging/macos/package.sh [DIRECTORY WITH THE PROGRAMS]
set -eu
cd "$(dirname "$0")/../.."
bin=${1:-${CARGO_TARGET_DIR:-target}/release}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app="$work/image/Mr. Ripper.app/Contents"
mkdir -p "$app/MacOS" "$app/Resources" "$work/icon.iconset"
cp "$bin/mr-ripper" "$bin/mrrip" "$app/MacOS/"
cp LICENSE-MIT LICENSE-APACHE NOTICE.md assets/fonts/*.txt "$app/Resources/"
for size in 16 32 128 256; do
    sips -z $size $size assets/icon-256.png --out "$work/icon.iconset/icon_${size}x$size.png" > /dev/null
done
sips -z 32 32 assets/icon-256.png --out "$work/icon.iconset/icon_16x16@2x.png" > /dev/null
sips -z 256 256 assets/icon-256.png --out "$work/icon.iconset/icon_128x128@2x.png" > /dev/null
iconutil -c icns "$work/icon.iconset" -o "$app/Resources/icon.icns"
cat > "$app/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Mr. Ripper</string>
  <key>CFBundleIdentifier</key><string>app.mr-ripper</string>
  <key>CFBundleExecutable</key><string>mr-ripper</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.video</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSRemovableVolumesUsageDescription</key><string>Mr. Ripper reads the disc in your drive.</string>
</dict></plist>
PLIST
# Signed for this machine only; a public release needs a Developer ID and notarization.
codesign --force --deep --sign - "$work/image/Mr. Ripper.app"
ln -s /Applications "$work/image/Applications"
mkdir -p dist
hdiutil create -volname "Mr. Ripper" -srcfolder "$work/image" -ov -format UDZO "dist/mr-ripper-$version-macos-$(uname -m).dmg"
