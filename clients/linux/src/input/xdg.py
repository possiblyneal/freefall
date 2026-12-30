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
        elif (
            not url.hostname
            or url.port == 0
            or not re.fullmatch(r"(?:[A-Za-z0-9._~!$&'()*+,;=-]+|\[[A-Fa-f0-9:.]+\])(?::[0-9]+)?", url.netloc)
        ):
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


def translated(app, glib):
    # GIO returns only the current locale. Read all published names, giving
    # the untranslated name and desktop ID priority over translations.
    yield app.get_name().casefold()
    if not hasattr(app, "get_filename"):
        return
    try:
        entry = glib.KeyFile.new()
        entry.load_from_file(app.get_filename(), glib.KeyFileFlags.KEEP_TRANSLATIONS)
        for key in entry.get_keys("Desktop Entry")[0]:
            if key.startswith("Name["):
                yield entry.get_string("Desktop Entry", key).casefold()
    except glib.Error:
        return


def by_word(query, app):
    want = re.split(r"[\s_-]+", query)
    words = re.split(r"[\s_-]+", app.get_name().casefold())
    last = next((word for word in reversed(words) if not word.isnumeric()), None)
    return len("".join(want)) >= 3 and last in want and set(want) <= set(words)


def names(app):
    desktop = app.get_id().removesuffix(".desktop").casefold()
    name = app.get_string("Name") if hasattr(app, "get_string") else app.get_name()
    return ((name or "").casefold(), desktop, desktop.split(".")[-1])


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
            matches = []
            for query in (want, alias):
                if not query:
                    continue
                matches = [a for a in apps if query in names(a)]
                if not matches:
                    matches = [a for a in apps if query in translated(a, glib)]
                if matches:
                    break
            if not matches and not path:
                matches = [a for a in apps if by_word(want, a)]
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


def open_interface(bus, owner, path, gio, glib):
    # Choose the signature without sending the URI. Never retry an Open:
    # a handler can receive the link even if its reply is lost.
    xml = bus.call_sync(
        owner,
        path,
        "org.freedesktop.DBus.Introspectable",
        "Introspect",
        None,
        None,
        gio.DBusCallFlags.NO_AUTO_START,
        1000,
        None,
    )[0]
    node = gio.DBusNodeInfo.new_for_xml(xml)
    for name, signature in (("org.freedesktop.Application", "asa{sv}"), ("org.gtk.Application", "assa{sv}")):
        interface = node.lookup_interface(name)
        method = interface and interface.lookup_method("Open")
        if method and "".join(arg.signature for arg in method.in_args) == signature and not method.out_args:
            return name
    raise SystemExit(24)


def private_open(app, identity, uri, dry, gio, glib, authorize):
    # An interpreter or a profile can serve multiple desktop apps. Deliver
    # only to an already running, unique bus owner with the bound PID.
    service = app.get_id().removesuffix(".desktop")
    if not re.fullmatch(r"[a-zA-Z_][\w-]*(?:\.[a-zA-Z_][\w-]*)+", service, re.ASCII):
        raise SystemExit(24 if uri else 22)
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
        path = "/" + service.replace(".", "/").replace("-", "_")
        interface = open_interface(bus, owner, path, gio, glib) if uri else "org.freedesktop.Application"
    except glib.Error:
        raise SystemExit(24 if uri else 22) from None
    if not dry:
        if not bound(app, identity):
            raise SystemExit(22)
        authorize()
        if not uri:
            args = glib.Variant("(a{sv})", ({},))
        elif interface == "org.gtk.Application":
            args = glib.Variant("(assa{sv})", ([uri], "", {}))
        else:
            args = glib.Variant("(asa{sv})", ([uri], {}))
        bus.call_sync(
            owner,
            path,
            interface,
            "Open" if uri else "Activate",
            args,
            None,
            gio.DBusCallFlags.NO_AUTO_START,
            2000,
            None,
        )


def dispatch(
    name,
    previous,
    dry,
    identity,
    gio,
    glib,
    *,
    drive=False,
    activate=False,
    authorize=lambda: None,
    foreground=None,
    confirm_front=lambda: True,
):
    name = name.strip()
    scheme = link(name)
    using_front = False
    installed = gio.AppInfo.get_all()
    apps = [a for a in installed if a.should_show() and a.get_id()]
    if identity:
        matches = [a for a in installed if bound(a, identity)]
        if len(matches) != 1:
            raise SystemExit(24 if scheme in ("http", "https") else 22)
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
                    raise SystemExit(24)
                private_open(target, identity, uri, dry, gio, glib, authorize)
                return kind, ""
            else:
                app = next((a for a in browsers if a.get_id() == previous), None)
                if not app and foreground:
                    try:
                        matches = [a for a in browsers if bound(a, foreground)]
                    except OSError:
                        matches = []
                    if len(matches) == 1:
                        app = matches[0]
                        using_front = True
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
            authorize()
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
            if not background:
                private_open(app, identity, None, dry, gio, glib, authorize)
            else:
                # The existing window needs no activation. Complete the
                # handshake before returning its ID on the same socket.
                authorize()
            ok = True
        elif using_front:
            ok = app.launch_uris([uri], None) if confirm_front() else gio.AppInfo.launch_default_for_uri(uri, None)
        elif app:
            authorize()
            ok = app.launch_uris([uri], None) if uri else app.launch([], None)
        else:
            authorize()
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

    name, previous, *foreground = sys.stdin.read().split("\0")
    # Applications must never inherit the result pipe.
    result = os.dup(1)
    os.dup2(2, 1)
    mode = sys.argv[1]
    activate = len(sys.argv) > 3 and sys.argv[3] == "1"
    os.environ.pop("XDG_ACTIVATION_TOKEN", None)
    os.environ.pop("DESKTOP_STARTUP_ID", None)
    if mode == "background" and (not activate or link(name.strip())):
        os.environ["DESKTOP_STARTUP_ID"] = "0"

    def recheck(front=False):
        os.write(result, b"!" if front else b"?")
        answer = os.read(result, 1)
        if front and answer == b"0":
            return False
        if answer != b"+":
            sys.exit(1)
        return True

    kind, app_id = dispatch(
        name,
        previous,
        mode == "dry-run",
        sys.argv[4:],
        Gio,
        GLib,
        drive=mode == "drive",
        activate=activate,
        authorize=recheck,
        foreground=foreground,
        confirm_front=lambda: recheck(True),
    )
    if mode != "dry-run":
        os.write(result, app_id.encode())
    sys.exit(kind)
