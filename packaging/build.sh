#!/usr/bin/env bash
# Makes the release files in dist/ from a built binary: a tarball, a .deb and their checksums.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
BIN="${CARGO_TARGET_DIR:-target}/release/snowy"
NAME="snowy-$VERSION-linux-x86_64"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p dist "$work/$NAME" "$work"/deb/{DEBIAN,usr/bin,usr/share/applications,usr/share/icons/hicolor/scalable/apps,usr/share/doc/snowy}
chmod 755 "$work/deb"

install -m 755 "$BIN" "$work/$NAME/snowy"
install -m 755 uninstall.sh "$work/$NAME/"
install -m 644 LICENSE THIRD_PARTY.md packaging/snowy.desktop packaging/snowy.svg "$work/$NAME/"
tar czf "dist/$NAME.tar.gz" --owner=0 --group=0 -C "$work" "$NAME"

install -m 755 "$BIN" "$work/deb/usr/bin/snowy"
install -m 644 packaging/snowy.desktop "$work/deb/usr/share/applications/"
install -m 644 packaging/snowy.svg "$work/deb/usr/share/icons/hicolor/scalable/apps/"
install -m 644 LICENSE "$work/deb/usr/share/doc/snowy/copyright"
install -m 644 THIRD_PARTY.md "$work/deb/usr/share/doc/snowy/"
cat > "$work/deb/DEBIAN/control" <<C
Package: snowy
Version: ${VERSION/-/\~}
Architecture: amd64
Maintainer: parthibdebnath <105530010+parthibdebnath@users.noreply.github.com>
Installed-Size: $(du -sk "$work/deb/usr" | cut -f1)
Depends: libc6 (>= 2.35), libgcc-s1, libegl1, libgl1, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon-x11-0, libglib2.0-bin, dconf-cli, systemd, bash, curl, bzip2, pulseaudio-utils
Recommends: wireplumber, fonts-inter
Suggests: adb
Section: utils
Priority: optional
Homepage: https://github.com/parthibdebnath/snowy
Description: Say or type what you want done, and your computer does it
 A small glass prompt at the top of the screen for Linux desktops on X11.
 Simple commands happen at once; everything else is worked out by Claude Code,
 which has to be installed and signed in. After installing, each user runs:
 snowy setup
C
dpkg-deb --root-owner-group --build "$work/deb" "dist/snowy_${VERSION}_amd64.deb" >/dev/null
(cd dist && sha256sum -- "$NAME.tar.gz" "snowy_${VERSION}_amd64.deb" > SHA256SUMS)
ls -l dist
