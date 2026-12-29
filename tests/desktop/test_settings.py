import os
import subprocess
import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
pytest.importorskip("PySide6")
from PySide6.QtCore import QSettings
from PySide6.QtGui import QKeySequence
from PySide6.QtWidgets import QApplication
from freefall_desktop import config
from freefall_desktop.runtime import endpoint, environment
from freefall_desktop.settings import Settings, portal


@pytest.fixture
def prefs(tmp_path):
    return config.Preferences(QSettings(str(tmp_path / "prefs.ini"), QSettings.IniFormat))


def test_secret_service_replacement_removal_and_locked(monkeypatch, capsys):
    wallet = {}

    from unittest.mock import MagicMock

    def start(argv, **kwargs):
        assert "synthetic" not in str(argv)
        assert "synthetic" not in str(kwargs["env"])
        assert kwargs["stderr"] == subprocess.DEVNULL

        def communicate(*, input, timeout):
            if argv[1] == "store":
                wallet[argv[-1]] = input
            if argv[1] == "clear":
                del wallet[argv[-1]]
            return wallet.get(argv[-1], b""), None

        handle = MagicMock()
        handle.__enter__.return_value = handle
        handle.communicate.side_effect = communicate
        handle.returncode = 0
        return handle

    monkeypatch.setattr(subprocess, "Popen", start)
    k = "OPENAI_API_KEY"
    assert config.secret(k, "synthetic first")
    assert config.secret(k, " synthetic next ")
    assert config.secret(k) == "synthetic next"
    assert config.secret(k, remove=True)
    assert not config.secret(k)

    def locked(*args, **kwargs):
        raise subprocess.CalledProcessError(1, args[0], stderr=b"synthetic locked")

    monkeypatch.setattr(subprocess, "Popen", locked)
    assert not config.secret(k, "synthetic fail")
    assert not config.secret(k, remove=True)
    assert "synthetic" not in str(capsys.readouterr())


@pytest.mark.parametrize("key", ["Shift+K", "K", "Ctrl+Esc", "Alt+F4"])
def test_unsafe_shortcuts(key):
    with pytest.raises(ValueError):
        portal(QKeySequence(key))


def test_preferences_survive_restart_and_require_permission(prefs):
    assert prefs["mode"] == "background" and prefs.mode == "dry-run"
    assert prefs.start()["hide_password_managers"]
    assert prefs.start()["confirm_risky"] and prefs.start()["countdown_s"] == 3
    prefs.select("openai", "custom")
    prefs.set("mode", "drive")
    assert prefs.mode == "background"
    prefs.set("drive_consent", True)
    assert prefs.mode == "drive"
    prefs.set("drive_consent", False)
    assert prefs.mode == "background"
    prefs.select("chatgpt")
    assert prefs.model == "default"
    prefs.select("openai")
    prefs.store.sync()
    fresh = config.Preferences(QSettings(prefs.store.fileName(), QSettings.IniFormat))
    assert fresh.model == "custom"
    fresh.set("private", True)
    with pytest.raises(ValueError):
        fresh.start()
    fresh.set("app", "kate")
    assert fresh.start()["private"] == "kate"


def test_keys_only_for_brain(monkeypatch, prefs):
    monkeypatch.setenv("FOREIGN_API_KEY", "synthetic")
    monkeypatch.setenv("FREEFALL_OWNER_TOKEN", "stale")
    monkeypatch.setattr(config, "secret", lambda account: "synthetic")
    prefs.select("anthropic")
    assert set(prefs.keys()) == {"ANTHROPIC_API_KEY", "GEMINI_API_KEY", "OPENAI_API_KEY"}
    assert "synthetic" not in str(prefs.start())
    assert "FOREIGN_API_KEY" not in environment({}).keys()
    assert "FREEFALL_OWNER_TOKEN" not in environment({}).keys()
    with pytest.raises(ValueError):
        endpoint("ws://other.example.org:8765/v1/session", True)


def test_settings_pages(prefs):
    app = QApplication.instance() or QApplication([])
    settings = Settings(prefs, lambda: None, lambda: None)
    for page in settings.pages:
        settings.open_page(page)
        app.processEvents()
        assert settings.sidebar.currentItem().text() == page
    settings.close()


