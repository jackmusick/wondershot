#!/usr/bin/env bash
set -euo pipefail

if [ "$(uname -s)" != Darwin ] || [ "$#" -ne 2 ] || [ ! -x "$1" ]; then
    echo "Usage on macOS: $0 /path/to/release/wondershot-gpui output.dmg" >&2
    exit 2
fi

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
binary="$1"
output="$2"
scratch="$(mktemp -d)"
mount_dir="$scratch/mount"
trap 'if [ -d "$mount_dir/Wondershot.app" ]; then hdiutil detach "$mount_dir" -quiet; fi; rm -rf -- "$scratch"' EXIT
mkdir -p "$scratch/disk" "$mount_dir" "$(dirname "$output")"

app="$scratch/disk/Wondershot.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS"
install -m 755 "$binary" "$contents/MacOS/wondershot"
python3 "$root/scripts/prepare-macos-ffmpeg.py" --output "$contents/Resources" --companion-tools
cp "$root/src-tauri/icons/icon.icns" "$contents/Resources/WonderShot.icns"
version="$("$binary" --version | awk '{print $2}')"
python3 - "$root/src-tauri/Info.plist" "$contents/Info.plist" "$version" "$(git -C "$root" rev-parse HEAD)" <<'PY'
import plistlib
import sys

with open(sys.argv[1], "rb") as file:
    info = plistlib.load(file)
info.update({
    "CFBundleDisplayName": "Wondershot",
    "CFBundleName": "Wondershot",
    "CFBundleIdentifier": "io.github.jackmusick.wondershot",
    "CFBundleExecutable": "wondershot",
    "CFBundleIconFile": "WonderShot.icns",
    "CFBundlePackageType": "APPL",
    "CFBundleShortVersionString": sys.argv[3],
    "CFBundleVersion": sys.argv[3],
    "WondershotSourceCommit": sys.argv[4],
    "LSMinimumSystemVersion": "14.0",
    "NSHighResolutionCapable": True,
})
with open(sys.argv[2], "wb") as file:
    plistlib.dump(info, file)
PY

plutil -lint "$contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict --deep "$app"
ln -s /Applications "$scratch/disk/Applications"
hdiutil create -ov -format UDZO -volname "Wondershot" -srcfolder "$scratch/disk" "$output"
hdiutil attach "$output" -readonly -nobrowse -mountpoint "$mount_dir" -quiet
ditto "$mount_dir/Wondershot.app" "$scratch/Installed.app"
hdiutil detach "$mount_dir" -quiet

installed="$scratch/Installed.app"
codesign --verify --strict --deep "$installed"
installed_binary="$installed/Contents/MacOS/wondershot"
"$installed_binary" --self-check
# Exercise startup's real socket bind and teardown without opening a GUI.
env -u XDG_RUNTIME_DIR "$installed_binary" \
    --library "$scratch/launch-check/Library" --quit
for tool in ffmpeg ffprobe; do
    "$installed/Contents/Resources/$tool" -version > /dev/null
done
codesign --verify --strict "$installed/Contents/Resources/ffplay"
