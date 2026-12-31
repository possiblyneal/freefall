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
    from freefall_desktop.runtime import Runtime

    runtime = Runtime(app, prefs)
    settings = Settings(prefs, lambda: None, lambda: None, runtime.speech)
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


def test_recognition_never_accepts_a_hosted_model_as_local(prefs):
    prefs.set("speech_model", "openai:unexpected")
    with pytest.raises(ValueError, match="speech model"):
        prefs.start()


def test_missing_model_remains_local_and_recoverable(prefs, monkeypatch):
    from PySide6.QtWidgets import QLabel
    from freefall.audio import local_speech

    app = QApplication.instance() or QApplication([])
    monkeypatch.setattr(local_speech, "installed", lambda _: False)
    prefs.set("speech_model", "whisper:small")
    settings = Settings(prefs, lambda: None, lambda: None)
    settings.open_page("Voice")
    app.processEvents()
    assert any("whisper:small is missing" in w.text() for w in settings.findChildren(QLabel))
    assert prefs.start()["voice_local"]
    settings.close()


def test_remove_selected_model_keeps_audio_local(prefs, monkeypatch, tmp_path):
    from PySide6.QtCore import QEventLoop, QTimer

    app = QApplication.instance() or QApplication([])
    monkeypatch.setenv("FREEFALL_MODELS_DIR", str(tmp_path))
    prefs.set("speech_model", "whisper:small")
    loop = QEventLoop()
    settings = Settings(prefs, loop.quit, lambda: None)
    settings.open_page("Voice")
    settings.manage_model("whisper:small", "remove")
    QTimer.singleShot(5000, loop.quit)
    loop.exec()
    app.processEvents()
    assert not prefs["speech_model"]
    assert prefs.start()["voice_local"]
    settings.close()


def test_refresh_recovers_saved_input_and_applies_whisper_language(prefs, monkeypatch):
    from PySide6.QtCore import QEventLoop, QTimer
    from freefall_desktop import settings
    from freefall_desktop.runtime import Runtime
    from freefall.cli import build_parser

    app = QApplication.instance() or QApplication([])
    prefs.set("microphone", "fixture.usb")
    prefs.set("speech_model", "whisper:small")
    prefs.set("language", "es")
    monkeypatch.setattr(settings, "microphones", lambda: {"fixture.usb": "Test microphone"})
    loop = QEventLoop()
    view = Settings(prefs, loop.quit, lambda: None)
    view.open_page("Voice")
    view.refresh_inputs()
    QTimer.singleShot(5000, loop.quit)
    loop.exec()
    app.processEvents()
    assert prefs.start()["microphone"] == "fixture.usb"
    runtime = Runtime(app, prefs)
    runtime.port = 8765
    runtime.owner = {}
    launched = []
    monkeypatch.setattr(settings.QProcess, "start", lambda self, program, args: launched.append(args))
    runtime.run_brain({})
    runtime.shutdown()
    args = build_parser().parse_args(launched[0][3:])
    assert (args.stt, args.stt_language) == ("whisper:small", "es")
    view.close()


def test_spoken_replies_disclose_hosted_audio_before_switching(prefs, monkeypatch):
    from PySide6.QtWidgets import QCheckBox, QComboBox, QMessageBox, QPushButton
    from freefall_desktop.runtime import Runtime

    app = QApplication.instance() or QApplication([])
    runtime = Runtime(app, prefs)
    previews = []
    monkeypatch.setattr(runtime.speech, "preview", lambda: previews.append(prefs["voice_engine"]))
    view = Settings(prefs, lambda: pytest.fail("restarted session"), lambda: None, runtime.speech)
    view.open_page("Voice")
    toggle = next(w for w in view.findChildren(QCheckBox) if w.text() == "Speak replies")
    engine = next(w for w in view.findChildren(QComboBox) if w.findData("system") >= 0)
    test = next(w for w in view.findChildren(QPushButton) if w.text() == "Play a test reply")
    assert not toggle.isChecked() and not engine.isEnabled() and not test.isEnabled()
    toggle.click()
    test.click()
    assert previews == ["system"]
    for answer, expected in [(QMessageBox.No, "system"), (QMessageBox.Yes, "openai")]:

        def confirm(parent, title, message, *args, answer=answer):
            assert "reply text" in message and "OpenAI" in message
            return answer

        monkeypatch.setattr(QMessageBox, "question", confirm)
        engine.setCurrentIndex(engine.findData("openai"))
        engine.activated.emit(engine.currentIndex())
        assert prefs["voice_engine"] == engine.currentData() == expected
    toggle.click()
    assert not prefs["speak"] and not test.isEnabled()
    view.close()


def test_refresh_uses_the_input_selected_during_the_scan(prefs, monkeypatch):
    from freefall_desktop import settings

    app = QApplication.instance() or QApplication([])
    scans = []
    monkeypatch.setattr(settings.Job, "start", lambda job: scans.append(job))
    prefs.devices = {"a": "A", "b": "B"}
    changes = []
    view = Settings(prefs, lambda: changes.append(prefs.start()["microphone"]), lambda: None)
    view.open_page("Voice")
    view.refresh_inputs()
    view.set("microphone", "b")
    scans[0].result.emit({"a": "A"})
    app.processEvents()
    assert changes == ["b", None]
    view.close()


