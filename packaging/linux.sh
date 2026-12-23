#!/bin/bash
# Make the AppImage from a built program: packaging/linux.sh PROGRAM OUTPUT_FILE
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fetch() { # URL SHA256 FILE
  curl -fsSL "$1" -o "$3"
  echo "$2  $3" | sha256sum -c --quiet
  chmod +x "$3"
}
fetch https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage \
  ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 "$work/tool"
fetch https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 \
  2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d "$work/runtime"

dir="$work/Notifier.AppDir"
install -Dm755 "$1" "$dir/usr/bin/notifier"
# Libraries for windows that a minimal desktop may lack. The program finds them through its
# rpath; the C library, X11 and fontconfig have to come from the system.
for lib in libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb-xkb.so.1 libXcursor.so.1 libXi.so.6 libXrender.so.1 libXfixes.so.3 libXext.so.6; do
  path=$(ldconfig -p | awk -v l="$lib" '$1 == l && /x86-64/ && !n++ { print $NF }')
  [ -n "$path" ] || { echo "$lib is missing on this computer" >&2; exit 1; }
  install -Dm644 "$(readlink -f "$path")" "$dir/usr/lib/$lib"
done
ln -s usr/bin/notifier "$dir/AppRun"
cp "$here/notifier.desktop" "$dir/"
magick=$(command -v magick || command -v convert)
"$magick" "$here/icon.png" -resize 256x256 "$dir/notifier.png"
ln -s notifier.png "$dir/.DirIcon"
ARCH=x86_64 "$work/tool" --appimage-extract-and-run --no-appstream --runtime-file "$work/runtime" "$dir" "$2"
