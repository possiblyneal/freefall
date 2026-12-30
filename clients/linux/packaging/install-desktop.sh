#!/bin/sh
# Install the tray and its matching client together. No system-wide changes.
set -eu
cd "$(dirname "$0")/../../.." || exit 1
data=${XDG_DATA_HOME:-$HOME/.local/share}
prefix=$data/freefall/desktop
# KWin authorizes the resolved executable path. Keep the executable
# alongside the trusted plugin in the administrator's system package.
client=/usr/bin/freefall-linux
case ${1:---system-client} in
    --stage-system)
        : "${DESTDIR:?Choose an empty absolute package staging directory}"
        case "$DESTDIR" in
            /|/usr|/usr/*|/etc|/etc/*) exit 2 ;;
            /*) ;;
            *) exit 2 ;;
        esac
        # These tests start a private bus and are ignored by ordinary cargo test.
        # Require the Chromium case explicitly. Cargo accepts an empty filter.
        results=$(cargo test --locked --manifest-path clients/Cargo.toml -p freefall-linux \
            --features pipewire --lib atspi_dbus::privacy_tests:: -- --include-ignored --test-threads=1) || {
            printf '%s\n' "$results" >&2
            exit 1
        }
        printf '%s\n' "$results"
        if ! printf '%s\n' "$results" | grep -Fxq 'test atspi_dbus::privacy_tests::chromium_frame_requires_unique_focus_and_exact_kwin_bounds ... ok'; then
            echo "Missing Chromium password masking regression test" >&2
            exit 1
        fi
        cargo build --locked --release --manifest-path clients/Cargo.toml -p freefall-linux --features pipewire
        install -Dm755 "${CARGO_TARGET_DIR:-clients/target}/release/freefall-linux" "$DESTDIR$client"
        exit 0 ;;
    --system-client)
        if [ ! -x "$client" ]; then
            echo "Install the matching /usr/bin/freefall-linux and KWin guard package first. See clients/linux/DESKTOP.md." >&2
            exit 1
        fi ;;
    *) echo "Usage: $0 [--stage-system|--system-client]" >&2; exit 2 ;;
esac
# Prefer the distribution Qt build so that Plasma's platform theme, style
# and Wayland plugins have the same ABI as the application.
if /usr/bin/python3 -I -c 'from PySide6 import QtWidgets, QtNetwork' 2>/dev/null; then
    /usr/bin/python3 -I -m venv --system-site-packages "$prefix"
    extra=local-stt
else
    python3 -I -m venv "$prefix"
    extra=desktop,local-stt
fi
# Resolve dependencies with the launcher's import path. A system-site
# venv would otherwise count packages from the user's site directory.
"$prefix/bin/python" -I -m pip install ".[$extra]"
ln -sfn "$client" "$prefix/bin/freefall-linux"
"$prefix/bin/python" -I -c 'from PIL import Image
import sys
img = Image.open("app/Resources/AppIcon.icns")
img.thumbnail((256,256))
img.save(sys.prefix+"/icon.png")'
for root in "$prefix/share" "$data"; do
    install -Dm644 "$prefix/icon.png" "$root/icons/hicolor/256x256/apps/ai.freefall.app.png"
    dest=$root/applications/ai.freefall.app.desktop
    install -Dm644 clients/linux/packaging/ai.freefall.app.desktop "$dest"
    "$prefix/bin/python" -I - "$dest" <<'PY'
from pathlib import Path
import sys
path = Path(sys.argv[1])
exe = str(Path(sys.prefix)/"bin/python")
if any(c in exe for c in '"`$\\%\n'):
    raise SystemExit("Unsupported character in desktop installation directory")
path.write_text(path.read_text().replace("Exec=freefall-desktop", f'Exec="{exe}" -I -m freefall_desktop'))
PY
done
