#!/usr/bin/env bash
# Usage: appimage.sh <binary> <output.AppImage>
set -euo pipefail
bin=$1 out=$2
root=$(cd "$(dirname "$0")/.." && pwd)
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

mkdir -p "$dir/AppDir/usr/bin"
install -m755 "$bin" "$dir/AppDir/usr/bin/open-shen-installer"
ln -s usr/bin/open-shen-installer "$dir/AppDir/AppRun"
cp "$root/assets/icon/open-shen-installer.png" "$dir/AppDir/"
cat > "$dir/AppDir/open-shen-installer.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Open Shen Installer
Exec=open-shen-installer
Icon=open-shen-installer
Categories=Utility;
EOF

curl -fsSLo "$dir/appimagetool" \
  https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
echo "ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0  $dir/appimagetool" | sha256sum -c -
chmod +x "$dir/appimagetool"
# CI runners have no FUSE.
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$dir/appimagetool" "$dir/AppDir" "$out"
