#!/bin/sh
# Makes a .deb and a .tar.gz in dist/ from a finished release build.
# usage: packaging/linux/package.sh [DIRECTORY WITH THE PROGRAMS]
set -eu
cd "$(dirname "$0")/../.."
bin=${1:-${CARGO_TARGET_DIR:-target}/release}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
machine=$(uname -m)
case $machine in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; *) arch=$machine ;; esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/mr-ripper_${version}_$arch
install -Dm755 "$bin/mr-ripper" "$root/usr/bin/mr-ripper"
install -Dm755 "$bin/mrrip" "$root/usr/bin/mrrip"
install -Dm644 packaging/linux/mr-ripper.desktop "$root/usr/share/applications/mr-ripper.desktop"
install -Dm644 assets/icon-256.png "$root/usr/share/icons/hicolor/256x256/apps/mr-ripper.png"
install -Dm644 assets/icon.svg "$root/usr/share/icons/hicolor/scalable/apps/mr-ripper.svg"
for file in LICENSE-MIT LICENSE-APACHE NOTICE.md assets/fonts/*.txt; do
    install -Dm644 "$file" "$root/usr/share/doc/mr-ripper/$(basename "$file")"
done
mkdir -p dist
tar -C "$work" --owner=0 --group=0 -czf "dist/mr-ripper-$version-linux-$machine.tar.gz" "$(basename "$root")"
if command -v dpkg-deb > /dev/null; then
    mkdir "$root/DEBIAN"
    glibc=$(grep -ao 'GLIBC_2\.[0-9]*' "$bin/mr-ripper" "$bin/mrrip" | sed 's/.*GLIBC_//' | sort -Vu | tail -1)
    cat > "$root/DEBIAN/control" <<CONTROL
Package: mr-ripper
Version: $version
Architecture: $arch
Maintainer: Mr. Ripper authors <noreply@localhost>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: libc6 (>= $glibc), ffmpeg, libgl1, libxkbcommon0
Recommends: libbluray3 | libbluray2, xdg-desktop-portal, pkexec | policykit-1
Suggests: libdvdcss2, libaacs0, flatpak
Section: video
Priority: optional
Description: Rips CDs, DVDs, Blu-rays and 4K discs
 Saves films and episodes as MKV or MP4 and albums as FLAC, MP3 and more,
 with chapters, languages, tags and covers.
CONTROL
    dpkg-deb --build --root-owner-group "$root" "dist/mr-ripper_${version}_$arch.deb"
fi
ls -l dist
