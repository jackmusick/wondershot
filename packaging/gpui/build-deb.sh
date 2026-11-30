#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 2 ] || [ ! -x "$1" ]; then
    echo "Usage: $0 /path/to/release/wondershot-gpui output.deb" >&2
    exit 2
fi

binary="$(realpath -- "$1")"
output="$(realpath -m -- "$2")"
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
package_dir="$(mktemp -d)"
trap 'rm -rf -- "$package_dir"' EXIT
chmod 0755 "$package_dir"

version="$("$binary" --version | awk '{print $2}')"
architecture="$(dpkg --print-architecture)"
glibc="$(readelf --version-info "$binary" | sed -nE 's/.*Name: GLIBC_([0-9.]+).*/\1/p' | sort -Vu | tail -n 1)"
test -n "$version" && test -n "$glibc"

app_id=io.github.jackmusick.wondershot.gpui
install -Dm755 "$binary" "$package_dir/usr/bin/wondershot-gpui"
install -Dm644 "$here/$app_id.desktop" "$package_dir/usr/share/applications/$app_id.desktop"
for size in 32 128; do
    install -Dm644 "$here/../../src-tauri/icons/${size}x${size}.png" \
        "$package_dir/usr/share/icons/hicolor/${size}x${size}/apps/$app_id.png"
done

mkdir -p "$package_dir/DEBIAN" "$(dirname "$output")"
cat > "$package_dir/DEBIAN/control" <<EOF
Package: wondershot-gpui
Version: $version
Architecture: $architecture
Maintainer: WonderShot contributors
Section: graphics
Priority: optional
Depends: libc6 (>= $glibc), libgcc-s1, libglib2.0-0t64 | libglib2.0-0, libgstreamer1.0-0, libgstreamer-plugins-base1.0-0, libxkbcommon0, libxkbcommon-x11-0, libegl1, libvulkan1, libwayland-client0, ffmpeg, xdg-desktop-portal
Recommends: gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-ugly, gstreamer1.0-pipewire, wl-clipboard
Description: WonderShot native GPUI preview
 Capture, annotate, and share screenshots and screen recordings.
EOF

dpkg-deb --root-owner-group --build "$package_dir" "$output"
