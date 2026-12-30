"""Linux desktop services at the Swift OpenTarget boundary."""

import os
import runpy
import subprocess
from pathlib import Path
from types import SimpleNamespace

import pytest

SCRIPT = Path(__file__).parents[1] / "clients/linux/src/input/xdg.py"
xdg = SimpleNamespace(**runpy.run_path(str(SCRIPT)))


@pytest.mark.parametrize(
    "name,code",
    [
        ("file:///etc/passwd", 20),
        ("javascript:alert(1)", 20),
        ("SSH://user@example.org", 20),
        ("https:///missing", 21),
        ("https://exa^mple.org", 21),
        ("https://exa|mple.org", 21),
        ("https://[::1]x", 21),
        ("https://example.org:65536", 21),
        ("https://user@example.org", 21),
        ("https://example.org/%E2%80%AEfdp.exe", 21),
        ("https://example.org/%ff", 21),
        ("mailto:a@example.org?cc=someone", 21),
        ("mailto:a@example.org?subject=x%0Aheader", 21),
        ("mailto:a@example.com,b@example.org", 21),
        ("https://example.org/%00", 21),
    ],
)
def test_invalid_destinations(name, code):
    with pytest.raises(SystemExit) as refused:
        xdg.link(name)
    assert refused.value.code == code


class App:
    def __init__(self, name, desktop, visible=True):
        self.name = name
        self.desktop = desktop
        self.visible = visible
        self.calls = []

    def should_show(self):
        return self.visible

    def get_name(self):
        return self.name

    def get_id(self):
        return self.desktop

    def get_executable(self):
        return os.readlink("/proc/self/exe")

    def get_supported_types(self):
        return ["x-scheme-handler/https"]

    def supports_uris(self):
        return True

    def launch_uris(self, urls, _):
        self.calls.append(urls)
        return True

    def launch(self, files, _):
        self.calls.append(files)
        return False


class Bus:
    interfaces = ["org.freedesktop.Application"]
    fail = False

    def lookup_interface(self, name):
        if name in self.interfaces:
            signatures = ["as", "a{sv}"]
            if name == "org.gtk.Application":
                signatures.insert(1, "s")
            method = SimpleNamespace(in_args=[SimpleNamespace(signature=s) for s in signatures], out_args=[])
            return SimpleNamespace(lookup_method=lambda key: method if key == "Open" else None)
        return None

    def __init__(self, owner_pid):
        self.owner_pid = owner_pid
        self.calls = []

    def call_sync(self, dest, path, interface, method, args, *_):
        if method == "GetNameOwner":
            return (":1.24",)
        if method == "GetConnectionUnixProcessID":
            assert args == (":1.24",)
            return (self.owner_pid,)
        if method == "Introspect":
            assert dest == ":1.24"
            return ("fixture",)
        self.interface = interface
        self.calls.append((dest, method, args))
        if self.fail:
            raise RuntimeError("Reply lost")
        return ()


def launch(name, *apps, dry=False, private=False, previous="", bus=None, activate=False):
    identity = [str(os.getpid()), Path("/proc/self/stat").read_text().rsplit(")", 1)[1].split()[19]] if private else []
    gio = SimpleNamespace(
        AppInfo=SimpleNamespace(get_all=lambda: apps),
        DBusNodeInfo=SimpleNamespace(new_for_xml=lambda xml: bus),
        BusType=SimpleNamespace(SESSION=0),
        DBusCallFlags=SimpleNamespace(NO_AUTO_START=2, NONE=0),
        bus_get_sync=lambda *_: bus,
    )
    glib = SimpleNamespace(Variant=lambda sig, args: args, Error=RuntimeError)
    return xdg.dispatch(name, previous, dry, identity, gio, glib, activate=activate)


def test_words_require_a_unique_last_word_and_three_characters():
    apps = [
        App(name, str(i) + ".desktop")
        for i, name in enumerate(("Time Machine", "Find My", "ABC Go", "Editor Pro 2025", "Team Editor", "Two Editors"))
    ]
    for query in ("Time", "Find", "Go", "Edit", "Team"):
        with pytest.raises(SystemExit) as refused:
            launch(query, *apps, dry=True)
        assert refused.value.code == 23
    for query, index in (("Machine Time", 0), ("Pro", 3), ("Editor", 4)):
        assert launch(query, *apps, dry=True) == (10, apps[index].desktop)
    with pytest.raises(SystemExit):
        launch("Editor", *apps, App("Other Editor", "other.desktop"), dry=True)


