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
def prefs(tmp_path, monkeypatch):
    monkeypatch.setattr("freefall_desktop.settings.applications", lambda: ["kate", "kate2"])
    return config.Preferences(QSettings(str(tmp_path / "prefs.ini"), QSettings.IniFormat))


def test_secret_service_replacement_removal_and_locked(monkeypatch, capsys):
    wallet = {}

    from unittest.mock import MagicMock

    def start(argv, **kwargs):
        assert "synthetic" not in str(argv)
        assert "synthetic" not in str(kwargs["env"])
        assert kwargs["stderr"] == subprocess.PIPE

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


@pytest.mark.parametrize("page", ["Voice", "Shortcuts", "Memory", "App Notes"])
def test_form_instructions_fit_their_field(prefs, page):
    from PySide6.QtWidgets import QLabel

    app = QApplication.instance() or QApplication([])
    settings = Settings(prefs, lambda: None, lambda: None)
    settings.open_page(page)
    try:
        for width in (700, 850):
            settings.resize(width, 520)
            app.processEvents()
            for field in settings.findChildren(QLabel):
                if field.isVisible() and field.wordWrap():
                    assert field.height() >= field.heightForWidth(field.width()), field.text()
    finally:
        settings.close()


def test_microphone_default_is_chosen_at_startup(prefs):
    from PySide6.QtWidgets import QComboBox, QLabel

    app = QApplication.instance() or QApplication([])
    prefs.set("microphone", "input.usb")
    assert prefs.start()["microphone"] is None
    settings = Settings(prefs, lambda: None, lambda: None)
    settings.open_page("Voice")
    app.processEvents()
    assert any(w.currentText() == "Not connected (system default)" for w in settings.findChildren(QComboBox))
    assert any(
        "startup" in w.text() and "unplug the selected microphone during a recording" in w.text()
        for w in settings.findChildren(QLabel)
    )
    prefs.devices = {"input.usb": "USB microphone"}
    assert prefs.start()["microphone"] == "input.usb"
    settings.close()


def test_wallet_controls(prefs, monkeypatch):
    from PySide6.QtWidgets import QComboBox, QPushButton, QLineEdit, QMessageBox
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
        provider = next(w for w in view.findChildren(QComboBox) if w.findData("fake") >= 0)
        assert provider.currentData() == "openai"
        assert any(w.text() == prefs.model for w in view.findChildren(QLineEdit))
    click("Remove")
    wait(3)
    assert wallet == {}
    prefs.store.sync()
    assert b"synthetic" not in open(prefs.store.fileName(), "rb").read()
    view.close()
    app.processEvents()


def test_model_selection_updates_the_editor_without_losing_a_key_draft(prefs, monkeypatch):
    from PySide6.QtWidgets import QCheckBox, QComboBox, QLabel, QLineEdit
    from freefall_desktop import settings

    app = QApplication.instance() or QApplication([])
    view = Settings(prefs, lambda: None, lambda: None)
    view.open_page("Models")
    draft = next(w for w in view.findChildren(QLineEdit) if w.echoMode() == QLineEdit.Password)
    draft.setText("synthetic")
    monkeypatch.setattr(settings.Job, "start", lambda job: job.run())
    monkeypatch.setattr(settings.accounts, "detect", lambda **kw: {"codex": settings.accounts.SIGNED_IN})
    view.check_accounts(signed_in=True)
    assert any("(codex): signed in" in w.text() for w in view.findChildren(QLabel))
    plan = next(w for w in view.findChildren(QCheckBox) if "ChatGPT" in w.text())
    assert plan.isChecked()
    prefs.select("ollama", "local-model")
    assert not plan.isChecked()
    assert any(w.currentData() == "ollama" for w in view.findChildren(QComboBox))
    editor = next(w for w in view.findChildren(QLineEdit) if w.text() == "local-model")
    editor.setText("new-model")
    editor.editingFinished.emit()
    app.processEvents()
    assert prefs.model == "new-model"
    assert draft.isVisible() and draft.text() == "synthetic"
    view.close()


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


