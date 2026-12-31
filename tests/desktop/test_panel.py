"""Exercise the real command panel with a synthetic client, without a portal."""

import os
import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
pytest.importorskip("PySide6")
from PySide6.QtCore import QSettings, Qt
from PySide6.QtGui import QPalette, QColor
from PySide6.QtTest import QTest
from PySide6.QtWidgets import QApplication
from freefall_desktop.panel import Panel
from freefall_desktop.config import Preferences
from freefall_desktop.runtime import Runtime


@pytest.fixture
def panel(tmp_path):
    app = QApplication.instance() or QApplication([])
    p = Preferences(QSettings(str(tmp_path / "prefs.ini"), QSettings.IniFormat))
    runtime = Runtime(app, p)
    events = []
    runtime.send = lambda kind, **args: events.append(dict(type=kind, **args)) or True
    view = Panel(p, runtime, lambda: None, lambda: None, lambda: None)
    view.present()
    app.processEvents()
    yield view, events
    view.stop()
    view.close()
    view.activity.hide()
    view.deleteLater()
    app.processEvents()


@pytest.mark.parametrize("dark", [False, True])
def test_reopen_running_task(panel, dark):
    view, sent = panel
    palette = QPalette()
    palette.setColor(QPalette.Window, QColor("black" if dark else "white"))
    palette.setColor(QPalette.WindowText, QColor("white" if dark else "black"))
    view.setPalette(palette)
    view.receive(dict(type="ready", verified=True))
    assert not view.mode_box.group.buttons()[2].isEnabled()
    QTest.keyClicks(view.ask, "Open Kate")
    QTest.keyClick(view.ask, Qt.Key_Return)
    assert sent == [dict(type="text", text="Open Kate")]
    assert view.activity.isVisible()
    view.receive(dict(type="task.updated", data=dict(task_id=1, title="Open Kate", state="active")))
    QTest.keyClick(view.ask, Qt.Key_Escape)
    assert not view.isVisible()
    view.receive(dict(type="computer.label.updated", data=dict(label="Working", detail="Reading buttons")))
    view.receive(dict(type="open"))
    QApplication.processEvents()
    assert view.isVisible() and len(sent) == 1
    assert view.title.text() == "Open Kate" and "Reading buttons" in view.steps.text()
    assert view.status.palette().windowText().color() == palette.windowText().color()
    QTest.keyClick(view.ask, Qt.Key_Tab)
    assert not view.ask.hasFocus()
    view.receive(dict(type="task.updated", data=dict(task_id="1", title="Open Kate", state="done")))
    assert not view.current and len(view.tasks) == 1
    view.stop()
    assert sent[-1]["type"] == "cancel"


def test_stop_revokes_consent_and_clears_pending(panel):
    view, sent = panel
    view.state("Connecting")
    view.ask.setText("queued")
    view.submit()
    view.receive(dict(type="consent", id="prompt", message="Provider has changed"))
    view.stop()
    view.receive(dict(type="ready"))
    assert sent == [dict(type="consent", id="prompt", allow=False), dict(type="cancel")]


def test_partial_is_never_actionable(panel):
    view, sent = panel
    view.receive(dict(type="ready"))
    view.receive(dict(type="say.partial", data=dict(text="draft")))
    assert not view.insert_button.isVisible()
    view.receive(dict(type="say.partial", data=dict(text="", withdrawn=True)))
    assert not view.answer.isVisible()
    view.receive(dict(type="say", data=dict(text="<plain>")))
    assert view.text.text() == "<plain>" and view.insert_button.isVisible()
    view.receive(dict(type="error", message="No connection"))
    assert view.text.text() == "No connection" and not view.insert_button.isVisible()


def test_overlay_requests_no_focus_and_matches_scoped_kwin_rule(panel):
    from configparser import ConfigParser
    from pathlib import Path

    view, sent = panel
    assert view.activity.windowTitle() == "Freefall Controls"
    assert view.activity.windowFlags() & Qt.WindowDoesNotAcceptFocus
    assert view.activity.testAttribute(Qt.WA_ShowWithoutActivating)
    linux = Path(__file__).resolve().parents[2] / "clients/linux"
    config = ConfigParser()
    config.read(linux / "kwin/freefall-controls.kwinrule")
    assert config.sections() == ["Freefall Controls"]
    rule = config["Freefall Controls"]
    assert rule["title"] == view.activity.windowTitle() and rule["title"] != view.windowTitle()
    assert rule["wmclass"] == "ai.freefall.app"
    assert rule["titlematch"] == rule["wmclassmatch"] == "1"  # Exact match
    assert rule["aboverule"] == rule["acceptfocusrule"] == "2"  # Force
    assert rule.getboolean("above") and not rule.getboolean("acceptfocus")


def test_local_voice_and_reconnect(panel):
    view, sent = panel
    view.receive(dict(type="ready", voice_local=True, missing_key_env="OPENAI_API_KEY"))
    assert not view.live.isEnabled()
    assert "OPENAI_API_KEY" in view.message.text()
    view.receive(dict(type="reconnecting", message="Trying again"))
    assert not view.connected
    view.receive(dict(type="reconnected", message="Connected"))
    assert view.connected


def test_reconnection_retains_the_new_disclosure(panel):
    view, _ = panel
    view.receive(dict(type="ready", message="Previous recipients"))
    view.receive(dict(type="reconnecting", message="Trying again"))
    view.receive(dict(type="ready", message="New recipients", verified=False, missing_key_env="OPENAI_API_KEY"))
    view.receive(dict(type="reconnected", message="Back online"))
    details = view.message.text()
    assert "New recipients" in details and "Previous recipients" not in details
    assert "started separately" in details and "OPENAI_API_KEY" in details and "Back online" in details


@pytest.mark.parametrize("live", [False, True])
def test_microphone_status_during_a_task(panel, live):
    from PySide6.QtWidgets import QProgressBar, QLabel

    view, _ = panel
    view.receive(dict(type="ready"))
    view.receive(dict(type="task.updated", data=dict(task_id=1, title="Request", state="active")))
    view.receive(dict(type="microphone", on=True, live=live, level=0.2))
    meter = view.findChild(QProgressBar)
    assert meter and meter.isVisible() and meter.accessibleName()
    quiet = meter.value()
    view.receive(dict(type="microphone", on=True, live=live, level=0.9))
    loud = meter.value()
    assert 0 < quiet < loud < 90
    view.receive(dict(type="microphone", on=True, live=live, level=0))
    assert quiet < meter.value() < loud
    view.receive(dict(type="microphone_warning", message="No microphone audio"))
    warning = next(w for w in view.findChildren(QLabel) if w.text() == "No microphone audio")
    assert warning.isVisible() and view.status.text() == "Working"
    view.receive(dict(type="microphone", on=True, live=live, level=0.5))
    assert not warning.isVisible()
    view.receive(dict(type="microphone", on=False, live=False))
    assert not meter.isVisible()
    view.receive(dict(type="microphone", on=True, live=live, level=0.5))
    view.receive(dict(type="reconnecting", message="Trying again"))
    assert not meter.isVisible() and not view.mic.isChecked()


