#!/bin/sh
# Builds release binaries and packs them as a tarball and a .deb in dist/out/.
#   scripts/package-linux.sh [outdir]
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$root/dist/out}
cd "$root"
ver=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
arch=$(uname -m)
cargo build --release --bin litewall --bin litewalld --bin litewall-ui
mkdir -p "$out"

# Tarball
name="LiteWall-v$ver-linux-$arch"
stage=$(mktemp -d)
mkdir "$stage/$name"
cp target/release/litewall target/release/litewalld target/release/litewall-ui "$stage/$name/"
strip "$stage/$name/litewall" "$stage/$name/litewalld" "$stage/$name/litewall-ui"
cp dist/linux/install.sh dist/linux/litewalld.service dist/linux/litewalld.desktop \
   dist/linux/litewall.desktop \
   dist/linux/QUICKSTART.txt "$stage/$name/"
cp -r dist/linux/completions "$stage/$name/" # install.sh copies these to the user's shell folders
tar -C "$stage" -czf "$out/$name.tar.gz" "$name"

# .deb (system-wide; the daemon still runs per user)
debarch=$(dpkg --print-architecture 2>/dev/null || echo amd64)
deb="$stage/deb"
mkdir -p "$deb/DEBIAN" "$deb/usr/bin" "$deb/etc/xdg/autostart" "$deb/usr/share/applications" \
         "$deb/usr/lib/systemd/user" "$deb/usr/share/doc/litewall"
install -m 755 "$stage/$name/litewall" "$stage/$name/litewalld" "$stage/$name/litewall-ui" "$deb/usr/bin/"
sed 's|^Exec=.*|Exec=/usr/bin/litewall-ui|' dist/linux/litewall.desktop \
    > "$deb/usr/share/applications/litewall.desktop"
sed 's|^Exec=.*|Exec=/usr/bin/litewalld|' dist/linux/litewalld.desktop \
    > "$deb/etc/xdg/autostart/litewalld.desktop"
sed 's|^ExecStart=.*|ExecStart=/usr/bin/litewalld|' dist/linux/litewalld.service \
    > "$deb/usr/lib/systemd/user/litewalld.service"
cp dist/linux/QUICKSTART.txt "$deb/usr/share/doc/litewall/"
# The .deb has no install.sh, so its completions go to the system-wide folders.
install -Dm 644 dist/linux/completions/litewall.fish "$deb/usr/share/fish/vendor_completions.d/litewall.fish"
install -Dm 644 dist/linux/completions/litewall.bash "$deb/usr/share/bash-completion/completions/litewall"
install -Dm 644 dist/linux/completions/_litewall "$deb/usr/share/zsh/vendor-completions/_litewall"
cat > "$deb/DEBIAN/control" <<CTL
Package: litewall
Version: $ver
Architecture: $debarch
Maintainer: LiteWall
Depends: libc6 (>= 2.39), libegl1, libwayland-client0, libwayland-egl1, libx11-6, libxrandr2, libxfixes3, libgtk-4-1
Recommends: libmpv2
Section: x11
Priority: optional
Description: Lightweight live wallpaper engine
 Video, image and Wallpaper Engine scene wallpapers on X11 and wlroots
 Wayland compositors, paused when a window covers the monitor.
CTL
dpkg-deb --root-owner-group --build "$deb" "$out/litewall_${ver}_$debarch.deb" >/dev/null
rm -rf "$stage"
(cd "$out" && for f in "$name.tar.gz" "litewall_${ver}_$debarch.deb"; do sha256sum "$f" > "$f.sha256"; done)
ls -l "$out"
