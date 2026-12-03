#!/bin/sh
# Собрать локальный AppImage из уже собранного Linux-бинарника GrazySAI.
set -eu
version=${1:?"usage: tools/build-appimage.sh VERSION OUTPUT_DIR"}
output_dir=${2:?"usage: tools/build-appimage.sh VERSION OUTPUT_DIR"}
tool=${APPIMAGETOOL:?"set APPIMAGETOOL to the official appimagetool executable"}
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
binary="$root/target/release/GrazySAI"
test -x "$binary" || { echo "build GrazySAI first: $binary" >&2; exit 1; }
mkdir -p "$output_dir"
output_dir=$(CDPATH= cd -- "$output_dir" && pwd)
appdir="$output_dir/GrazySAI.AppDir"
rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/share/applications" "$appdir/usr/share/metainfo" \
    "$appdir/usr/share/icons/hicolor/256x256/apps" "$appdir/usr/share/doc/grazysai"
install -m 755 "$binary" "$appdir/usr/bin/GrazySAI"
install -m 644 "$root/assets/io.github.grazyping.GrazySAI.desktop" \
    "$appdir/usr/share/applications/io.github.grazyping.GrazySAI.desktop"
install -m 644 "$root/assets/io.github.grazyping.GrazySAI.metainfo.xml" \
    "$appdir/usr/share/metainfo/io.github.grazyping.GrazySAI.appdata.xml"
install -m 644 "$root/assets/grazysai.png" \
    "$appdir/usr/share/icons/hicolor/256x256/apps/io.github.grazyping.GrazySAI.png"
install -m 644 "$root/LICENSE" "$root/docs/manual.en.md" "$root/docs/manual.md" \
    "$appdir/usr/share/doc/grazysai/"
ln -s usr/bin/GrazySAI "$appdir/AppRun"
ln -s usr/share/applications/io.github.grazyping.GrazySAI.desktop \
    "$appdir/io.github.grazyping.GrazySAI.desktop"
ln -s usr/share/icons/hicolor/256x256/apps/io.github.grazyping.GrazySAI.png \
    "$appdir/io.github.grazyping.GrazySAI.png"
ln -s io.github.grazyping.GrazySAI.png "$appdir/.DirIcon"
ARCH=x86_64 "$tool" "$appdir" "$output_dir/GrazySAI-$version-x86_64.AppImage"
