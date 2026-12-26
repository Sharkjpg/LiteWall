#!/bin/sh
# Installs LiteWall for the current user (no root needed).
#   ./install.sh             binaries to ~/.local/bin, start at login via XDG autostart
#   ./install.sh --systemd   start at login via a systemd user service instead
#   ./install.sh --uninstall remove everything this script installed (config is kept)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin="$HOME/.local/bin"
autostart="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
# Per-user folders where each shell looks for completions.
fishc="${XDG_CONFIG_HOME:-$HOME/.config}/fish/completions"
bashc="${XDG_DATA_HOME:-$HOME/.local/share}/bash-completion/completions"
zshc="${XDG_DATA_HOME:-$HOME/.local/share}/zsh/site-functions"

case "${1:-}" in
--uninstall)
    "$bin/litewall" quit 2>/dev/null || true
    systemctl --user disable --now litewalld.service 2>/dev/null || true
    rm -f "$bin/litewall" "$bin/litewalld" "$bin/litewall-ui" "$autostart/litewalld.desktop" \
        "$units/litewalld.service" "$apps/litewall.desktop"
    rm -f "$fishc/litewall.fish" "$bashc/litewall" "$zshc/_litewall"
    echo "LiteWall removed (settings in ~/.config/litewall were kept)."
    exit 0 ;;
esac

if ! { ldconfig -p 2>/dev/null || /sbin/ldconfig -p 2>/dev/null; } | grep -q 'libmpv\.so'; then
    echo "note: libmpv was not found. Video wallpapers need it:"
    echo "      Debian/Ubuntu: sudo apt install libmpv2    Fedora: sudo dnf install mpv-libs"
    echo "      Arch: sudo pacman -S mpv"
fi

if ! { ldconfig -p 2>/dev/null || /sbin/ldconfig -p 2>/dev/null; } | grep -q 'libgtk-4\.so'; then
    echo "note: GTK 4 was not found. The LiteWall window (litewall-ui) needs it:"
    echo "      Debian/Ubuntu: sudo apt install libgtk-4-1    Fedora: sudo dnf install gtk4"
    echo "      Arch: sudo pacman -S gtk4"
fi

mkdir -p "$bin" "$apps"
install -m 755 "$here/litewall" "$here/litewalld" "$here/litewall-ui" "$bin/"
sed "s|^Exec=.*|Exec=$bin/litewall-ui|" "$here/litewall.desktop" > "$apps/litewall.desktop"
# Tab completion; bash and zsh look files up by these names, so the bash one loses its suffix.
install -Dm 644 "$here/completions/litewall.fish" "$fishc/litewall.fish"
install -Dm 644 "$here/completions/litewall.bash" "$bashc/litewall"
install -Dm 644 "$here/completions/_litewall" "$zshc/_litewall"
echo "note: zsh users: for tab completion, add $zshc to fpath before compinit if needed."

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
echo "Open LiteWall from your app menu, or try: litewall set all ~/Videos/loop.mp4"
