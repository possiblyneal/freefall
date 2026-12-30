#!/usr/bin/env bash
# Native Debian package. Run in a clean build environment for the target
# Plasma release. Never activate the guard or change a user's KWin settings.
set -euo pipefail
umask 022
cd "$(dirname "$0")/../../.." || exit 1
if [[ $# != 1 ]] || ! dpkg --validate-version "$1"; then
    echo "Usage: $0 DEBIAN_VERSION" >&2
    exit 2
fi
version=$1
arch=$(dpkg --print-architecture)
multiarch=$(g++ -print-multiarch)
installed_version() {
    local status
    status=$(dpkg-query -W -f='${db:Status-Status} ${Version}' "$1")
    if [[ $status != "installed "* ]]; then
        echo "Install $1 in the build environment." >&2
        return 1
    fi
    echo "${status#installed }"
}
kwin=$(installed_version kwin-dev)
check_kwin() {
    local pkg actual
    for pkg in kwin-dev libkwin6 kwin-wayland; do
        actual=$(installed_version "$pkg")
        if [[ $actual != "$kwin" ]]; then
            echo "KWin mismatch: $pkg is $actual, expected $kwin. Rebuild with matching packages." >&2
            exit 1
        fi
    done
}
check_kwin

mkdir -p tmp dist
build=$(mktemp -d "$PWD/tmp/freefall-deb.XXXXXXXX")
trap 'rm -rf -- "$build"' EXIT
root=$build/package
plugins=lib/$multiarch/qt6/plugins
cmake -S clients/linux/kwin -B "$build/kwin" -DCMAKE_INSTALL_PREFIX=/usr \
    -DKWin_DIR="/usr/lib/$multiarch/cmake/KWin" -DKDE_INSTALL_PLUGINDIR="$plugins" -DKWIN_SOURCE_DIR="${KWIN_SOURCE_DIR:-}" \
    -DCMAKE_BUILD_TYPE=Release
cmake --build "$build/kwin"
ctest --test-dir "$build/kwin" --output-on-failure --no-tests=error
DESTDIR="$root" cmake --install "$build/kwin"
guard=$root/usr/$plugins/kwin/plugins/freefall_guard.so
ldd -r "$guard" > "$build/links" 2>&1 || { cat "$build/links" >&2; exit 1; }
if grep -E 'not found|undefined symbol' "$build/links" >&2; then exit 1; fi
DESTDIR="$root" clients/linux/packaging/install-desktop.sh --stage-system

# Keep local transcription on hosts where the system Python is too new
# for the pinned ONNX wheels. Use the AppImage runtime and Debian Qt.
[[ $arch == amd64 ]] || { echo "The bundled runtime requires amd64." >&2; exit 1; }
IFS='|' read -r name url sha < clients/linux/packaging/python-linux-x86_64.txt
archive=$build/$name
curl --fail --location --max-time 900 --proto '=https' --silent --show-error -o "$archive" "$url"
echo "$sha  $archive" | sha256sum --check
prefix=$root/usr/lib/freefall
mkdir -p "$prefix"
tar -xzf "$archive" -C "$prefix" --strip-components=1
python=$prefix/bin/python
site=$prefix/lib/python3.12/site-packages
"$python" -IB -m pip install --disable-pip-version-check --only-binary :all: --no-compile \
    --require-hashes -r scripts/brain-lock.txt
"$python" -IB -m pip install --disable-pip-version-check --no-compile --no-deps .
# Keep only the interpreter and its aliases. Generated scripts name the staging path.
find "$prefix/bin" -mindepth 1 -maxdepth 1 ! -name 'python*' -delete
rm -f "$prefix"/lib/python3.12/lib-dynload/_tkinter*.so
for metadata in "$site"/freefall-*.dist-info; do
    rm -f "$metadata/direct_url.json"
    sed -i -E '/\/direct_url\.json,|bin\/freefall,/d' "$metadata/RECORD"
done
for module in PySide6 shiboken6; do
    ln -s "/usr/lib/python3/dist-packages/$module" "$site/$module"
done
ln -s /usr/bin/freefall-linux "$prefix/bin/freefall-linux"
mkdir -p "$prefix/share"
for dir in applications icons; do
    ln -s "/usr/share/$dir" "$prefix/share/$dir"
done
for command in freefall freefall-desktop; do
    module=freefall.cli
    if [[ $command == freefall-desktop ]]; then module=freefall_desktop; fi
    printf '#!/bin/sh\nexec /usr/lib/freefall/bin/python -IB -m %s "$@"\n' "$module" > "$root/usr/bin/$command"
    chmod 755 "$root/usr/bin/$command"
done
install -Dm644 clients/linux/packaging/ai.freefall.app.desktop "$root/usr/share/applications/ai.freefall.app.desktop"
sed -i 's|^Exec=freefall-desktop$|Exec=/usr/bin/freefall-desktop|' "$root/usr/share/applications/ai.freefall.app.desktop"
icon=$root/usr/share/icons/hicolor/256x256/apps/ai.freefall.app.png
mkdir -p "$(dirname "$icon")"
"$python" -IB - "$icon" <<'PYTHON'
import sys
from PySide6 import QtWidgets, QtNetwork
from PySide6.QtCore import QSize
from PySide6.QtGui import QImageReader
import freefall_desktop, freefall.cli, onnx_asr, onnxruntime

reader = QImageReader("docs/favicon.svg")
reader.setScaledSize(QSize(256, 256))
if not reader.read().save(sys.argv[1]):
    sys.exit("Cannot render the Freefall icon. Install qt6-svg-plugins.")
PYTHON
install -Dm644 LICENSE "$root/usr/share/doc/freefall/copyright"
install -m644 clients/README.md clients/linux/{DESKTOP,OPEN,SETTINGS,VOICE}.md "$root/usr/share/doc/freefall/"
install -Dm644 clients/linux/kwin/README.md "$root/usr/share/doc/freefall/kwin/README.md"
install -m644 clients/linux/kwin/freefall-controls.kwinrule "$root/usr/share/doc/freefall/kwin/"

# Linux guides sit beside the client guide in the package. Adjust only
# links crossing that directory boundary, keeping section anchors intact.
docs=$root/usr/share/doc/freefall
sed -i 's|](linux/|](|g' "$docs/README.md"
sed -i 's|](\.\./README\.md|](README.md|g' "$docs/DESKTOP.md"
sed -i 's|](\.\./\.\./README\.md|](../README.md|g' "$docs/kwin/README.md"

# APT evaluates both exact dependencies on Freefall and KWin upgrades.
# A mismatched compositor needs a rebuilt guard, even if its SONAME is unchanged.
check_kwin
mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<CONTROL
Package: freefall
Version: $version
Section: utils
Priority: optional
Architecture: $arch
Maintainer: Freefall local build <local@localhost>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: kwin-wayland (= $kwin), libkwin6 (= $kwin), libcrypt1, zlib1g, python3-pyside6.qtwidgets, python3-pyside6.qtnetwork, qt6-svg-plugins, qt6-wayland, libsecret-tools, pulseaudio-utils, python3-gi, at-spi2-core, xdg-desktop-portal-kde, pipewire, libpipewire-0.3-0t64, libxkbcommon0, libstdc++6, libc6, libgcc-s1, libxcb1, libx11-6, libwayland-client0
Recommends: python3-pyside6.qtquick, qml6-module-qtquick, qml6-module-qtqml-workerscript, qml6-module-org-kde-layershell
Description: Freefall desktop agent for KDE Plasma on Wayland
 Includes the Qt panel, PipeWire client and matching KWin guard.
 The guard and Stop window rule require separate user activation.
CONTROL
(cd "$root" && find usr -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum > DEBIAN/md5sums)
dpkg-deb --root-owner-group --build "$root" "$build/freefall.deb"
depends=$(dpkg-deb -f "$build/freefall.deb" Depends)
for pkg in kwin-wayland libkwin6; do
    if [[ ", $depends, " != *", $pkg (= $kwin), "* ]]; then
        echo "Missing exact dependency for $pkg" >&2
        exit 1
    fi
done
mv "$build/freefall.deb" "dist/freefall_${version}_${arch}.deb"