def test_wallet_mutation_survives_navigation(prefs, monkeypatch):
    from PySide6.QtWidgets import QPushButton, QLineEdit, QMessageBox
    from freefall_desktop import settings

    app = QApplication.instance() or QApplication([])
    pending = []

    def start(job):
        pending.append(job)

    monkeypatch.setattr(settings.Job, "start", start)
    monkeypatch.setattr(settings, "secret", lambda *a, **kw: True)
    monkeypatch.setattr(QMessageBox, "question", lambda *_: QMessageBox.Yes)
    prefs.saved.add("openai")
    view = Settings(prefs, lambda: None, lambda: None)

    def action(name):
        return next(b for b in view.findChildren(QPushButton) if b.text() == name and b.isVisible())

    view.open_page("Models")
    action("Replace").click()
    draft = next(w for w in view.findChildren(QLineEdit) if w.echoMode() == QLineEdit.Password)
    draft.setText("synthetic")
    view.wallet_result(True)
    assert draft.isVisible() and draft.text() == "synthetic"
    action("Save").click()
    view.open_page("About")
    view.open_page("Models")
    action("Remove").click()
    assert len(pending) == 1
    pending.pop().run()
    app.processEvents()

    def confirm(*_):
        view.wallet_result(True)
        return QMessageBox.Yes

    monkeypatch.setattr(QMessageBox, "question", confirm)
    action("Remove").click()
    assert len(pending) == 1
    pending.pop().run()
    assert "openai" not in prefs.saved
    view.close()


def test_lookup_failure_and_unlock_refresh(prefs, monkeypatch):
    from freefall_desktop.runtime import Runtime
    from PySide6.QtWidgets import QPushButton
    from freefall_desktop import __main__ as shell

    app = QApplication.instance() or QApplication([])
    monkeypatch.setattr(shell, "Preferences", lambda: prefs)
    monkeypatch.setattr(shell.Job, "start", lambda job: None)
    desktop = shell.Desktop(app)
    prefs.select("openai")
    desktop.settings.open_page("Models")
    runtime = desktop.runtime
    monkeypatch.setattr(subprocess, "Popen", lambda *a, **kw: (_ for _ in ()).throw(PermissionError()))
    with pytest.raises(OSError):
        prefs.keys()
    monkeypatch.setattr(config, "secret", lambda k: "synthetic" if k == "OPENAI_API_KEY" else None)
    monkeypatch.setattr(Runtime, "process", lambda *_: (_ for _ in ()).throw(RuntimeError()))
    runtime.port = 8765
    runtime.owner = {}
    with pytest.raises(RuntimeError):
        runtime.run_brain(prefs.keys())
    assert any(b.text() == "Remove" and b.isVisible() for b in desktop.settings.findChildren(QPushButton))
    desktop.close()
    desktop.settings.hide()
    desktop.panel.hide()
    app.aboutToQuit.disconnect(desktop.close)


def test_local_discovery_has_total_deadline(monkeypatch):
    import socket
    import threading
    from freefall_desktop.runtime import Job

    app = QApplication.instance() or QApplication([])
    a, b = socket.socketpair()
    a.settimeout(1)
    monkeypatch.setattr(config.HTTPConnection, "connect", lambda c: setattr(c, "sock", a))
    job = Job(app, config.pulled, lambda _: None)
    job.start()
    b.settimeout(3)
    b.recv(4096)
    b.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 10000\r\n\r\n")

    def drip():
        try:
            while not job.wait(100):
                b.sendall(b" ")
        except OSError:
            pass

    peer = threading.Thread(target=drip)
    peer.start()
    stopped = job.wait(1800)
    b.close()
    job.wait(3000)
    peer.join(2)
    assert stopped


def test_no_brain_and_unresponsive_worker_shutdown(prefs, monkeypatch):
    from freefall_desktop.runtime import Runtime
    from unittest.mock import Mock
    import socket

    app = QApplication.instance() or QApplication([])
    client = Runtime(app, prefs)
    events = []
    client.event.connect(events.append)
    client.port = 8765
    client.remaining = 1
    proc = client.worker = Mock()
    proc.write.return_value = 1
    proc.waitForFinished.side_effect = [False, True]
    monkeypatch.setattr(socket.socket, "connect_ex", lambda *a: 1)
    client.poll()
    assert "did not answer" in events[-1]["message"]
    assert client.worker is None
    proc.kill.assert_called_once()


