#!/bin/sh
set -eu

REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
VERSION=${VERSION:-0.1.0}
ARCH=${ARCH:-amd64}
MUSL_TARGET=${MUSL_TARGET:-x86_64-unknown-linux-musl}
DIST_DIR=${DIST_DIR:-$REPO_ROOT/dist}
OUTPUT=${OUTPUT:-$DIST_DIR/fbox-usb_${VERSION}_${ARCH}.deb}

command -v cargo >/dev/null || { echo "cargo is required" >&2; exit 1; }
command -v dpkg-deb >/dev/null || { echo "dpkg-deb is required" >&2; exit 1; }

cd "$REPO_ROOT"
cargo build --release --workspace
cargo build --release --target "$MUSL_TARGET" \
  -p aura-usbd -p fbox-usb -p host-export

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT HUP INT TERM
install -d "$STAGE/DEBIAN" \
  "$STAGE/usr/bin" "$STAGE/usr/libexec" \
  "$STAGE/usr/lib/systemd/user" "$STAGE/usr/lib/modules-load.d" \
  "$STAGE/usr/lib/udev/rules.d" "$STAGE/usr/share/applications" \
  "$STAGE/usr/share/fbox-usb"
install -m755 "target/$MUSL_TARGET/release/aura-usbd" "$STAGE/usr/bin/aura-usbd"
install -m755 "target/$MUSL_TARGET/release/fbox-usb" "$STAGE/usr/bin/fbox-usb"
install -m755 "target/$MUSL_TARGET/release/fbox-usb-priv" "$STAGE/usr/libexec/fbox-usb-priv"
install -m755 "target/release/fbox-tray" "$STAGE/usr/bin/fbox-tray"
install -m644 packaging/aura-usbd.service "$STAGE/usr/lib/systemd/user/aura-usbd.service"
install -m644 packaging/fbox-tray.service "$STAGE/usr/lib/systemd/user/fbox-tray.service"
install -m644 packaging/vhci-hcd.conf "$STAGE/usr/lib/modules-load.d/vhci-hcd.conf"
install -m644 packaging/99-fbox-usb-vhci.rules "$STAGE/usr/lib/udev/rules.d/99-fbox-usb-vhci.rules"
install -m644 packaging/fbox-tray.desktop "$STAGE/usr/share/applications/fbox-tray.desktop"
install -m644 .env.example "$STAGE/usr/share/fbox-usb/aura-usbd.env.example"
chmod 755 "$STAGE"

INSTALLED_SIZE=$(du -ks "$STAGE" | awk '{print $1}')
cat >"$STAGE/DEBIAN/control" <<EOF
Package: fbox-usb
Version: $VERSION
Maintainer: fbox-usb maintainers <root@localhost>
Section: utils
Priority: optional
Architecture: $ARCH
Installed-Size: $INSTALLED_SIZE
Depends: libc6, libgtk-3-0 (>= 3.22), libayatana-appindicator3-1
Recommends: udev, kmod
Description: FBox Remote USB client for Linux
 Exports generic USB devices attached to a FRITZ!Box through USB/IP and
 vhci_hcd. Includes owner-only daemon, CLI, system tray, and fixed-operation
 privileged helper.
EOF
cat >"$STAGE/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if command -v udevadm >/dev/null 2>&1; then
  udevadm control --reload-rules || true
fi
if command -v modprobe >/dev/null 2>&1; then
  modprobe vhci_hcd || true
fi
exit 0
EOF
chmod 755 "$STAGE/DEBIAN/postinst"

mkdir -p "$DIST_DIR"
dpkg-deb --root-owner-group --build "$STAGE" "$OUTPUT"
echo "$OUTPUT"
