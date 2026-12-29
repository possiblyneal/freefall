"""Isolated Debian GIO adapter, embedded in the Linux binary."""

import os
import re
import shutil
import sys
from pathlib import Path
from urllib.parse import unquote, urlsplit


def link(name):
    if not re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*:", name):
        return None
    if name.partition(":")[0].lower() not in ("http", "https", "mailto"):
        raise SystemExit(20)
    try:
        if (
            len(name) > 200
            or re.search(r'[\s\\"<>]|%(?![0-9a-fA-F]{2})', name)
            or not unquote(name, errors="strict").isprintable()
        ):
            raise SystemExit(21)
        url = urlsplit(name)
        if url.scheme == "mailto":
            if name[7:].startswith("//") or "#" in name or not re.fullmatch(r"[^@/:,;?&%]+@[\w.-]+", url.path):
                raise SystemExit(21)
            if url.query and any(
                k.partition("=")[0].lower() not in ("subject", "body") or "=" not in k for k in url.query.split("&")
            ):
                raise SystemExit(21)
        elif not url.hostname or "%" in url.netloc or "@" in url.netloc or url.port == 0 or url.netloc.endswith(":"):
            raise SystemExit(21)
        return url.scheme
    except ValueError:
        raise SystemExit(21) from None


def folder(name, glib):
    if name == "home":
        return Path.home()
    if name == "applications":
        return Path("/usr/share/applications")
    key = {"movies": "videos", "public": "public_share"}.get(name, name)
    if key in ("desktop", "documents", "downloads", "pictures", "music", "videos", "public_share"):
        path = glib.get_user_special_dir(
            getattr(glib.UserDirectory, "DIRECTORY_" + ("DOWNLOAD" if key == "downloads" else key.upper()))
        )
        return Path(path) if path else Path.home() / key.split("_")[0].title()
    return None


# KDE equivalents and reverse-DNS matching adapted from upstream PR 1916.
ALIASES = {
    "vs code": "visual studio code",
    "vscode": "visual studio code",
    "system preferences": "systemsettings",
    "calculator": "kcalc",
    "files": "dolphin",
    "finder": "dolphin",
    "file manager": "dolphin",
    "terminal": "konsole",
    "shell": "konsole",
    "settings": "systemsettings",
    "system settings": "systemsettings",
    "preferences": "systemsettings",
    "editor": "kate",
    "text editor": "kate",
    "notes": "kate",
    "browser": "firefox",
    "chrome": "google-chrome",
    "browser chrome": "google-chrome",
}


def names(app):
    desktop = app.get_id().removesuffix(".desktop").casefold()
    return (app.get_name().casefold(), desktop, desktop.split(".")[-1])


def resolve(name, apps, glib):
    low = name.casefold()
    if low.startswith(("/", "~/")) or low == "~":
        path = Path(name).expanduser().resolve()
    else:
        if "/" in low:
            raise SystemExit(23)
        path = folder(low.removesuffix(" folder").strip(), glib)
        if not (path and path.is_dir() and (low == "home" or low.endswith(" folder"))):
            want = low.removesuffix(" app").removesuffix(".desktop").strip()
            alias = ALIASES.get(want)
            words = set(re.findall(r"\w+", want))
            for query in (want, alias):
                matches = [a for a in apps if query and query in names(a)]
                if matches:
                    break
            if not matches and not path and words and re.fullmatch(r"[\w ]+", want):
                matches = [a for a in apps if words <= set(re.findall(r"\w+", a.get_name().casefold()))]
            if len(matches) > 1:
                raise SystemExit(23)
            if matches:
                return 10, matches[0], None
    if path and path.is_dir() and path.suffix.lower() not in (".app", ".bundle", ".pkg"):
        return 11, None, path.as_uri()
    raise SystemExit(23)


def bound(app, identity):
    pid, ticks = identity
    root = Path("/proc") / pid
    exe = shutil.which(app.get_executable() or "")
    return (
        exe
        and (root / "exe").samefile(exe)
        and (root / "stat").read_bytes().rsplit(b")", 1)[1].split()[19] == ticks.encode()
    )


