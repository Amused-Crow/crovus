#!/bin/sh
# Bouwt target/pkg/Crovus-<versie>-macos-<arch>.pkg. Draai op een Mac vanuit de projectmap. Niet op een Mac getest.
# bron: Web2Print RS packaging/macos/build-pkg.sh (aangepast: geen licentiesleutels, geen PDFium (printen via CUPS), geen admin-app)
#
# Nodig: Rust, Xcode Command Line Tools (pkgbuild, codesign, install_name_tool),
#        Homebrew qpdf + dylibbundler (brew install qpdf dylibbundler) om qpdf mee te leveren.
# Omgeving: CROVUS_PKG_SIGN = "Developer ID Installer: ..." om de pkg te ondertekenen (optioneel).
set -eu

crate=$(pwd)
here="$crate/packaging/macos"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
# CROVUS_TARGET=x86_64-apple-darwin bouwt op een ARM-Mac de Intel-variant (rustup target add x86_64-apple-darwin).
# Die heeft geen Intel-qpdf en valt buiten 1.0: alleen met CROVUS_ALLOW_NO_QPDF=1 (ontwikkeling).
target=${CROVUS_TARGET:-}
cargo=${CARGO:-cargo}
command -v "$cargo" >/dev/null 2>&1 || cargo="$HOME/.cargo/bin/cargo"
if [ -n "$target" ]; then
    arch=${target%%-*}; [ "$arch" = aarch64 ] && arch=arm64
    "$cargo" build --release --bin crovus --target "$target"
    bin="target/$target/release/crovus"
else
    arch=$(uname -m)
    "$cargo" build --release --bin crovus
    bin=target/release/crovus
fi

work="$crate/target/pkg/work"
root="$work/root"
app="$root/opt/crovus"
rm -rf "$work"
mkdir -p "$app" "$root/Library/LaunchDaemons" "$work/scripts"

install -m 0755 "$bin" "$app/crovus"
install -m 0644 config.example.toml "$app/config.example.toml"
install -m 0755 "$here/uninstall.sh" "$app/uninstall.sh"
install -m 0644 "$here/com.amusedcrow.crovus.plist" "$root/Library/LaunchDaemons/"
mkdir -p "$app/docs"
for f in content/admin-guide.en.md content/admin-guide.nl.md content/quick-guide.en.md content/quick-guide.nl.md content/quick-guide.de.md; do install -m 0644 "$f" "$app/docs/"; done

# Starter in Programma's > AmusedCrow: opent de webpagina, met AmusedCrow-icoon.
bundle="$root/Applications/AmusedCrow/Crovus.app/Contents"
mkdir -p "$bundle/MacOS" "$bundle/Resources"
sed "s/VERSION/$version/" "$here/launcher/Info.plist" > "$bundle/Info.plist"
install -m 0755 "$here/launcher/crovus-open" "$bundle/MacOS/crovus-open"
install -m 0644 "$crate/packaging/icons/crovus.icns" "$bundle/Resources/crovus.icns"

# qpdf meeleveren met zijn eigen bibliotheken (Homebrew-qpdf, paden herschreven door dylibbundler).
# De server zoekt hem in third-party/qpdf/bin naast de binary (Config::qpdf_path).
# Alleen meeleveren als de Homebrew-qpdf dezelfde architectuur heeft als de pkg.
qpdf_bin=$(command -v qpdf 2>/dev/null || true)
# Architectuur van de qpdf-binary zelf (niet van de Mac): een Intel-Homebrew onder Rosetta mag niet in een ARM-pkg.
if [ -n "$qpdf_bin" ] && command -v dylibbundler >/dev/null 2>&1 && lipo -archs "$qpdf_bin" 2>/dev/null | tr ' ' '\n' | grep -qx "$arch"; then
    q="$app/third-party/qpdf"
    mkdir -p "$q/bin" "$q/lib"
    install -m 0755 "$qpdf_bin" "$q/bin/qpdf"
    # Bibliotheken van exact deze qpdf (niet van een andere Homebrew-prefix).
    qprefix=$(cd "$(dirname "$(readlink -f "$qpdf_bin")")/.." && pwd)
    # </dev/null: zonder dat vraagt dylibbundler eindeloos om een pad.
    dylibbundler -of -b -x "$q/bin/qpdf" -d "$q/lib" -p @executable_path/../lib/ -s "$qprefix/lib" </dev/null >/dev/null
    # install_name_tool maakt handtekeningen ongeldig; Apple Silicon start dan niets. Opnieuw ad-hoc ondertekenen.
    for f in "$q/lib/"*.dylib "$q/bin/qpdf"; do codesign --force --sign - "$f"; done
    for f in "$q/lib/"*.dylib "$q/bin/qpdf"; do
        lipo -archs "$f" | tr ' ' '\n' | grep -qx "$arch" || { echo "FOUT: $f is niet $arch" >&2; exit 1; }
    done
    "$q/bin/qpdf" --version | head -n1
elif [ "${CROVUS_ALLOW_NO_QPDF:-}" = 1 ]; then
    echo "LET OP: pkg zonder qpdf (CROVUS_ALLOW_NO_QPDF=1, alleen voor ontwikkeling); briefpapier werkt dan alleen met een qpdf in PATH of config." >&2
else
    echo "FOUT: qpdf/dylibbundler ontbreekt of heeft een andere architectuur ($arch). Releasepakketten moeten qpdf bevatten; zet CROVUS_ALLOW_NO_QPDF=1 voor een ontwikkelbuild." >&2
    exit 1
fi

install -m 0755 "$here/scripts/preinstall" "$here/scripts/postinstall" "$work/scripts/"

out="$crate/target/pkg/Crovus-$version-macos-$arch.pkg"
comp="$work/component.pkg"
pkgbuild --root "$root" --scripts "$work/scripts" --identifier com.amusedcrow.crovus \
         --version "$version" --install-location / --ownership recommended "$comp"
# Productpakket met eindscherm (resources/conclusion.html).
productbuild --synthesize --package "$comp" "$work/dist.xml"
sed -i '' 's|<installer-gui-script minSpecVersion="[0-9]*">|&<title>Crovus</title><conclusion file="conclusion.html" mime-type="text/html"/>|' "$work/dist.xml"
set -- --distribution "$work/dist.xml" --resources "$here/resources" --package-path "$work"
[ -n "${CROVUS_PKG_SIGN:-}" ] && set -- "$@" --sign "$CROVUS_PKG_SIGN"
productbuild "$@" "$out"
ls -l "$out"
