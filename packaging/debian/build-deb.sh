#!/bin/sh
# Bouwt target/deb/crovus_<versie>_<arch>.deb. Draai vanuit de projectmap op Debian; geen root nodig.
# bron: Web2Print RS packaging/debian/build-deb.sh (aangepast: geen licentiesleutels, geen PDFium-bibliotheek op Linux)
# Omgeving: CARGO (standaard cargo). Printen op Linux loopt via CUPS (cups-client), PDF-briefpapier via qpdf: beide als dependency.
set -eu

crate=$(pwd)
here="$crate/packaging/debian"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
# Debian-volgorde: 1.0.0~rc.1 < 1.0.0 (een '-' zou als Debian-revisie gelden en de volgorde breken).
debversion=$(printf '%s' "$version" | sed 's/-/~/')
arch=$(dpkg --print-architecture)
cargo=${CARGO:-cargo}
command -v "$cargo" >/dev/null 2>&1 || cargo="$HOME/.cargo/bin/cargo"

"$cargo" build --release --bin crovus

root="$crate/target/deb/crovus_${debversion}_${arch}"
rm -rf "$root"
mkdir -p "$root/DEBIAN" "$root/opt/crovus" "$root/usr/lib/systemd/system" "$root/usr/share/doc/crovus" "$root/usr/share/crovus"

install -m 0755 target/release/crovus "$root/opt/crovus/crovus"
strip --strip-unneeded "$root/opt/crovus/crovus"
install -m 0644 "$here/crovus.service" "$root/usr/lib/systemd/system/crovus.service"
install -m 0644 "$here/copyright" "$here/README.Debian" "$root/usr/share/doc/crovus/"
install -m 0644 "$crate/config.example.toml" "$root/usr/share/crovus/config.example.toml"
# Starter in het applicatiemenu (AmusedCrow-icoon), opent de webpagina.
install -D -m 0644 "$here/crovus.desktop" "$root/usr/share/applications/crovus.desktop"
install -D -m 0644 "$crate/packaging/icons/crovus-512.png" "$root/usr/share/icons/hicolor/512x512/apps/crovus.png"
for f in content/admin-guide.en.md content/admin-guide.nl.md content/quick-guide.en.md content/quick-guide.nl.md content/quick-guide.de.md; do install -m 0644 "$f" "$root/usr/share/doc/crovus/"; done
for script in postinst prerm postrm; do install -m 0755 "$here/$script" "$root/DEBIAN/$script"; done

# Bibliotheekafhankelijkheden van de binary (libc6, libgcc-s1, ...).
tmp=$(mktemp -d)
mkdir -p "$tmp/debian"
printf 'Source: crovus\n\nPackage: crovus\nArchitecture: any\n' > "$tmp/debian/control"
shlibs=$(cd "$tmp" && dpkg-shlibdeps -O "$root/opt/crovus/crovus" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
rm -rf "$tmp"
[ -n "$shlibs" ] && shlibs="$shlibs, "

size=$(du -sk --exclude=DEBIAN "$root" | cut -f1)
cat > "$root/DEBIAN/control" <<EOT
Package: crovus
Version: $debversion
Architecture: $arch
Maintainer: AmusedCrow <info@amusedcrow.com>
Installed-Size: $size
Depends: ${shlibs}qpdf (>= 10), cups-client, passwd, adduser
Suggests: cups
Conflicts: geartrack
Replaces: geartrack
Section: misc
Priority: optional
Homepage: https://amusedcrow.com/
Description: Crovus van AmusedCrow - uitgifte en inname van apparatuur
 Beheert apparaten en uitgifte aan medewerkers, met ondertekende
 overeenkomsten (PDF) en terugnamebewijs. Draait als systemd-service
 crovus onder een eigen systeemgebruiker; config in /etc/crovus.
EOT

find "$root" -type d -exec chmod 0755 {} +
(cd "$root" && find opt usr -type f -exec md5sum {} + > DEBIAN/md5sums)
dpkg-deb --root-owner-group -Zxz --build "$root" "$crate/target/deb/" >/dev/null
ls -l "$crate/target/deb/crovus_${debversion}_${arch}.deb"
