#!/bin/sh
set -eu

PREFIX="${PREFIX:-/usr}"
DESTDIR="${DESTDIR:-}"
REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

cargo build --release --manifest-path "$REPO_ROOT/Cargo.toml" --workspace

install -Dm755 "$REPO_ROOT/target/release/aura-usbd" "$DESTDIR$PREFIX/bin/aura-usbd"
install -Dm755 "$REPO_ROOT/target/release/fbox-usb" "$DESTDIR$PREFIX/bin/fbox-usb"
install -Dm755 "$REPO_ROOT/target/release/fbox-tray" "$DESTDIR$PREFIX/bin/fbox-tray"
install -Dm755 "$REPO_ROOT/target/release/fbox-usb-priv" "$DESTDIR$PREFIX/libexec/fbox-usb-priv"
install -Dm644 "$REPO_ROOT/packaging/aura-usbd.service" "$DESTDIR$PREFIX/lib/systemd/user/aura-usbd.service"
install -Dm644 "$REPO_ROOT/packaging/fbox-tray.service" "$DESTDIR$PREFIX/lib/systemd/user/fbox-tray.service"
install -Dm644 "$REPO_ROOT/packaging/fbox-tray.desktop" "$DESTDIR$PREFIX/share/applications/fbox-tray.desktop"
install -Dm644 "$REPO_ROOT/packaging/vhci-hcd.conf" "$DESTDIR$PREFIX/lib/modules-load.d/vhci-hcd.conf"
install -Dm644 "$REPO_ROOT/packaging/99-fbox-usb-vhci.rules" "$DESTDIR$PREFIX/lib/udev/rules.d/99-fbox-usb-vhci.rules"
install -Dm644 "$REPO_ROOT/.env.example" "$DESTDIR$PREFIX/share/fbox-usb/aura-usbd.env.example"

if [ -z "$DESTDIR" ] && [ "$(id -u)" -eq 0 ]; then
    udevadm control --reload-rules || true
    modprobe vhci_hcd || true
    for node in /sys/devices/platform/vhci_hcd.*; do
         [ -e "$node" ] || continue
        chgrp plugdev "$node/attach" "$node/detach" || true
        chmod 0660 "$node/attach" "$node/detach" || true
    done
fi

cat <<EOF
Installed fbox-usb binaries and Linux integration files.

Next:
   1. cp $PREFIX/share/fbox-usb/aura-usbd.env.example ~/.config/fbox-usb/aura-usbd.env
   2. Set FBOX_HOST etc. in that file and chmod 600 it.
   3. systemctl --user daemon-reload
   4. systemctl --user enable --now aura-usbd.service
   5. fbox-usb login      # store the box credential owner-only (0600)
   6. Optional: systemctl --user enable --now fbox-tray.service

Notes:
 - The daemon starts even without a credential; it reports "not logged in"
   until you run \`fbox-usb login\`, or set FBOX_USER/FBOX_PASSWORD in the
   env file as a fallback. After that, fbox-usb up/down work.
 - Default attach mode uses pkexec and may show a polkit authentication prompt.
   Set FBOX_ATTACH_MODE=direct for plugdev-based udev-managed access.
EOF