def test_report_excludes_task_and_screen_text(panel, monkeypatch):
    view, _ = panel
    view.receive(dict(type="ready"))
    view.receive(dict(type="task.updated", data=dict(task_id=2, title="Private request", state="active")))
    view.receive(dict(type="error", message="Personal error"))
    assert view.report_button.isVisible()
    copied = []
    monkeypatch.setattr(view, "copy_text", copied.append)
    view.report_button.click()
    (report,) = copied
    assert "Private request" not in report and "Personal error" not in report
    assert "Last task steps: 0" in report


def test_confirmation_identity_pause_and_disconnect(panel, monkeypatch):
    from freefall_desktop import panel as ui
    from PySide6.QtWidgets import QWidget

    class Pill(QWidget):
        def __init__(self, request, summary, countdown, reply, limit):
            super().__init__()
            self.reply = reply
            self.limit = limit
            self.request = request

        def cancel(self):
            self.reply(self.request, False)

    view, sent = panel
    monkeypatch.setattr(ui, "ConfirmPill", Pill)
    view.receive(dict(type="ready"))
    view.receive(dict(type="confirm", id="a", message="First", countdown_s=10))
    first = view.activity.pill
    assert first.limit == 3
    view.receive(dict(type="confirm", id="b", message="Next", countdown_s=10))
    first.reply("a", True)
    view.receive(dict(type="confirm_closed", id="a"))
    assert view.activity.request == "b"
    view.receive(dict(type="capture_hold", message="Paused for privacy"))
    assert view.status.text() == "Paused" and not view.activity.pill
    assert [(e["id"], e["allow"]) for e in sent] == [("a", False), ("b", False)]
    view.receive(dict(type="capture_hold", message=None))
    assert view.status.text() == "Ready"
    view.receive(dict(type="live.state", data=dict(on=True)))
    view.receive(dict(type="reconnecting", message="Lost connection"))
    assert not view.live.isChecked() and not view.mic.isChecked()


def test_single_session_tray_and_provider_consent(monkeypatch, tmp_path):
    from PySide6.QtWidgets import QMessageBox, QSystemTrayIcon
    from freefall_desktop import __main__ as shell

    app = QApplication.instance() or QApplication([])
    prefs = Preferences(QSettings(str(tmp_path / "desktop.ini"), QSettings.IniFormat))
    prefs.set("drive_step", True)
    monkeypatch.setattr(shell, "Preferences", lambda: prefs)
    monkeypatch.setattr(shell.Job, "start", lambda _: None)
    launches = []
    monkeypatch.setattr(shell.Runtime, "launch", lambda _: launches.append(prefs["provider"]))
    prompts = []

    def prompt(box):
        prompts.append(box.informativeText())
        return 0

    monkeypatch.setattr(QMessageBox, "exec", prompt)
    monkeypatch.setattr(
        QMessageBox, "clickedButton", lambda box: next(b for b in box.buttons() if b.text() == "I understand")
    )
    desktop = shell.Desktop(app)
    desktop.initial(None)
    assert launches == ["fake"]
    desktop.panel.receive(dict(type="ready"))
    desktop.panel.ask.setText("An unfinished request")
    desktop.panel.hide()
    desktop.activate(QSystemTrayIcon.Trigger)
    assert desktop.panel.ask.text() == "An unfinished request"
    assert launches == ["fake"]
    desktop.settings.provider("anthropic")
    desktop.connect()
    assert len(prompts) == 2 and "Anthropic" in prompts[-1]
    assert launches == ["fake", "anthropic"]
    desktop.close()
    desktop.panel.hide()
    desktop.settings.hide()
    app.aboutToQuit.disconnect(desktop.close)
    app.processEvents()


def test_launcher_second_process_reuses_panel(tmp_path):
    import subprocess
    import sys
    import time

    # The launcher owns the real Qt lock and socket. Only discovery and the
    # desktop bus are disabled. Never open a portal or a wallet in this test.
    runtime = tmp_path / "run"
    runtime.mkdir(mode=0o700)
    env = dict(
        os.environ,
        HOME=str(tmp_path),
        XDG_CONFIG_HOME=str(tmp_path),
        XDG_RUNTIME_DIR=str(runtime),
        QT_QPA_PLATFORM="offscreen",
        DBUS_SESSION_BUS_ADDRESS="unix:path=/missing",
    )
    # The /proc alias keeps AF_UNIX paths below the kernel limit
    # even in a long CI checkout. The process changes to the private fixture.
    script = """
from freefall_desktop import __main__ as shell
shell.Job.start=lambda _:None
shell.QStandardPaths.writableLocation=lambda _:'/proc/self/cwd'
raise SystemExit(shell.main())
"""
    env["PYTHONPATH"] = os.pathsep.join(os.path.abspath(p) for p in sys.path if p)
    argv = [sys.executable, "-c", script]
    first = subprocess.Popen(argv, cwd=tmp_path, env=env)
    try:
        for _ in range(300):
            if (tmp_path / "ai.freefall.app").is_socket() or first.poll() is not None:
                break
            time.sleep(0.1)
        assert first.poll() is None
        assert (tmp_path / "ai.freefall.app").is_socket()
        subprocess.run(argv, cwd=tmp_path, env=env, check=True, timeout=30)
        assert first.poll() is None
    finally:
        first.terminate()
        first.wait(10)


def test_portal_bindings_survive_refresh(panel):
    view, _ = panel
    view.receive(dict(type="shortcuts", talk="Meta+T", open="Meta+O", stop="Meta+S"))
    view.receive(dict(type="ready"))
    assert "Meta+T" in view.hint.text()
    assert "Meta+O" in view.shortcut.text() and "Meta+S" in view.shortcut.text()
    view.receive(dict(type="shortcut_error", message="Talk is unavailable"))
    assert "unavailable" in view.shortcut.text()


def test_drive_stop_remains_visible_while_connected(panel):
    view, _ = panel
    view.p.select("ollama")
    view.p.set("drive_consent", True)
    view.p.set("mode", "drive")
    view.receive(dict(type="ready"))
    view.receive(dict(type="microphone", on=True, live=False))
    assert view.activity.isVisible()
    assert view.activity.windowFlags() & Qt.WindowDoesNotAcceptFocus
    view.receive(dict(type="reconnecting", message="Lost connection"))
    assert not view.activity.isVisible()


