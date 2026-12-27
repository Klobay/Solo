#!/bin/sh
# Builds what a release contains into dist/. Usage: package.sh linux|windows
# Set SOLO_REPO=owner/name so that the app knows where to look for updates.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
mkdir -p dist
python=$(command -v python3 || command -v python)
"$python" scripts/third-party.py

case "${1:-}" in
windows)
    # Releases are built on Windows itself. Elsewhere this makes a build to try out.
    case "$(uname)" in
    MINGW* | MSYS*) target=x86_64-pc-windows-msvc ;;
    *) target=x86_64-pc-windows-gnu ;;
    esac
    out=target/$target/release
    cargo build --release --locked -p solo --target $target
    cargo build --release --locked -p solo-setup --target $target
    "$python" scripts/make-setup.py $out/solo-setup.exe "dist/Solo-$version-setup.exe" $out/solo.exe=solo.exe \
        LICENSE=LICENSE.txt dist/THIRD-PARTY.txt=THIRD-PARTY.txt
    ;;
linux)
    # Apart, because together they would share the features of their dependencies.
    cargo build --release --locked -p solo
    cargo build --release --locked -p solo-setup
    "$python" scripts/make-setup.py target/release/solo-setup "dist/Solo-$version-linux-setup" \
        target/release/solo=solo LICENSE=LICENSE.txt dist/THIRD-PARTY.txt=THIRD-PARTY.txt assets/icon.svg=solo.svg

    tree=$(mktemp -d)
    trap 'rm -rf "$tree"' EXIT
    deb="$tree/deb"
    install -Dm755 target/release/solo "$deb/usr/bin/solo"
    install -Dm644 packaging/linux/solo.desktop "$deb/usr/share/applications/solo.desktop"
    install -Dm644 assets/icon.svg "$deb/usr/share/icons/hicolor/scalable/apps/solo.svg"
    install -Dm644 assets/icon-256.png "$deb/usr/share/icons/hicolor/256x256/apps/solo.png"
    install -Dm644 LICENSE "$deb/usr/share/doc/solo-mic/copyright"
    install -Dm644 dist/THIRD-PARTY.txt "$deb/usr/share/doc/solo-mic/THIRD-PARTY.txt"
    glibc=$(objdump -T target/release/solo | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1 | cut -d_ -f2)
    mkdir -p "$deb/DEBIAN"
    cat > "$deb/DEBIAN/control" <<CONTROL
Package: solo-mic
Version: $version
Architecture: amd64
Maintainer: Solo contributors <noreply@github.com>
Installed-Size: $(du -sk "$deb/usr" | cut -f1)
Depends: libc6 (>= $glibc), libpulse0, libfontconfig1
Recommends: xdg-utils, pipewire-pulse | pulseaudio
Section: sound
Priority: optional
Description: Keeps desktop sound and noise out of your calls
 Solo cleans your microphone and offers the result as "Solo Microphone",
 which you choose in Discord or any other call app.
CONTROL
    dpkg-deb --root-owner-group --build "$deb" "dist/solo_${version}_amd64.deb" > /dev/null
    ;;
*)
    echo "usage: $0 linux|windows" >&2
    exit 1
    ;;
esac
ls -l dist
