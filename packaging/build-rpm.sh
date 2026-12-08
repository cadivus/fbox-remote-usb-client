#!/bin/sh
set -eu

REPO_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
VERSION=${VERSION:-0.1.0}
DIST_DIR=${DIST_DIR:-$REPO_ROOT/dist}
TOPDIR=${TOPDIR:-$DIST_DIR/rpmbuild}
NAME=fbox-usb
TARBALL=$DIST_DIR/${NAME}-${VERSION}.tar.gz

command -v cargo >/dev/null || { echo "cargo is required" >&2; exit 1; }
command -v rpmbuild >/dev/null || { echo "rpmbuild is required" >&2; exit 1; }
command -v tar >/dev/null || { echo "tar is required" >&2; exit 1; }

mkdir -p "$DIST_DIR"
rm -f "$TARBALL"
tar \
  --exclude='./.git' \
  --exclude='./target' \
  --exclude='./dist' \
  --exclude='./.env' \
  --transform="s#^\\./#${NAME}-${VERSION}/#" \
  -C "$REPO_ROOT" \
  -czf "$TARBALL" .

rm -rf "$TOPDIR"
mkdir -p "$TOPDIR/BUILD" "$TOPDIR/RPMS" "$TOPDIR/SOURCES" \
  "$TOPDIR/SPECS" "$TOPDIR/SRPMS"
cp "$TARBALL" "$TOPDIR/SOURCES/"
rpmbuild -bb \
  --define "_topdir $TOPDIR" \
  "$REPO_ROOT/packaging/${NAME}.spec"

RPM=$(find "$TOPDIR/RPMS" -type f -name "${NAME}-*.rpm" | head -1)
[ -n "$RPM" ] || { echo "rpmbuild produced no package" >&2; exit 1; }
cp "$RPM" "$DIST_DIR/"
echo "$DIST_DIR/$(basename "$RPM")"