@pytest.mark.skipif(not os.environ.get("FREEFALL_TEST_CLIENT"), reason="requires a desktop worker build")
@pytest.mark.parametrize("mode", ["dry-run", "drive"])
def test_resident_session(tmp_path, monkeypatch, mode):
    """Use the real JSONL boundary, a loopback brain and synthetic devices only."""
    import asyncio
    from unittest.mock import patch

    from websockets.asyncio.server import serve
    from brain_host import as_brain_host
    from pathlib import Path
    from ws_test_server import socket_dir
    from freefall import mcp
    from freefall.server import _start_unix_control

    from freefall.config import Config
    from freefall.providers.fake import FakeProvider
    from freefall.server import Hub

    as_brain_host(monkeypatch, "linux")
    token = "fixture-owner-token-00000000000000"

    class SyntheticRuntime(Runtime):
        def process(self, owner):
            proc = super().process({"FREEFALL_OWNER_TOKEN": token, "FREEFALL_OWNER_BRAIN": self.url})
            start = proc.start
            proc.start = lambda program, args: start(program, [*args, "--fake"])
            return proc

    app = QApplication.instance() or QApplication([])
    p = Preferences(QSettings(str(tmp_path / "prefs.ini"), QSettings.IniFormat))
    p.set("auto", False)
    if mode == "drive":
        p.select("ollama")
        p.set("drive_consent", True)
        p.set("mode", mode)
    runtime = SyntheticRuntime(app, p, client=os.environ["FREEFALL_TEST_CLIENT"])
    view = Panel(p, runtime, lambda: None, lambda: None, lambda: None)

    async def until(predicate):
        async with asyncio.timeout(15):
            while not predicate():
                app.processEvents()
                assert view.status.text() != "Not reachable", view.message.text()
                await asyncio.sleep(0.01)

    async def exercise():
        # Use the patched planner for Drive. The built-in demo is Dry-run only.
        provider = "ollama" if mode == "drive" else "fake"
        hub = Hub(Config(provider=provider, decider="fake", stt="fake:fixture", grounder=""), owner_token=token)
        async with serve(hub.websocket, "127.0.0.1", 0) as server:
            p.set("brain", f"ws://127.0.0.1:{server.sockets[0].getsockname()[1]}/v1/session")
            if mode == "drive":
                view.present()  # Already visible before the worker connects.
            runtime.launch()
            try:
                await until(lambda: view.consent)
                view.consent.accept()
                await until(lambda: view.connected)
                assert "started separately" not in view.message.text()
                assert str(runtime.port) in view.message.text()
                assert "MCP" in p.consent_summary()
                if mode == "drive":
                    session = next(iter(hub.sessions))
                    await until(lambda: session.frames_held)
                    events = []
                    runtime.event.connect(events.append)
                    view.ask.setText("scroll down")
                    QTest.keyClick(view.ask, Qt.Key_Return)
                    await until(lambda: view.tasks and not view.current)
                    assert [e["ok"] for e in events if e["type"] == "step_result"] == [True]
                    assert not session.frame_hold()
                    view.present()
                    await until(view.isVisible)
                    view.ask.setText("Compose a short reply")
                    QTest.keyClick(view.ask, Qt.Key_Return)
                    await until(lambda: view.final_answer and not view.current)
                    view.present()
                    await until(view.isVisible)
                    view.insert_button.click()
                    await until(lambda: view.activity.pill)
                    view.activity.cancel()
                    await until(lambda: "Could not insert" in view.copy_note.text())
                    assert view.final_answer == "A first reply" and not view.insert_button.isEnabled()
                    view.stop()
                    return
                with socket_dir() as directory:
                    path = Path(directory) / "control.sock"
                    monkeypatch.setattr(mcp, "socket_path", lambda port: path if port == runtime.port else None)
                    async with await _start_unix_control(hub, path):
                        bridge = mcp.Bridge(port=runtime.port)
                        observed = await bridge.call("observe")
                        assert observed["mode"] == "dry-run"
                        action = asyncio.create_task(
                            bridge.call("act", lines=["press tab"], observation=observed["observation"])
                        )
                        await until(action.done)
                        assert "simulated" in action.result()[0]
                        assert bridge.local is None
                view.present()
                view.ask.setText("fixture request")
                QTest.keyClick(view.ask, Qt.Key_Return)
                view.hide()
                await until(lambda: "fixture request" in view.recent.text())
                view.present()
                view.mic.click()
                await until(lambda: view.status.text() == "Listening")
                await until(lambda: next(iter(hub.sessions)).audio)
                view.mic.click()
                await until(lambda: len(view.tasks) == 2 and not view.current)
                assert len(hub.sessions) == 1
                assert all(t["state"] == "done" for t in view.tasks.values())
                # The resting Listening label can map to Ready or Done.
                # Check the actual event to catch a late insertion error.
                rested = asyncio.Event()
                runtime.event.connect(
                    lambda e: (
                        rested.set()
                        if e.get("type") == "computer.label.updated" and e.get("data", {}).get("label") == "Listening"
                        else None
                    )
                )
                view.show_answer("Fixture answer")
                view.insert_button.click()
                await until(lambda: view.copy_note.text() == "Dry run")
                await until(rested.is_set)
                assert view.copy_note.text() == "Dry run" and not view.insert_button.isEnabled()
                view.stop()
            finally:
                runtime.shutdown()
                view.close()
                view.activity.hide()
                view.deleteLater()
                app.processEvents()

    script = 'say "A first reply"\ndone "finished"\n' if mode == "drive" else 'done "finished"\n'
    with patch("freefall.server.session.get_provider", return_value=FakeProvider(script=script)):
        asyncio.run(exercise())


def test_superseded_consent_cannot_approve_new_recipient(panel):
    view, sent = panel
    view.receive(dict(type="consent", message="First", id="one"))
    first = view.consent
    view.receive(dict(type="consent", message="Replacement", id="two"))
    first.accept()
    assert not any(event["allow"] for event in sent)
    view.consent.accept()
    assert sent[-1] == dict(type="consent", id="two", allow=True)
    view.receive(dict(type="consent", message="Different worker", id="three"))
    view.runtime.generation += 1
    view.consent.accept()
    assert sent[-1]["id"] == "two"


