#!/bin/sh
# Installs fe in your home folder; no root needed.
#   ./install.sh                  just the program
#   ./install.sh --default        also make it the file chooser and default file manager
#   ./install.sh --undo-default   restore the previous file chooser and file manager
set -eu
cd "$(dirname "$0")"

bin=$HOME/.local/bin/fe
data=${XDG_DATA_HOME:-$HOME/.local/share}
config=${XDG_CONFIG_HOME:-$HOME/.config}
desktop=$(printf %s "${XDG_CURRENT_DESKTOP:-}" | cut -d: -f1 | tr '[:upper:]' '[:lower:]')
portals=$config/xdg-desktop-portal/${desktop:+$desktop-}portals.conf
previous=$data/fe/previous-file-manager
mark='# Created by fe'
key=org.freedesktop.impl.portal.FileChooser

reload() {
    systemctl --user daemon-reload || true
    busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig >/dev/null || true
    systemctl --user stop fe-portal.service 2>/dev/null || true
    systemctl --user restart xdg-desktop-portal.service || true
}

install_program() {
    if [ -e Cargo.toml ]; then
        cargo build --release --locked
        install -Dm755 target/release/fe "$bin"
    else
        # Release archive: the binary is next to this script.
        install -Dm755 fe "$bin"
    fi
    install -Dm644 fe.fish "$config/fish/functions/fe.fish"
}

make_default() {
    if [ -e "$portals" ] && ! grep -qxF "$mark" "$portals"; then
        echo "$portals already exists, so it was left alone." >&2
        echo "Add these two lines to it (the second under [preferred]) and run this again:" >&2
        echo "  $mark" >&2
        echo "  $key=fe;*;" >&2
        exit 1
    fi
    mkdir -p "$data/xdg-desktop-portal/portals" "$data/dbus-1/services" \
        "$data/applications" "$config/systemd/user" "$(dirname "$portals")" "$(dirname "$previous")"

    cat > "$data/xdg-desktop-portal/portals/fe.portal" <<EOF
[portal]
DBusName=org.freedesktop.impl.portal.desktop.fe
Interfaces=$key;
EOF
    cat > "$data/dbus-1/services/org.freedesktop.impl.portal.desktop.fe.service" <<EOF
[D-BUS Service]
Name=org.freedesktop.impl.portal.desktop.fe
Exec=$bin --portal
SystemdService=fe-portal.service
EOF
    cat > "$config/systemd/user/fe-portal.service" <<EOF
[Unit]
Description=fe file chooser
PartOf=graphical-session.target

[Service]
Type=dbus
BusName=org.freedesktop.impl.portal.desktop.fe
ExecStart=$bin --portal
EOF
    # This file replaces the system one entirely, so keep its other settings.
    system=/usr/share/xdg-desktop-portal/${desktop:+$desktop-}portals.conf
    [ -e "$portals" ] || {
        echo "$mark"
        if [ -r "$system" ]; then
            grep -v "^$key=" "$system"
        else
            printf '[preferred]\ndefault=*\n'
        fi
        echo "$key=fe;*;"
    } > "$portals"

    cat > "$data/applications/fe.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=fe
Comment=File explorer for the terminal
Exec=$bin --window %f
Icon=system-file-manager
Categories=System;FileManager;
MimeType=inode/directory;
EOF
    current=$(xdg-mime query default inode/directory || true)
    [ "$current" = fe.desktop ] || printf '%s\n' "$current" > "$previous"
    xdg-mime default fe.desktop inode/directory
    reload
    echo "fe is now the file chooser and the default file manager."
    echo "Restart your apps to use it. To go back: ./install.sh --undo-default"
}

undo_default() {
    rm -f "$data/xdg-desktop-portal/portals/fe.portal" \
        "$data/dbus-1/services/org.freedesktop.impl.portal.desktop.fe.service" \
        "$config/systemd/user/fe-portal.service" \
        "$data/applications/fe.desktop"
    if [ -e "$portals" ] && grep -qxF "$mark" "$portals"; then
        rm -f "$portals"
    fi
    if [ -s "$previous" ]; then
        xdg-mime default "$(cat "$previous")" inode/directory
        rm -f "$previous"
    fi
    reload
    echo "Restored the previous file chooser and file manager."
}

case "${1:-}" in
    '') install_program; echo "Done. Run: fe" ;;
    --default) install_program; make_default ;;
    --undo-default) undo_default ;;
    *) echo "Usage: ./install.sh [--default | --undo-default]" >&2; exit 2 ;;
esac