def test_kde_alias_localized_name_hidden_and_failure():
    # Cases adapted from walidboulanouar/freefall PRs 1916 and 1396.
    app = App("Configurações do sistema", "org.kde.systemsettings.desktop")
    for name in ["settings", "Configurações do Sistema", "org.kde.systemsettings"]:
        assert launch(name, app, dry=True) == (10, app.desktop)
    assert not app.calls
    with pytest.raises(SystemExit) as error:
        launch("settings", app)
    assert error.value.code == 1
    for name in ("settings --help", "unknown", "settings; echo bad", "secret"):
        with pytest.raises(SystemExit) as missing:
            launch(name, app, App("secret", "hidden.desktop", False))
        assert missing.value.code == 23
    assert app.calls == [[]]


@pytest.mark.skipif(not Path("/proc/self/stat").exists(), reason="Linux process binding")
def test_browser_routing_dry_run_and_private(tmp_path):
    app = App("Browser", "org.example.browser.desktop")
    link = "https://example.org"
    assert launch(link, app, dry=True) == (12, "")
    assert launch("mailto:a@example.org?subject=Hi%20there", app, dry=True) == (13, "")
    assert launch(str(tmp_path), app, dry=True) == (11, "")
    assert not app.calls
    bus = Bus(os.getpid() + 1)
    with pytest.raises(SystemExit) as mismatch:
        launch(link, app, private=True, bus=bus)
    assert mismatch.value.code == 22 and not bus.calls and not app.calls
    bus.owner_pid = os.getpid()
    launch(link, app, private=True, bus=bus)
    assert bus.calls == [(":1.24", "Open", ([link], {}))]
    launch("Browser", app, private=True, bus=bus, activate=True)
    assert bus.calls[-1] == (":1.24", "Activate", ({},))
    bus.owner_pid += 1
    with pytest.raises(SystemExit) as denied:
        launch("Browser", app, private=True, bus=bus, activate=True)
    assert denied.value.code == 22 and len(bus.calls) == 2
    launch(link, app, previous=app.desktop)
    assert app.calls == [[link]]
    for name in ("mailto:a@example.org", str(tmp_path)):
        with pytest.raises(SystemExit) as refused:
            launch(name, app, private=True)
        assert refused.value.code == 22
    with pytest.raises(SystemExit) as ambiguous:
        launch(link, app, App("Other", "other.desktop"), private=True)
    assert ambiguous.value.code == 24
    file = tmp_path / "script"
    file.touch(mode=0o700)
    with pytest.raises(SystemExit) as refused:
        launch(str(file), app, dry=True)
    assert refused.value.code == 23


def test_real_gio_resolution_without_launching(tmp_path):
    py = Path("/usr/bin/python3")
    if not py.exists() or subprocess.run([str(py), "-I", "-c", "from gi.repository import Gio"]).returncode:
        pytest.skip("Debian python3-gi required")
    apps = tmp_path / "applications"
    apps.mkdir()
    (apps / "org.kde.kcalc.desktop").write_text(
        "[Desktop Entry]\nType=Application\nName=KCalc\nName[fr]=Calculatrice\nExec=/bin/false\n"
    )
    (tmp_path / "Downloads").mkdir()
    for name, code in [
        ("calculator", 10),
        ("Calculatrice", 10),
        ("downloads folder", 11),
        ("https://example.org", 12),
        ("mailto:x@example.org", 13),
    ]:
        r = subprocess.run(
            [str(py), "-I", str(SCRIPT), "dry-run"],
            input=(name + "\0").encode(),
            env=dict(HOME=str(tmp_path), XDG_DATA_HOME=str(tmp_path), XDG_DATA_DIRS=str(tmp_path), PATH="/usr/bin"),
        )
        assert r.returncode == code


def test_recheck_after_discovery_before_dispatch():
    app = App("Browser", "org.example.browser.desktop")
    gio = SimpleNamespace(AppInfo=SimpleNamespace(get_all=lambda: [app]))

    def stop():
        raise SystemExit(24)

    with pytest.raises(SystemExit) as stopped:
        xdg.dispatch("Browser", "", False, None, gio, None, authorize=stop)
    assert stopped.value.code == 24 and not app.calls
    with pytest.raises(SystemExit) as attempted:
        xdg.dispatch("Browser", "", False, None, gio, None, authorize=lambda: None)
    assert attempted.value.code == 1 and app.calls == [[]]