def test_capture_hold_preserves_draft_and_disables_requests(panel):
    view, sent = panel
    view.receive(dict(type="ready"))
    view.receive(dict(type="say", data=dict(text="answer")))
    view.ask.setText("my request")
    view.receive(dict(type="capture_hold", message="Paused for privacy"))
    view.submit()
    view.mic.click()
    view.live.click()
    assert not sent and not view.insert_button.isEnabled()
    assert view.ask.text() == "my request" and not view.mic.isChecked() and not view.live.isChecked()
    view.receive(dict(type="capture_hold", message=None))
    assert view.insert_button.isEnabled() and view.mic.isEnabled() and view.live.isEnabled()
    view.submit()
    assert sent == [dict(type="text", text="my request")]


def test_multiple_retries_keep_new_request_once(panel):
    view, sent = panel
    view.receive(dict(type="ready"))
    view.receive(dict(type="reconnecting", message="First retry"))
    view.ask.setText("new request")
    view.submit()
    view.receive(dict(type="reconnecting", message="Second retry"))
    view.receive(dict(type="ready"))
    view.receive(dict(type="reconnected"))
    assert sent == [dict(type="text", text="new request")]


def test_stop_ack_and_final_task_update_share_history(panel):
    view, _ = panel

    def update(state):
        view.receive(dict(type="task.updated", data=dict(task_id=1, title="one", state=state)))

    view.receive(dict(type="ready"))
    update("active")
    view.stop()
    update("active")
    view.receive(dict(type="cancelled"))
    assert view.current is None and view.status.text() == "Ready"
    update("stopped")
    assert len(view.tasks) == 1
    view.receive(dict(type="reconnecting"))
    view.receive(dict(type="ready"))
    update("active")
    assert len(view.tasks) == 2


def test_unbound_talk_does_not_erase_other_bindings(panel):
    view, _ = panel
    view.receive(dict(type="shortcuts", talk="", open="Meta+O", stop="Meta+S"))
    view.receive(dict(type="shortcut_error", message="Talk is unavailable"))
    assert "Hold" not in view.hint.text()
    assert "Meta+O" in view.shortcut.text() and "Meta+S" in view.shortcut.text()
    view.p.select("ollama")
    view.refresh()
    assert "Private" in view.note.text()


def test_missing_disclosure_id_cannot_authorize(panel):
    view, sent = panel
    view.receive(dict(type="consent", message="Unknown"))
    assert not view.consent and sent == [dict(type="stop")]
    assert "disclosure" in view.message.text()


def test_companion_tracks_session_and_hiding_keeps_stop(panel):
    view, sent = panel
    view.receive(dict(type="ready"))
    buddy = view.activity.buddy
    for status in ("Ready", "Listening", "Thinking", "Working", "Paused", "Error", "Done"):
        if status == "Listening":
            view.receive(dict(type="microphone", on=True))
        view.receive(dict(type="computer.label.updated", label=status))
        assert buddy.isVisible() and status in buddy.accessibleName()
        assert buddy.focusPolicy() == Qt.NoFocus and buddy.testAttribute(Qt.WA_TransparentForMouseEvents)
    view.p.set("companion", False)
    view.refresh()
    assert buddy.isHidden() and view.activity.basic.isVisible()
    view.receive(dict(type="cancelled"))
    assert not view.activity.isVisible()
    view.p.set("companion", True)
    view.refresh()
    view.receive(dict(type="reconnecting"))
    assert not buddy.isVisible()
    assert not sent


def test_guide_text_stays_through_done_and_clears_on_stop_hold_disconnect(panel):
    view, sent = panel
    view.p.set("mode", "guide")
    view.p.set("companion", False)
    view.receive(dict(type="ready"))
    view.receive(dict(type="say", text="Select Search"))
    assert view.insert_button.isHidden()
    view.insert()
    assert not sent
    for end in (
        dict(type="visual_clear"),
        dict(type="cancelled"),
        dict(type="capture_hold", message="Paused"),
        dict(type="reconnecting"),
    ):
        view.receive(dict(type="capture_hold", message=""))
        view.receive(dict(type="guide", direction="Look for Search near the top left."))
        view.receive(dict(type="computer.label.updated", label="Done"))
        assert view.direction.text().startswith("Look for Search") and not view.direction.isHidden()
        view.receive(end)
        assert view.direction.isHidden() and not view.direction.text()


@pytest.mark.parametrize("mode,kind", [("guide", "guide"), ("drive", "companion")])
def test_stop_discards_buffered_guide_and_companion_until_last_ack(panel, mode, kind):
    view, _ = panel
    view.p.select("ollama")
    view.p.set("drive_consent", True)
    view.p.set("mode", mode)
    view.receive(dict(type="ready"))
    painted = []
    view.layers.guide = view.layers.target = painted.append
    mark = dict(type=kind, direction="Look for File", region=[0, 0, 800, 600])
    view.stop()
    view.stop()
    for _ in range(2):
        view.receive(mark)
        assert not painted and view.direction.isHidden() and not view.direction.text()
        view.receive(dict(type="cancelled"))
    view.receive(mark)
    assert painted == ([dict(mark, id=":1")] if mode == "guide" else [mark])
    assert view.direction.isHidden() == (mode == "drive")


def test_resting_label_does_not_interrupt_guide_completion_or_error(panel):
    view, sent = panel
    view.p.set("mode", "guide")
    view.receive(dict(type="ready"))
    task = dict(type="task.updated", task_id=4, title="Guide")
    view.receive(dict(task, state="active"))
    view.receive(dict(type="guide", direction="Look for File"))
    view.receive(dict(type="guide", direction="Look for Save"))
    view.receive(dict(task, state="done"))
    view.receive(dict(type="computer.label.updated", label="Listening"))
    assert view.activity.buddy.status == "Done"
    assert view.direction.text() == "Look for File\nLook for Save"
    view.receive(dict(type="microphone", on=True, live=True))
    assert view.activity.buddy.status == "Listening" and not view.direction.text()
    view.receive(dict(type="microphone", on=False, live=True))
    assert view.activity.buddy.status == "Ready"
    view.receive(dict(task, state="active"))
    view.receive(dict(type="error", message="Stopped"))
    view.receive(dict(task, state="done"))
    view.receive(dict(type="computer.label.updated", label="Listening"))
    assert view.activity.buddy.status == "Error"