def test_wallet_controls(prefs, monkeypatch):
    from PySide6.QtWidgets import QPushButton, QLineEdit, QMessageBox
    from PySide6.QtTest import QTest
    from freefall_desktop import settings

    app = QApplication.instance() or QApplication([])
    wallet = {}

    def store(k, v, remove):
        if remove:
            wallet.pop(k)
        else:
            wallet[k] = v
        return True

    monkeypatch.setattr(settings, "secret", store)
    monkeypatch.setattr(QMessageBox, "question", lambda *_: QMessageBox.Yes)
    changes = []
    view = Settings(prefs, lambda: changes.append(prefs["provider"]), lambda: None)
    view.open_page("Models")

    def click(name):
        next(b for b in view.findChildren(QPushButton) if b.text() == name and b.isVisible()).click()

    def wait(n):
        for _ in range(100):
            QTest.qWait(10)
            if len(changes) == n:
                break
        assert changes == ["openai"] * n

    for n in (1, 2):
        if n == 2:
            click("Replace")
        draft = next(w for w in view.findChildren(QLineEdit) if w.echoMode() == QLineEdit.Password)
        draft.setText("synthetic" + str(n))
        click("Save")
        wait(n)
        assert wallet["OPENAI_API_KEY"] == "synthetic" + str(n)
    click("Remove")
    wait(3)
    assert wallet == {}
    prefs.store.sync()
    assert b"synthetic" not in open(prefs.store.fileName(), "rb").read()
    view.close()
    app.processEvents()


def test_local_speech_is_private(prefs, monkeypatch):
    prefs.select("anthropic")
    prefs.set("speech_model", "parakeet:v3")
    monkeypatch.setattr(config, "secret", lambda account: "synthetic")
    assert prefs.start()["voice_local"]
    assert list(prefs.keys()) == ["ANTHROPIC_API_KEY"]
    prefs.store.setValue("drive_consent", "yes?")
    assert not prefs["drive_consent"]


def test_connection_failures_and_provider_change(prefs):
    from freefall_desktop.runtime import Runtime

    app = QApplication.instance() or QApplication([])
    runtime = Runtime(app, prefs)
    messages = []
    runtime.event.connect(messages.append)
    prefs.set("brain", "ws://127.0.0.1:0/v1/session")
    runtime.launch()
    assert messages[-1]["type"] == "failure" and not runtime.worker
    prefs.set("share", prefs.consent_summary())
    view = Settings(prefs, runtime.shutdown, lambda: None)
    before = runtime.generation
    view.provider("gemini")
    assert runtime.generation > before
    assert prefs.consent_summary() != prefs["share"]
    view.close()


def test_locked_wallet_shutdown_interrupts_lookup(prefs, monkeypatch):
    from freefall_desktop.runtime import Job
    import threading
    import sys

    app = QApplication.instance() or QApplication([])
    started = threading.Event()
    real = subprocess.Popen
    calls = []

    def lock(argv, *args, **kw):
        calls.append(argv[-1])
        started.set()
        return real([sys.executable, "-c", "import time;time.sleep(3)"], *args, **kw)

    monkeypatch.setattr(subprocess, "Popen", lock)
    job = Job(app, prefs.keys, lambda _: None)
    job.start()
    assert started.wait(3)
    job.requestInterruption()
    stopped = job.wait(1000)
    if not stopped:
        job.wait()
    assert stopped and len(calls) == 1


def test_client_error_survives_exit(prefs, tmp_path):
    from freefall_desktop.runtime import Runtime
    from PySide6.QtTest import QTest

    app = QApplication.instance() or QApplication([])
    path = tmp_path / "client"
    path.write_text("""#!/bin/sh
read -r line
echo '{"type":"error","message":"Permission denied by the portal"}'
exit 1
""")
    path.chmod(0o700)
    prefs.set("auto", False)
    client = Runtime(app, prefs, str(path))
    events = []
    client.event.connect(events.append)
    client.launch()
    for _ in range(200):
        QTest.qWait(10)
        if client.worker is None:
            break
    client.shutdown()
    assert events[-1] == dict(type="failure", message="Permission denied by the portal")