def test_replaced_page_cannot_enable_hosted_voice(prefs, monkeypatch):
    from PySide6.QtWidgets import QComboBox, QMessageBox
    from freefall_desktop.runtime import Runtime

    app = QApplication.instance() or QApplication([])
    prefs.set("speak", True)
    runtime = Runtime(app, prefs)
    view = Settings(prefs, lambda: None, lambda: None, runtime.speech)
    view.open_page("Voice")

    def confirm(*args):
        view.render()
        app.processEvents()
        return QMessageBox.Yes

    monkeypatch.setattr(QMessageBox, "question", confirm)
    engine = next(w for w in view.findChildren(QComboBox) if w.findData("system") >= 0)
    engine.setCurrentIndex(engine.findData("openai"))
    engine.activated.emit(engine.currentIndex())
    assert prefs["voice_engine"] == "system"
    view.close()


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
    from PySide6.QtWidgets import QLabel

    assert any("Private mode uses the shared app" in w.text() for w in notes.findChildren(QLabel))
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


def test_private_background_window_instructions(prefs):
    from PySide6.QtWidgets import QLabel

    app = QApplication.instance() or QApplication([])
    prefs.set("provider", "openai")
    prefs.set("private", True)
    prefs.set("mode", "guide")
    settings = Settings(prefs, lambda: None, lambda: None)
    try:
        settings.open_page("Privacy")
        for mode in ("guide", "background", "guide"):
            # The command box can switch modes without reopening this page.
            prefs.set("mode", mode)
            for width in (700, 850):
                settings.resize(width, 520)
                app.processEvents()
                labels = [w for w in settings.findChildren(QLabel) if w.isVisible()]
                text = " ".join(w.text() for w in labels)
                assert "App to share" in text
                assert "Background" in text and "one visible window" in text and "no screen pixels" in text
                assert "KWin" in text and "Guide" in text and "Ctrl+Shift+F12" in text
                for field in labels:
                    if field.wordWrap():
                        assert field.height() >= field.heightForWidth(field.width()), field.text()
    finally:
        settings.close()


def test_private_foreground_modes_use_new_kwin_approval(prefs):
    prefs.set("provider", "openai")
    prefs.set("private", True)
    prefs.set("app", "Editor")
    prefs.set("drive_consent", True)
    for mode in ("guide", "drive"):
        prefs.set("mode", mode)
        assert prefs.start()["private_pixels"]
        summary = prefs.consent_summary()
        assert all(word in summary for word in ("KWin", "Editor", "dialogs", "Ctrl+Shift+F12"))
    prefs.set("mode", "background")
    assert not prefs.start()["private_pixels"]


def test_private_window_pixels_require_explicit_choice(prefs):
    prefs.set("provider", "openai")
    prefs.set("private", True)
    prefs.set("app", "Editor")
    assert not prefs.start()["private_pixels"]
    prefs.set("private_pixels", True)
    assert prefs.start()["private_pixels"]
    assert "KWin" in prefs.consent_summary() and "dialogs" in prefs.consent_summary()
    prefs.set("private", False)
    assert not prefs.start()["private_pixels"]


def test_manual_remote_brain_is_distinct_from_provider(monkeypatch, prefs):
    from freefall_desktop.runtime import Runtime

    app = QApplication.instance() or QApplication([])
    prefs.set("auto", False)
    prefs.set("brain", "wss://brain.example.org:9443/v1/session")
    with pytest.raises(ValueError):
        endpoint(prefs["brain"], True)
    with pytest.raises(ValueError):
        endpoint("ws://brain.example.org:9443/v1/session", False)
    prefs.set("mode", "guide")
    worker = Runtime(None, prefs)
    launched = []
    monkeypatch.setattr(worker, "run_client", lambda: launched.append((worker.url, worker.owner, worker.start)))
    monkeypatch.setattr(prefs, "keys", lambda: pytest.fail("manual brain must not read local keys"))
    worker.launch()
    assert launched[0][:2] == (prefs["brain"], {})
    assert "brain.example.org:9443" in prefs.consent_summary()
    prefs.set("brain", "wss://other.example.org:9443/v1/session")
    worker.launch()
    assert launched[1][0] == prefs["brain"]
    assert "other.example.org:9443" in prefs.consent_summary()
    assert "brain.example.org" not in prefs.consent_summary()
    worker.shutdown()
    app.processEvents()


@pytest.mark.parametrize(
    "host", ["bad host", "me@brain", "brain:0", "brain:65536", "brain?x", "brain#x", "-bad", "127.1", "brain/other"]
)
def test_invalid_remote_brain(host):
    with pytest.raises(ValueError):
        endpoint(f"wss://{host}/v1/session", False)


def test_drawing_visibility_is_opt_in_and_never_enables_private_sharing(prefs):
    prefs.set("mode", "guide")
    assert not prefs.start()["see_drawings"]
    prefs.set("see_drawings", True)
    assert prefs.start()["see_drawings"] and not prefs.start()["see_freefall"]
    prefs.set("private", True)
    prefs.set("app", "kate")
    assert not prefs.start()["see_drawings"]
    assert "drawings" in prefs.consent_summary()


def test_speed_choice_reaches_worker_after_restart(prefs):
    from PySide6.QtWidgets import QComboBox

    app = QApplication.instance() or QApplication([])
    changes = []
    view = Settings(prefs, lambda: changes.append(prefs.start()["speed"]), lambda: None)
    view.open_page("General")
    speed = next(box for box in view.findChildren(QComboBox) if box.findText("Careful") >= 0)
    assert speed.isEnabled()
    assert speed.currentText() == "Normal"
    for choice in (0, 2, 1):
        speed.setCurrentIndex(speed.findData(choice))
        speed.activated.emit(speed.currentIndex())
        app.processEvents()
        prefs.store.sync()
        fresh = config.Preferences(QSettings(prefs.store.fileName(), QSettings.IniFormat))
        assert fresh.start()["speed"] == choice
    assert changes == [0, 2, 1]
    view.close()
    for broken in ("oops", -1, 3):
        prefs.store.setValue("speed", broken)
        assert prefs.start()["speed"] == 1