def test_reply_speech_is_opt_in_final_once_and_interruptible(panel, monkeypatch, tmp_path):
    from freefall_desktop import speech

    view, _ = panel
    player = view.runtime.speech
    script = tmp_path / "reader"
    log = tmp_path / "spoken"
    script.write_text(f'#!/bin/sh\ncat >>"{log}"\nexec sleep 20\n')
    script.chmod(0o700)
    monkeypatch.setattr(speech, "ESPEAK", str(script))
    monkeypatch.setattr(speech, "secret", lambda *_: pytest.fail("unexpected key lookup"))
    view.receive(dict(type="ready"))
    answer = dict(type="say", id="first", data=dict(text="--voices 'hello'"))
    view.receive(answer)
    assert not player.busy and view.text.text() == "--voices 'hello'"
    view.p.set("speak", True)
    view.receive(dict(type="say.partial", data=dict(text="draft")))
    assert not player.busy
    view.receive(dict(answer, id="second"))
    view.receive(dict(answer, id="second"))
    for _ in range(100):
        QTest.qWait(10)
        if log.exists() and log.read_text():
            break
    assert log.read_text() == "--voices 'hello'"
    assert player.busy
    view.ask.setText("next")
    view.submit()
    assert not player.busy
    view.receive(dict(answer, id="third"))
    view.receive(dict(type="microphone", on=True))
    assert not player.busy
    view.receive(dict(answer, id="fourth"))
    assert not player.busy
    view.receive(dict(type="microphone", on=False))
    view.receive(dict(answer, id="fifth"))
    view.stop()
    assert not player.busy
    view.receive(dict(answer, id="sixth"))
    view.receive(dict(type="reconnecting"))
    assert not player.busy


def test_hosted_output_stops_before_key_arrives_and_never_replays(panel, monkeypatch):
    from freefall_desktop import speech

    view, _ = panel
    player = view.runtime.speech
    view.receive(dict(type="ready"))
    callbacks = []
    monkeypatch.setattr(speech.Job, "start", lambda job: callbacks.append(job.result.emit))
    sent = []
    monkeypatch.setattr(speech.QNetworkAccessManager, "post", lambda *args: sent.append(args))
    view.p.set("speak", True)
    view.p.set("voice_engine", "openai")
    view.receive(dict(type="say", id="a", data=dict(text="never send")))
    view.talk()
    callbacks[0]("fake-key")
    QApplication.processEvents()
    assert not sent and not player.busy


def test_missing_speaker_preserves_written_answer(panel, monkeypatch, tmp_path):
    from freefall_desktop import speech

    view, _ = panel
    monkeypatch.setattr(speech, "ESPEAK", str(tmp_path / "absent"))
    view.receive(dict(type="ready"))
    view.p.set("speak", True)
    view.receive(dict(type="say", id="missing", data=dict(text="Written")))
    for _ in range(100):
        QTest.qWait(10)
        if view.copy_note.text():
            break
    assert "Speech unavailable" in view.copy_note.text()
    assert view.text.text() == "Written"


@pytest.mark.parametrize("condition", ["stop", "missing_player", "timeout", "partial_timeout"])
def test_hosted_voice_stream_is_private_and_interruptible(panel, monkeypatch, tmp_path, condition):
    import json
    from PySide6.QtCore import QObject, Signal
    from PySide6.QtNetwork import QNetworkRequest
    from freefall_desktop import speech

    class Stream(QObject):
        readyRead = Signal()
        finished = Signal()
        aborted = False

        def attribute(self, attr):
            return 200

        def error(self):
            return speech.QNetworkReply.TimeoutError

        def readAll(self):
            return bytes(4800)

        def abort(self):
            self.aborted = True
            self.finished.emit()

    view, _ = panel
    view.receive(dict(type="ready"))
    player = view.runtime.speech
    script = tmp_path / "sink"
    output = tmp_path / "pcm"
    script.write_text(f'#!/bin/sh\nexec cat >"{output}"\n')
    script.chmod(0o700)
    monkeypatch.setattr(speech, "PACAT", str(script))
    monkeypatch.setattr(speech, "secret", lambda account: "synthetic")
    requests = []
    stream = Stream()

    def submit(manager, request, body):
        requests.append((request, json.loads(body)))
        return stream

    monkeypatch.setattr(speech.QNetworkAccessManager, "post", submit)
    view.p.set("speak", True)
    view.p.set("voice_engine", "openai")
    view.p.set("voice_name", "coral")
    view.p.set("voice_local", True)
    player.preview()
    for _ in range(200):
        QTest.qWait(10)
        if requests:
            break
    [(request, payload)] = requests
    assert request.url().toString() == "https://api.openai.com/v1/audio/speech"
    assert request.attribute(QNetworkRequest.RedirectPolicyAttribute) == QNetworkRequest.ManualRedirectPolicy
    assert payload == dict(
        model="gpt-4o-mini-tts", voice="coral", response_format="pcm", speed=1, input=speech.TEST_REPLY
    )
    fallbacks = []
    monkeypatch.setattr(player, "local", lambda: fallbacks.append(player.text))
    assert request.transferTimeout() == 20000
    if condition == "timeout":
        stream.finished.emit()
        assert fallbacks == [speech.TEST_REPLY] and not player.busy
        return
    if condition == "missing_player":
        script.unlink()
    stream.readyRead.emit()
    for _ in range(100):
        QTest.qWait(10)
        if fallbacks or (output.exists() and output.stat().st_size):
            break
    if condition == "missing_player":
        assert stream.aborted and fallbacks == [speech.TEST_REPLY]
        return
    assert not fallbacks
    assert output.read_bytes() == bytes(4800)
    if condition == "partial_timeout":
        notices = []
        player.status.connect(notices.append)
        stream.finished.emit()
        for _ in range(100):
            QTest.qWait(10)
            if not player.busy:
                break
        assert not fallbacks and not player.busy
        assert "OpenAI speech interrupted." in notices
        return
    view.stop()
    assert stream.aborted and not player.busy


def test_stop_blocks_late_hosted_replies_until_next_request(panel, monkeypatch):
    from freefall_desktop import speech

    view, _ = panel
    lookups = []
    monkeypatch.setattr(speech.Job, "start", lambda job: lookups.append(job))
    view.p.set("speak", True)
    view.p.set("voice_engine", "openai")
    view.receive(dict(type="ready"))
    view.receive(dict(type="microphone", on=True, live=False))
    view.stop()
    view.receive(dict(type="microphone", on=True, live=False, level=0.3))
    view.receive(dict(type="microphone", on=False))
    view.receive(dict(type="say", id="before", data=dict(text="late")))
    view.receive(dict(type="cancelled"))
    view.receive(dict(type="say", id="after", data=dict(text="later")))
    assert view.text.text() == "later"
    assert not lookups
    view.ask.setText("new request")
    view.submit()
    view.receive(dict(type="say", id="fresh", data=dict(text="new answer")))
    assert len(lookups) == 1