@pytest.mark.skipif(not Path("/proc/self/stat").exists(), reason="Linux process binding")
@pytest.mark.parametrize("private", [False, True])
@pytest.mark.parametrize("answer", [b"-", b"+"])
def test_helper_waits_for_permission_and_returns_only_the_desktop_id(tmp_path, answer, private):
    import socket

    py = Path("/usr/bin/python3")
    if not py.exists() or subprocess.run([str(py), "-I", "-c", "from gi.repository import Gio"]).returncode:
        pytest.skip("Debian python3-gi required")
    apps = tmp_path / "applications"
    apps.mkdir()
    desktop = "org.example.Test.desktop"
    exe = f"/proc/{os.getpid()}/exe" if private else "/usr/bin/true"
    (apps / desktop).write_text(f"[Desktop Entry]\nType=Application\nName=Test\nExec={exe}\n")
    pid = str(os.getpid())
    args = (
        ["background", pid, "0", pid, Path("/proc/self/stat").read_text().rsplit(")", 1)[1].split()[19]]
        if private
        else ["drive", pid, "1"]
    )
    parent, child = socket.socketpair()
    with (
        subprocess.Popen(
            [str(py), "-I", str(SCRIPT), *args],
            stdin=subprocess.PIPE,
            stdout=child,
            stderr=subprocess.DEVNULL,
            env=dict(HOME=str(tmp_path), XDG_DATA_HOME=str(tmp_path), XDG_DATA_DIRS=str(tmp_path), PATH="/usr/bin"),
        ) as helper,
        parent,
        child,
    ):
        helper.stdin.write(b"Test\x00")
        helper.stdin.close()
        child.close()
        parent.settimeout(5)
        assert parent.recv(1) == b"?"
        assert helper.poll() is None
        parent.sendall(answer)
        assert helper.wait(5) == (10 if answer == b"+" else 1)
        assert parent.recv(512) == (desktop.encode() if answer == b"+" else b"")


@pytest.mark.skipif(not Path("/proc/self/stat").exists(), reason="Linux process binding")
def test_task_then_foreground_then_default():
    url = "https://example.org"
    task = App("Navegador", "org.example.Task.desktop")
    front = App("Navigateur", "org.example.Front.desktop")
    task.get_executable = lambda: "/bin/true"
    defaults = []
    identity = [str(os.getpid()), Path("/proc/self/stat").read_text().rsplit(")", 1)[1].split()[19]]
    gio = SimpleNamespace(
        AppInfo=SimpleNamespace(
            get_all=lambda: [front, task],
            launch_default_for_uri=lambda uri, _: defaults.append(uri) or True,
        )
    )

    def route(previous="", focus=identity):
        return xdg.dispatch(url, previous, False, None, gio, None, foreground=focus)

    assert route(task.desktop) == (12, "")
    assert task.calls == [[url]] and not front.calls and not defaults
    assert route("gone.desktop") == (12, "")
    assert front.calls == [[url]] and not defaults
    route(focus=[identity[0], "0"])
    assert defaults == [url]
    task.get_executable = front.get_executable
    route()
    assert defaults == [url, url]
    task.get_executable = lambda: "/bin/true"
    xdg.dispatch(url, "", False, None, gio, None, foreground=identity, confirm_front=lambda: False)
    assert defaults == [url, url, url] and front.calls == [[url]]
    front.launch_uris = lambda urls, _: front.calls.append(urls) or False
    with pytest.raises(SystemExit) as failed:
        route()
    assert failed.value.code == 1 and front.calls == [[url], [url]] and len(defaults) == 3


@pytest.mark.parametrize(
    "interfaces", [[], ["org.gtk.Application"], ["org.gtk.Application", "org.freedesktop.Application"]]
)
@pytest.mark.skipif(not Path("/proc/self/stat").exists(), reason="Linux process binding")
def test_private_interface_selected_before_single_dispatch(interfaces):
    url = "https://example.org"
    app = App("Navigateur", "org.example.Web.desktop")
    bus = Bus(os.getpid())
    bus.interfaces = interfaces
    if not interfaces:
        with pytest.raises(SystemExit) as refused:
            launch(url, app, private=True, bus=bus)
        assert refused.value.code == 24 and not bus.calls
    else:
        launch(url, app, private=True, bus=bus)
        gtk = len(interfaces) == 1
        assert bus.interface == ("org.gtk.Application" if gtk else "org.freedesktop.Application")
        assert bus.calls == [(":1.24", "Open", ([url], "", {}) if gtk else ([url], {}))]
        bus.fail = True
        with pytest.raises(RuntimeError):
            launch(url, app, private=True, bus=bus)
        assert len(bus.calls) == 2
    assert not app.calls