def test_private_background_discloses_accessibility_only(prefs):
    prefs.set("provider", "openai")
    prefs.set("private", True)
    prefs.set("app", "Editor")
    assert "Editor" in prefs.consent_summary()
    assert "no screen pixels" in prefs.consent_summary()
    prefs.set("mode", "guide")
    assert "no screen pixels" not in prefs.consent_summary()


def test_cancel_during_login_status_ignores_late_success(prefs, monkeypatch, tmp_path):
    from freefall_desktop import settings
    from PySide6.QtCore import QThread

    app = QApplication.instance() or QApplication([])
    pending = []
    monkeypatch.setattr(settings.Job, "start", lambda job: pending.append(job))
    cli = tmp_path / "codex"
    cli.write_text('#!/bin/sh\n[ "$*" = login ] || exit 1\n')
    cli.chmod(0o700)
    monkeypatch.setattr(settings.accounts, "find", lambda *_: str(cli))
    monkeypatch.setattr(settings.accounts, "detect", lambda **kw: {"codex": settings.accounts.SIGNED_IN})
    prefs.select("ollama", "local-model")
    prefs.accounts = {"codex": settings.accounts.SIGNED_OUT}
    changes = []
    view = Settings(prefs, lambda: changes.append(prefs.model), lambda: None)
    view.open_page("Models")
    view.login_button.click()
    pending.pop().run()
    for _ in range(500):
        app.processEvents()
        if pending:
            break
        QThread.msleep(10)
    assert pending
    from PySide6.QtCore import QTimer

    assert not view.login.findChild(QTimer).isActive()
    assert view.login_button.text() == "Cancel"
    view.login_button.click()
    pending.pop().run()
    pending.pop().run()
    assert "cancelled" in view.account_status.text()
    assert prefs.model == "local-model" and not changes
    view.close()


@pytest.mark.parametrize("change_model", [True, False])
def test_login_uses_trusted_cli_and_respects_new_choices(prefs, monkeypatch, tmp_path, change_model):
    from freefall_desktop import settings

    app = QApplication.instance() or QApplication([])
    cli = tmp_path / "codex"
    cli.write_text("""#!/bin/sh
[ -z "$OPENAI_API_KEY" ] || exit 1
case "$*" in
    login) echo 'https://auth.openai.com/oauth/authorize?state=synthetic';;
    'login status') echo 'Logged in using ChatGPT (synthetic)' >&2;;
    *) exit 1;;
esac
""")
    cli.chmod(0o700)
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.delenv("FREEFALL_CODEX_BIN", raising=False)
    monkeypatch.delenv("CODEX_HOME", raising=False)
    monkeypatch.setenv("PATH", "")
    monkeypatch.setenv("OPENAI_API_KEY", "synthetic")
    monkeypatch.setattr(settings.chatgpt, "_candidate_dirs", lambda _: [str(tmp_path)])
    monkeypatch.setattr(settings.Job, "start", lambda job: job.run())
    prefs.accounts = {"codex": settings.accounts.SIGNED_OUT}
    prefs.select("ollama", "local-model")
    summary = prefs.consent_summary()
    changes = []
    view = Settings(prefs, lambda: changes.append(prefs.consent_summary()), lambda: None)
    view.open_page("Models")
    view.login_button.click()
    proc = view.login
    if change_model:
        prefs.select("openai", "custom")
    assert proc.waitForFinished(5000)
    app.processEvents()
    assert view.login is None and view.login_url is None
    assert "synthetic" not in view.account_status.text()
    assert prefs.accounts["codex"] == settings.accounts.SIGNED_IN
    if change_model:
        assert not changes and prefs.model == "custom"
    else:
        assert prefs["provider"] == "chatgpt" and changes == [prefs.consent_summary()]
        assert changes[0] != summary
        cli.write_text("#!/bin/sh\nexit 1\n")
        view.check_button.click()
        assert prefs.accounts["codex"] == settings.accounts.SIGNED_OUT
        assert view.login_button.isVisible() and len(changes) == 2
    view.close()