@pytest.mark.parametrize("close_controls", [False, True])
def test_new_request_survives_previous_stop_ack(panel, monkeypatch, close_controls):
    from freefall_desktop import speech

    view, _ = panel
    lookups = []
    monkeypatch.setattr(speech.Job, "start", lambda job: lookups.append(job))
    view.p.set("speak", True)
    view.p.set("voice_engine", "openai")
    view.receive(dict(type="ready"))
    if close_controls:
        view.activity.close()
    else:
        view.stop()
    view.ask.setText("new")
    view.submit()
    view.receive(dict(type="microphone", on=True, live=True))
    view.receive(dict(type="microphone", on=False))
    view.receive(dict(type="say", id="late", data=dict(text="old answer")))
    assert not lookups
    view.receive(dict(type="cancelled"))
    view.receive(dict(type="say", id="new", data=dict(text="fresh answer")))
    assert len(lookups) == 1


@pytest.mark.parametrize("submit_during_live", [False, True])
def test_live_shutdown_never_forwards_an_inflight_answer(panel, monkeypatch, submit_during_live):
    from freefall_desktop import speech

    view, _ = panel
    requests = []
    monkeypatch.setattr(speech.Job, "start", lambda job: requests.append(job))
    view.p.set("speak", True)
    view.p.set("voice_engine", "openai")
    view.receive(dict(type="ready"))
    view.receive(dict(type="microphone", on=True, live=True))
    view.receive(dict(type="live.state", data=dict(on=True)))
    if submit_during_live:
        view.ask.setText("new")
        view.submit()
    view.live.click()
    view.receive(dict(type="microphone", on=False))
    view.receive(dict(type="live.state", data=dict(on=False)))
    view.receive(dict(type="say", id="late", data=dict(text="Live answer")))
    assert not requests
    view.receive(dict(type="microphone", on=True, live=False))
    view.receive(dict(type="microphone", on=False))
    view.receive(dict(type="say", id="next", data=dict(text="Talk answer")))
    assert len(requests) == 1


def test_stalled_player_releases_next_reply(panel, monkeypatch, tmp_path):
    from freefall_desktop import speech

    view, _ = panel
    script = tmp_path / "speaker"
    log = tmp_path / "received"
    script.write_text(f'#!/bin/sh\ncat >>"{log}"\nexec sleep 60\n')
    script.chmod(0o700)
    monkeypatch.setattr(speech, "ESPEAK", str(script))
    monkeypatch.setattr(speech, "PLAYBACK_MS", 300, raising=False)
    view.p.set("speak", True)
    view.receive(dict(type="ready"))
    for text in ("one", "two"):
        view.receive(dict(type="say", id=text, data=dict(text=text)))
    for _ in range(200):
        QTest.qWait(10)
        if not view.runtime.speech.busy:
            break
    assert not view.runtime.speech.busy
    assert log.read_text() == "onetwo"


@pytest.mark.parametrize("local", [False, True])
def test_live_waits_for_stop_before_starting(panel, local):
    view, sent = panel
    view.receive(dict(type="ready", voice_local=local))
    view.stop()
    view.stop()
    for _ in range(2):
        assert not view.live.isEnabled() and not view.mic.isEnabled()
        view.mic.click()
        view.live.click()
        assert sent[-1] == {"type": "cancel"}
        view.receive(dict(type="cancelled"))
    assert view.mic.isEnabled()
    assert view.live.isEnabled() is not local
    if not local:
        view.live.click()
        assert sent[-1] == {"type": "live", "on": True}
        view.receive(dict(type="microphone", on=True, live=True))
        view.live.click()
        assert sent[-1] == {"type": "live", "on": False}


def test_account_refresh_updates_the_command_box_offer(panel, monkeypatch):
    from freefall_desktop import settings

    view, _ = panel
    dialog = settings.Settings(view.p, view.refresh, lambda: None)
    monkeypatch.setattr(settings.Job, "start", lambda job: job.run())
    states = {"codex": settings.accounts.SIGNED_IN}
    monkeypatch.setattr(settings.accounts, "detect", lambda **kw: states.copy())
    dialog.check_accounts()
    assert view.other.isVisible() and view.offered == "chatgpt"
    states["codex"] = settings.accounts.SIGNED_OUT
    dialog.check_accounts()
    assert not view.other.isVisible()


def test_history_search_details_and_private_log(panel):
    view, _ = panel
    h = view.history
    h.show()
    assert "No tasks yet" in h.detail.toPlainText()
    view.receive(dict(type="task.updated", task_id=1, title="Calendar", state="active"))
    view.receive(dict(type="computer.commands", cmds=[dict(line="click", cmd_id="c")]))
    view.receive(dict(type="step_result", cmd_id="c", ok=False))
    view.receive(dict(type="clock.report", cmd_id="c", inf=400, disp=100))
    view.receive(dict(type="task.updated", task_id=1, title="Calendar", state="stopped", notes=["Private note"]))
    view.receive(dict(type="task.updated", task_id=2, title="Mail", state="done"))
    h.search.setText("  MAIL ")
    assert "Calendar" not in h.detail.toPlainText()
    h.search.setText("cal")
    assert "Private note" in h.detail.toPlainText()
    h.copy.click()
    log = QApplication.clipboard().text()
    assert "Click" in log and "Failed" in log and "0.50 s" in log and "Private" not in log
    h.search.setText("absent")
    assert "No tasks match" in h.detail.toPlainText() and not h.replay.isEnabled()
    h.close()


def test_history_replay_preserves_draft_and_target_across_mode_restart(panel):
    view, sent = panel
    view.p.set("private", True)
    view.p.set("app", "kate")
    view.p.set("provider", "ollama")
    view.receive(dict(type="ready"))
    view.receive(dict(type="task.updated", task_id=1, title="Open Calendar", state="done"))
    view.receive(dict(type="computer.label.updated", label="Listening"))
    view.ask.setText("Compare reports")
    view.changed = lambda: view.receive(dict(type="stopped"))
    view.history.replay.click()
    assert not sent and view.p.mode == "dry-run"
    view.receive(dict(type="ready"))
    assert sent == [dict(type="replay", text="Open Calendar")]
    assert view.ask.text() == "Compare reports" and view.p.start()["private"] == "kate"
    view.receive(dict(type="task.updated", task_id=2, title="type hidden", state="done", notes=["hidden"]))
    view.history.search.setText("type")
    assert not view.history.replay.isEnabled()
    assert "hidden" not in (view.p.directory / "history.json").read_text()


def test_history_retains_unfinished_and_restarts_with_private_records(panel):
    view, _ = panel
    for i in range(203):
        view.task(dict(task_id=i, title=f"Task {i}", state="queued" if i == 0 else "done"))
    assert len(view.tasks) == 201 and (0, "0") in view.tasks
    other = Panel(view.p, view.runtime, lambda: None, lambda: None, lambda: None)
    assert len(other.tasks) == 200
    assert "Task 202" in other.recent.text()
    assert (view.p.directory / "history.json").stat().st_mode & 0o777 == 0o600
    other.deleteLater()


