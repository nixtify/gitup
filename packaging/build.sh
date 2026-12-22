#!/usr/bin/env bash
# Builds the .deb and the AppImage on Ubuntu 24.04. The results end up in dist/.
set -euo pipefail
cd "$(dirname "$0")/.."

id=io.github.nixtify.gitup
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
work=$PWD/target/packaging
prefix=$work/prefix
rm -rf "$work/root" "$work/AppDir"
mkdir -p "$work" dist

fetch() { # url sha256 file
  [ -f "$3" ] || curl --fail --silent --show-error --location --retry 3 --output "$3" "$1"
  echo "$2  $3" | sha256sum --check --quiet
}

# Ubuntu 24.04 has no gtk4-layer-shell, so gitup brings its own.
if [ ! -f "$prefix/lib/pkgconfig/gtk4-layer-shell-0.pc" ]; then
  fetch https://github.com/wmww/gtk4-layer-shell/archive/refs/tags/v1.3.0.tar.gz \
    1ebb01ab14e98afd1727f68f64981c37bd23305b1f131f5667c02b94cf593192 "$work/layer-shell.tar.gz"
  rm -rf "$work/layer-shell" && mkdir "$work/layer-shell"
  tar -xzf "$work/layer-shell.tar.gz" -C "$work/layer-shell" --strip-components=1
  meson setup "$work/layer-shell/build" "$work/layer-shell" --prefix="$prefix" --libdir=lib \
    --buildtype=release -Dexamples=false -Ddocs=false -Dtests=false -Dintrospection=false -Dvapi=false
  meson install -C "$work/layer-shell/build"
fi

PKG_CONFIG_PATH=$prefix/lib/pkgconfig LD_LIBRARY_PATH=$prefix/lib \
  RUSTFLAGS='-C link-arg=-Wl,-rpath,$ORIGIN/../lib/gitup' \
  cargo build --release --locked --target-dir "$work/cargo"

root=$work/root
install -Dm755 "$work/cargo/release/gitup" "$root/usr/bin/gitup"
install -Dm644 "$prefix/lib/libgtk4-layer-shell.so.0" "$root/usr/lib/gitup/libgtk4-layer-shell.so.0"
strip --strip-unneeded "$root/usr/lib/gitup/libgtk4-layer-shell.so.0"
install -Dm644 "data/$id.desktop" -t "$root/usr/share/applications"
install -Dm644 "data/$id.svg" -t "$root/usr/share/icons/hicolor/scalable/apps"
install -Dm644 "data/$id.metainfo.xml" -t "$root/usr/share/metainfo"
install -Dm644 "$work/layer-shell/LICENSE" "$root/usr/share/doc/gitup/gtk4-layer-shell.txt"
install -Dm644 LICENSE "$root/usr/share/doc/gitup/copyright"

deb() {
  local arch depends
  arch=$(dpkg --print-architecture)
  mkdir -p "$work/shlibs/debian" "$root/DEBIAN"
  echo 'Source: gitup' > "$work/shlibs/debian/control"
  depends=$(cd "$work/shlibs" && dpkg-shlibdeps -O -l"$root/usr/lib/gitup" \
    -e"$root/usr/bin/gitup" -e"$root/usr/lib/gitup/libgtk4-layer-shell.so.0" | sed -n 's/^shlibs:Depends=//p')
  cat > "$root/DEBIAN/control" <<CONTROL
Package: gitup
Version: $version
Architecture: $arch
Maintainer: nixtify <nixtify@users.noreply.github.com>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $depends, git, ca-certificates, librsvg2-common
Recommends: gh, git-lfs
Section: utils
Priority: optional
Homepage: https://github.com/nixtify/gitup
Description: Back up your GitHub repositories, version by version
CONTROL
  dpkg-deb --root-owner-group --build "$root" "dist/gitup_${version}_$arch.deb"
}

appimage() {
  local app=$work/AppDir loaders module
  mkdir -p "$app/apprun-hooks"
  cp -r "$root/usr" "$app/usr"

  # GTK needs its settings schemas, and the SVG loader for its own symbols.
  install -Dm644 /usr/share/glib-2.0/schemas/org.gtk.gtk4.Settings.*.xml -t "$app/usr/share/glib-2.0/schemas"
  glib-compile-schemas "$app/usr/share/glib-2.0/schemas"
  loaders=$(pkg-config --variable=gdk_pixbuf_moduledir gdk-pixbuf-2.0)
  module=$loaders/libpixbufloader-svg.so
  "$loaders/../../gdk-pixbuf-query-loaders" "$module" | sed "s|$loaders/||" > "$app/usr/lib/loaders.cache"
  cp packaging/apprun-hook.sh "$app/apprun-hooks/gitup.sh"

  fetch https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-x86_64.AppImage \
    c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d "$work/linuxdeploy"
  chmod +x "$work/linuxdeploy"
  LD_LIBRARY_PATH=$app/usr/lib/gitup APPIMAGE_EXTRACT_AND_RUN=1 \
    LDAI_OUTPUT="dist/gitup-$version-x86_64.AppImage" "$work/linuxdeploy" --appdir "$app" \
    --executable "$app/usr/bin/gitup" --library "$module" \
    --desktop-file "$app/usr/share/applications/$id.desktop" \
    --icon-file "$app/usr/share/icons/hicolor/scalable/apps/$id.svg" --output appimage
}

deb
appimage
ls -l dist