def test_login_page_is_only_openais_https_origin():
    from freefall_desktop.settings import login_page

    assert login_page(b"Open https://auth.openai.com/oauth?state=x\n").host() == "auth.openai.com"
    for bad in (
        b"http://auth.openai.com/",
        b"https://auth.openai.com.evil.example/",
        b"https://auth.openai.com:8443/",
        b"https://evil.example/https://auth.openai.com/",
    ):
        assert login_page(bad) is None


@pytest.mark.parametrize("choice", ["navigate", "edit", "refresh", "undo"])
def test_account_verification_follows_choices_not_page_redraws(prefs, monkeypatch, choice):
    from PySide6.QtTest import QTest
    from freefall_desktop import settings

    app = QApplication.instance() or QApplication([])
    pending = []
    monkeypatch.setattr(settings.Job, "start", lambda job: pending.append(job))
    monkeypatch.setattr(settings.accounts, "detect", lambda **kw: {"codex": settings.accounts.SIGNED_IN})
    prefs.accounts = {"codex": settings.accounts.MISSING}
    prefs.select("chatgpt" if choice in ("refresh", "undo") else "ollama")
    changes = []
    view = Settings(prefs, lambda: changes.append(prefs["provider"]), lambda: None)
    view.open_page("Models")
    assert view.plan.isEnabled() == (choice in ("refresh", "undo"))
    view.check_accounts(signed_in=choice not in ("refresh", "undo"))
    if choice == "edit":
        view.model_edit.selectAll()
        QTest.keyClicks(view.model_edit, "custom")
    elif choice == "undo":
        from PySide6.QtCore import Qt

        QTest.keyClicks(view.model_edit, "x")
        QTest.keyClick(view.model_edit, Qt.Key_Backspace)
    else:
        view.open_page("About")
        view.open_page("Models")
    pending.pop().run()
    app.processEvents()
    assert view.plan.isEnabled()
    if choice == "edit":
        assert view.model_edit.text() == "custom" and not changes
    else:
        assert changes == ["chatgpt"]
    view.close()


def test_manage_app_notes_with_cli(prefs, monkeypatch):
    from freefall.app_notes import AppNotes
    from PySide6.QtWidgets import QMessageBox

    app = QApplication.instance() or QApplication([])
    settings = Settings(prefs, lambda: None, lambda: None)
    settings.open_page("App Notes")
    notes = settings.notes
    notes.app.setCurrentText("kate")
    notes.line.setText("Use plain text")
    store = AppNotes.in_data_dir(prefs.directory)
    with store._locked():
        notes.add.click()
        assert "Try again" in notes.message.text()
        assert notes.line.text() == "Use plain text"
    notes.add.click()
    assert store.all() == {"kate": ["Use plain text"]}
    store.add("mail", "Short subjects")
    settings.open_page("App Notes")
    notes = settings.notes
    notes.rows.setCurrentRow(0)
    notes.line.setText("Use markdown")
    notes.edit.click()
    assert store.all()["kate"] == ["Use markdown"]
    notes.rows.setCurrentRow(0)
    notes.remove.click()
    assert store.all() == {"mail": ["Short subjects"]}
    for answer in (QMessageBox.No, QMessageBox.Yes):
        monkeypatch.setattr(QMessageBox, "question", lambda *args, reply=answer: reply)
        notes.clear.click()
        assert bool(store.all()) == (answer == QMessageBox.No)
    settings.close()
    app.processEvents()


@pytest.mark.parametrize("typed", ["Kate", "kat"])
def test_notes_tab_keeps_exact_executable(prefs, typed):
    from PySide6.QtTest import QTest
    from PySide6.QtCore import Qt

    app = QApplication.instance() or QApplication([])
    settings = Settings(prefs, lambda: None, lambda: None)
    settings.open_page("App Notes")
    app.processEvents()
    editor = settings.notes
    editor.app.setFocus()
    QTest.keyClicks(editor.app, typed)
    QTest.keyClick(editor.app, Qt.Key_Tab)
    QTest.keyClicks(editor.line, "Keep tabs")
    editor.add.click()
    assert editor.store.all() == {typed: ["Keep tabs"]}
    settings.close()