def test_history_single_note_and_typing_aliases(panel):
    view, _ = panel
    view.task(dict(task_id="a", title="Sign in", state="active", notes="One note"))
    view.task(dict(task_id="a", title="Sign in", state="done", notes=None))
    assert "One note" in view.history.detail.toPlainText()
    view.task(dict(task_id="b", title='write "example"', state="done"))
    assert "example" not in view.archive.read_text()


def test_memory_live_settings_and_clear(panel):
    from freefall_desktop.settings import Settings

    view, sent = panel
    prefs = view.p
    settings = Settings(prefs, lambda: None, lambda: None)
    settings.open_page("Memory")
    view.receive(dict(type="ready"))
    for i, (origin, state) in enumerate([("model", "active"), ("user", "queued"), ("user", "done"), (None, "active")]):
        view.task(dict(task_id=i, title="Always forget", state=state, origin=origin))
    assert not sent
    event = dict(task_id=4, title="I prefer Kate", state="active", origin="user")
    view.task(event)
    view.task(event)
    assert len(sent) == 1 and "I prefer Kate" in sent[0]["text"]
    assert "I prefer Kate" in settings.memory_list.toPlainText()
    settings.remember.click()
    assert sent[-1] == dict(type="memory", text="")
    view.task(dict(event, task_id=5, title="Not remembered"))
    settings.remember.click()
    assert "Not remembered" not in sent[-1]["text"]
    settings.clear_memory.click()
    assert sent[-1] == dict(type="memory", text="") and not prefs.memory.path.exists()
    view.task(event)
    assert not prefs.memory.context
    settings.close()


def test_history_layout_uses_height_and_stacks_at_narrow_width(panel):
    h = panel[0].history
    h.show()
    for width, orientation in ((780, Qt.Horizontal), (480, Qt.Vertical)):
        h.resize(width, 520)
        QApplication.processEvents()
        assert h.split.orientation() == orientation
        assert h.split.height() > h.height() / 2
    h.close()


def test_history_keeps_non_typing_request_and_note(panel):
    view, _ = panel
    view.task(dict(task_id="t", title="Sort files by type", state="done", notes=["Sorted files"]))
    view.history.search.setText("files")
    assert "Sorted files" in view.history.detail.toPlainText()
    assert view.history.replay.isEnabled()


def test_replay_interrupts_speech_and_resumes_after_stop(panel, monkeypatch):
    from freefall_desktop import speech

    view, sent = panel
    view.p.set("mode", "dry-run")
    view.p.set("speak", True)
    view.p.set("voice_engine", "openai")
    monkeypatch.setattr(speech.Job, "start", lambda job: None)
    view.receive(dict(type="ready"))
    player = view.runtime.speech
    player.preview()
    assert player.busy
    view.replay({"title": "Open Calendar"})
    assert sent[-1] == {"type": "replay", "text": "Open Calendar"}
    assert not player.busy
    view.stop()
    view.replay({"title": "Replay"})
    view.receive(dict(type="cancelled"))
    view.receive(dict(type="say", id="new", data=dict(text="Fresh answer")))
    assert player.busy


@pytest.mark.parametrize("interruption", [None, "hold", "stop", "replace", "reopen"])
def test_final_answer_is_exact_to_copy_and_single_use_to_insert(panel, interruption):
    view, sent = panel
    view.receive(dict(type="ready"))
    clipboard = QApplication.clipboard()
    clipboard.setText("untouched")
    view.receive(dict(type="say.partial", data=dict(text="draft")))
    view.copy()
    view.insert()
    assert clipboard.text() == "untouched" and not sent and view.isVisible()
    answer = "  A\nB\u2066  "
    view.receive(dict(type="say", data=dict(text=answer)))
    view.copy()
    assert clipboard.text() == answer.strip() and view.copy_note.text() == "Copied"
    view.insert()
    view.insert()
    if interruption == "hold":
        view.receive(dict(type="capture_hold", message="Privacy"))
        view.receive(dict(type="capture_hold", message=None))
    elif interruption == "stop":
        view.stop()
    elif interruption == "replace":
        view.receive(dict(type="say", data=dict(text="Other")))
    elif interruption == "reopen":
        view.present()
    QTest.qWait(425)
    assert [item for item in sent if item["type"] == "insert"] == (
        [] if interruption else [dict(type="insert", text="A B")]
    )
    assert clipboard.text() == answer.strip()
    clipboard.clear()


def test_private_guide_returns_focus_before_sharing_and_on_submit(panel):
    view, sent = panel
    view.p.select("ollama")
    view.p.set("private", True)
    view.p.set("app", "Editor")
    view.p.set("mode", "guide")
    view.receive(dict(type="consent", message="Recipients", id="one"))
    view.consent.accept()
    assert not view.isVisible()
    assert sent.pop() == dict(type="consent", id="one", allow=True)
    view.receive(dict(type="ready"))
    view.present()
    assert sent.pop() == dict(type="prepare")
    view.receive(dict(type="open"))
    view.ask.setText("Where is Save?")
    view.submit()
    assert not view.isVisible()
    assert sent == [dict(type="panel_hidden"), dict(type="text", text="Where is Save?")]


def test_drive_prepares_before_focus_and_refuses_after_sharing_loss(panel):
    view, sent = panel
    view.p.select("ollama")
    view.p.set("drive_consent", True)
    view.p.set("mode", "drive")
    view.receive(dict(type="ready"))
    assert sent.pop() == dict(type="panel_visible")
    view.hide()
    assert sent.pop() == dict(type="panel_hidden")
    view.present()
    assert not view.isVisible() and sent == [dict(type="prepare")]
    view.receive(dict(type="open"))
    assert view.isVisible()
    view.receive(dict(type="say", data=dict(text="Ready")))
    view.receive(dict(type="capture_hold", message="Private field"))
    view.receive(dict(type="capture_hold", message=None))
    view.insert()
    assert not view.insert_button.isEnabled()
    assert sent == [dict(type="prepare")]


def test_insert_refusal_keeps_the_answer_available_for_copy(panel):
    view, _ = panel
    view.receive(dict(type="ready"))
    view.show_answer("Original answer")
    view.insert()
    QTest.qWait(425)
    view.receive(dict(type="error", data=dict(code="agent_acting", message="Another agent is acting")))
    assert view.message.text() == "Another agent is acting"
    view.receive(dict(type="error", data=dict(code="insert", message="Insert did not run")))
    assert "Copy" in view.copy_note.text()
    view.copy()
    assert QApplication.clipboard().text() == "Original answer"
    QApplication.clipboard().clear()


