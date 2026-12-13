#!/bin/sh
# Installs LiteWall for the current user (no root needed).
#   ./install.sh             binaries to ~/.local/bin, start at login via XDG autostart
#   ./install.sh --systemd   start at login via a systemd user service instead
#   ./install.sh --uninstall remove everything this script installed (config is kept)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin="$HOME/.local/bin"
autostart="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"

case "${1:-}" in
--uninstall)
    "$bin/litewall" quit 2>/dev/null || true
    systemctl --user disable --now litewalld.service 2>/dev/null || true
    rm -f "$bin/litewall" "$bin/litewalld" "$autostart/litewalld.desktop" "$units/litewalld.service"
    echo "LiteWall removed (settings in ~/.config/litewall were kept)."
    exit 0 ;;
esac

if ! { ldconfig -p 2>/dev/null || /sbin/ldconfig -p 2>/dev/null; } | grep -q 'libmpv\.so'; then
    echo "note: libmpv was not found. Video wallpapers need it:"
    echo "      Debian/Ubuntu: sudo apt install libmpv2    Fedora: sudo dnf install mpv-libs"
    echo "      Arch: sudo pacman -S mpv"
fi

mkdir -p "$bin"
install -m 755 "$here/litewall" "$here/litewalld" "$bin/"

if [ "${1:-}" = "--systemd" ]; then
    mkdir -p "$units"
    install -m 644 "$here/litewalld.service" "$units/"
    systemctl --user daemon-reload
    systemctl --user enable --now litewalld.service
    echo "LiteWall installed; the daemon runs as a systemd user service."
else
    mkdir -p "$autostart"
    sed "s|^Exec=.*|Exec=$bin/litewalld|" "$here/litewalld.desktop" > "$autostart/litewalld.desktop"
    "$bin/litewall" start >/dev/null 2>&1 || true
    echo "LiteWall installed; the daemon starts at login (XDG autostart)."
fi
case ":$PATH:" in *":$bin:"*) ;; *) echo "note: add $bin to your PATH to use the litewall command." ;; esac
echo "Try: litewall set all ~/Videos/loop.mp4"