def private_open(app, identity, uri, dry, gio, glib):
    # An interpreter or a profile can serve multiple desktop apps. Deliver
    # only to an already running, unique bus owner with the bound PID.
    service = app.get_id().removesuffix(".desktop")
    if not re.fullmatch(r"[a-zA-Z_][\w-]*(?:\.[a-zA-Z_][\w-]*)+", service, re.ASCII):
        raise SystemExit(22)
    try:
        bus = gio.bus_get_sync(gio.BusType.SESSION, None)

        def lookup(method, key):
            return bus.call_sync(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                method,
                glib.Variant("(s)", (key,)),
                None,
                gio.DBusCallFlags.NO_AUTO_START,
                1000,
                None,
            )[0]

        owner = lookup("GetNameOwner", service)
        if lookup("GetConnectionUnixProcessID", owner) != int(identity[0]) or not bound(app, identity):
            raise SystemExit(22)
    except glib.Error:
        raise SystemExit(22) from None
    if not dry:
        path = "/" + service.replace(".", "/").replace("-", "_")
        bus.call_sync(
            owner,
            path,
            "org.freedesktop.Application",
            "Open",
            glib.Variant("(asa{sv})", ([uri], {})),
            None,
            gio.DBusCallFlags.NO_AUTO_START,
            2000,
            None,
        )


def dispatch(name, previous, dry, identity, gio, glib, *, drive=False, activate=False):
    name = name.strip()
    scheme = link(name)
    installed = gio.AppInfo.get_all()
    apps = [a for a in installed if a.should_show() and a.get_id()]
    if identity:
        matches = [a for a in installed if bound(a, identity)]
        if len(matches) != 1:
            raise SystemExit(22)
        target = matches[0]
    if scheme:
        kind, app, uri = 13 if scheme == "mailto" else 12, None, name
        if identity and kind == 13:
            raise SystemExit(22)
        if kind == 12:
            browsers = [
                a for a in apps if "x-scheme-handler/" + scheme in (a.get_supported_types() or []) and a.supports_uris()
            ]
            if identity:
                if target not in browsers:
                    raise SystemExit(22)
                private_open(target, identity, uri, dry, gio, glib)
                return kind, ""
            else:
                app = next((a for a in browsers if a.get_id() == previous), None)
    else:
        kind, app, uri = resolve(name, apps, glib)
        if identity and (kind != 10 or app != target):
            raise SystemExit(22)
    if not dry:
        # Never pass the tray's activation token to another application.
        # Plasma controls foreground placement, including on Wayland.
        background = not (drive or (activate and kind in (10, 11)))
        if identity and not bound(app, identity):
            raise SystemExit(22)
        if kind == 11:
            bus = gio.bus_get_sync(gio.BusType.SESSION, None)
            bus.call_sync(
                "org.freedesktop.FileManager1",
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1",
                "ShowFolders",
                glib.Variant("(ass)", ([uri], "0" if background else "")),
                None,
                gio.DBusCallFlags.NONE,
                4500,
                None,
            )
            ok = True
        elif identity and kind == 10:
            ok = True  # the verified, shared window is already open
        elif app:
            ok = app.launch_uris([uri], None) if uri else app.launch([], None)
        else:
            ok = gio.AppInfo.launch_default_for_uri(uri, None)
        if not ok:
            raise SystemExit(1)
    return kind, app.get_id() if kind == 10 else ""


if __name__ == "__main__":
    import ctypes
    import signal

    # Terminate a pending lookup if the client dies or gets killed during
    # a session change. Check the parent again to cover the startup race.
    if len(sys.argv) > 2:
        if ctypes.CDLL(None).prctl(1, signal.SIGTERM, 0, 0, 0) or os.getppid() != int(sys.argv[2]):
            sys.exit(1)
    from gi.repository import Gio, GLib

    name, previous = sys.stdin.read().split("\0")
    # Applications must never inherit the result pipe.
    result = os.dup(1)
    os.dup2(2, 1)
    mode = sys.argv[1]
    activate = len(sys.argv) > 3 and sys.argv[3] == "1"
    os.environ.pop("XDG_ACTIVATION_TOKEN", None)
    os.environ.pop("DESKTOP_STARTUP_ID", None)
    if mode == "background" and (not activate or link(name.strip())):
        os.environ["DESKTOP_STARTUP_ID"] = "0"
    kind, app_id = dispatch(
        name, previous, mode == "dry-run", sys.argv[4:], Gio, GLib, drive=mode == "drive", activate=activate
    )
    os.write(result, app_id.encode())
    sys.exit(kind)