def test_reopen_cancels_even_before_the_worker_can_prepare(panel):
    view, sent = panel
    view.p.select("ollama")
    view.p.set("drive_consent", True)
    view.p.set("mode", "drive")
    view.receive(dict(type="ready"))
    view.show_answer("First")
    view.insert()
    view.present()
    QTest.qWait(425)
    assert sent == [dict(type="panel_visible"), dict(type="panel_hidden"), dict(type="prepare")]


def test_live_meter_keeps_the_answer_until_the_next_task(panel):
    view, sent = panel
    view.receive(dict(type="ready"))
    sample = dict(type="microphone", on=True, live=True, level=0.1)
    view.receive(sample)
    view.show_answer("First")
    view.receive(sample)
    assert view.final_answer == "First"
    for task, state in [(1, "active"), (2, "queued")]:
        view.task(dict(task_id=task, state=state, title="Request"))
    view.show_answer("Answer for one")
    view.insert()
    for task, state in [(1, "done"), (2, "active"), (2, "done")]:
        view.task(dict(task_id=task, state=state, title="Request"))
    view.insert()
    assert view.final_answer is None and not sent


@pytest.mark.parametrize("result", [dict(type="inserted", ok=True), dict(type="error", data=dict(code="insert"))])
def test_old_receipt_cannot_label_a_new_answer(panel, result):
    view, sent = panel
    view.receive(dict(type="ready"))
    view.show_answer("First")
    view.insert()
    QTest.qWait(425)
    assert sent[-1]["type"] == "insert"
    view.show_answer("Second")
    assert not view.insert_button.isEnabled()
    view.receive(result)
    assert view.copy_note.text() == "" and view.insert_button.isEnabled()


def test_drive_status_updates_keep_the_controls_geometry_stable(panel):
    view, _ = panel
    view.p.select("ollama")
    view.p.set("drive_consent", True)
    view.p.set("mode", "drive")
    view.receive(dict(type="ready"))
    sizes = set()
    for status in ("Working", "Done", "Listening", "Ready", "Thinking", "Waiting", "Paused", "Error"):
        view.receive(dict(type="computer.label.updated", data=dict(label=status)))
        QTest.qWait(10)
        sizes.add((view.activity.width(), view.activity.height()))
    assert len(sizes) == 1


@pytest.mark.parametrize("source", ["talk", "shortcut", "live"])
def test_voice_request_returns_focus_before_drive_resumes(panel, source):
    view, sent = panel
    view.p.select("ollama")
    view.p.set("drive_consent", True)
    view.p.set("mode", "drive")
    view.receive(dict(type="ready"))
    if source == "live":
        view.receive(dict(type="live.state", data=dict(on=True)))
    else:
        view.receive(dict(type="microphone", on=True, live=False))
        assert view.isVisible()
        if source == "talk":
            view.mic.click()
        else:
            view.receive(dict(type="microphone", on=False))
    assert not view.isVisible()
    assert sent[:2] == [dict(type="panel_visible"), dict(type="panel_hidden")]
    if source == "talk":
        assert sent[2] == dict(type="ptt", down=False)


@pytest.mark.parametrize("interrupt", [None, "hold", "stop"])
def test_background_insert_needs_a_verified_final_answer(panel, interrupt):
    view, sent = panel
    view.p.select("ollama")
    view.p.set("mode", "background")
    view.receive(dict(type="ready"))
    view.receive(dict(type="say", data=dict(text="No field")))
    assert view.insert_button.isHidden() and not view.copy_button.isHidden()
    view.receive(dict(type="say.partial", data=dict(text="Pending", can_insert=True)))
    assert view.insert_button.isHidden()
    view.receive(dict(type="say", data=dict(text="Reply", can_insert=True)))
    assert not view.insert_button.isHidden() and view.insert_button.isEnabled()
    QApplication.clipboard().setText("unrelated")
    view.insert()
    view.insert()
    if interrupt == "hold":
        view.receive(dict(type="capture_hold", message="Lost sharing"))
        view.receive(dict(type="capture_hold", message=None))
    elif interrupt == "stop":
        view.stop()
    QTest.qWait(425)
    assert [e for e in sent if e["type"] == "insert"] == ([] if interrupt else [dict(type="insert", text="Reply")])
    assert QApplication.clipboard().text() == "unrelated"
    if interrupt == "hold":
        assert view.insert_button.isHidden()


def test_remote_voice_is_local_to_the_server(panel):
    view, _ = panel
    view.p.set("auto", False)
    view.p.set("brain", "wss://brain.example.org/v1/session")
    view.receive(dict(type="ready", voice_local=True, missing_key_env="OPENAI_API_KEY"))
    assert "remote brain" in view.message.text()
    assert "this computer" not in view.message.text()
    assert "Settings > Models" not in view.message.text()
    assert view.mic.isEnabled() and not view.live.isEnabled()
    view.p.set("voice_local", True)
    view.refresh()
    assert not view.mic.isEnabled()


def test_guide_dismiss_and_escape_keep_stop_available(panel):
    view, sent = panel
    view.p.set("mode", "guide")
    view.receive(dict(type="ready"))
    for name in ["First", "Second"]:
        view.receive(dict(type="guide", id=name, direction=name))
    view.activity.marks.menu().actions()[0].trigger()
    assert view.direction.text() == "Second"
    assert sent.pop() == dict(type="drawing", event="dismissed", ids=["First"])
    QTest.keyClick(view, Qt.Key_Escape)
    assert not view.direction.text() and not view.activity.marks.isEnabled()
    assert sent == [dict(type="drawing", event="cleared", ids=[])]


def test_expired_frame_retires_only_its_own_layer_and_keeps_full_answer(panel):
    view, _ = panel
    view.p.set("mode", "guide")
    view.receive(dict(type="ready"))
    if not os.getenv("FREEFALL_TEST_LAYER"):
        pytest.skip("requires LayerShellQt")
    full = "First\n" + "another line\n" * 20
    mark = dict(
        type="guide",
        shape="answer",
        direction=full,
        label=full,
        coords=[120, 120],
        region=view.screen().geometry().getRect(),
        avoid=[],
        id="one",
    )
    view.receive(dict(mark, frame=1))
    view.receive(dict(mark, frame=2))
    view.receive(dict(type="guide_expire", frame=1))
    assert len(view.layers.windows) == 1
    view.receive(dict(type="guide_expire", frame=2))
    assert not view.layers.windows and view.direction.text() == full
    view.stop()
    assert not view.direction.text()
