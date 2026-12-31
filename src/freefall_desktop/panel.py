"""Tray command box. The Rust session alone owns input and capture."""

from math import exp
from time import time
from PySide6.QtCore import QMimeData, Qt, QTimer
from PySide6.QtWidgets import (
    QApplication,
    QWidget,
    QVBoxLayout,
    QLineEdit,
    QMenu,
    QPushButton,
    QCheckBox,
    QGroupBox,
    QProgressBar,
    QScrollArea,
    QDialog,
    QDialogButtonBox,
)
from freefall import accounts, __version__
from freefall.redact import redact
from freefall.commands import MAX_TYPE_CHARS
from freefall.server.session import insert_text
from .visuals import Buddy, Layers
from . import storage
from .memory import sensitive_request
from .history import History, ACTIONS, CLOCKS, saved_task, restored
from .config import MODES, KEYS, PROVIDERS
from .settings import label, row, button, modes, display

try:
    from freefall.desktop.controls import ConfirmPill, StopButton
except ModuleNotFoundError as exc:
    if exc.name not in ("freefall.desktop", "freefall.desktop.controls"):
        raise
    ConfirmPill = StopButton = None


STATUSES = ("Thinking", "Working", "Waiting", "Paused", "Done", "Error", "Ready", "Listening")


class Activity(QWidget):
    def __init__(self, stop, send):
        super().__init__(None, Qt.Tool | Qt.WindowStaysOnTopHint)
        self.setWindowTitle("Freefall Controls")
        self.setWindowFlag(Qt.WindowDoesNotAcceptFocus)
        self.setAttribute(Qt.WA_ShowWithoutActivating)
        self.request = None
        self.stop = stop
        self.send = send
        self.pill = None
        self.layout_box = QVBoxLayout(self)
        self.status = label()
        self.buddy = Buddy()
        self.marks = QPushButton("Dismiss")
        self.marks.setMenu(QMenu(self.marks))
        self.marks.setToolTip("Dismiss one Guide drawing. Esc clears all.")
        self.marks.setEnabled(False)
        self.marks.hide()
        self.basic = row(
            self.buddy,
            self.status,
            self.marks,
            StopButton(stop) if StopButton else button("Stop", stop, "process-stop"),
        )
        self.layout_box.addWidget(self.basic)

    def cancel(self):
        if self.pill:
            self.pill.cancel()
            self.clear()

    def clear(self):
        if self.pill:
            self.pill.hide()
            self.pill.deleteLater()
            self.pill = None
        self.request = None
        self.basic.show()
        self.adjustSize()

    def confirm(self, event, limit):
        self.cancel()
        identity = event["id"]

        def reply(request, allow):
            if self.pill is pill and request == identity:
                self.send("confirm", id=identity, allow=allow)
                self.clear()

        if ConfirmPill is None:
            self.send("confirm", id=identity, allow=False)
            return
        pill = ConfirmPill(identity, event["message"], event["countdown_s"], reply, limit=limit)
        self.pill = pill
        self.request = identity
        self.basic.hide()
        self.layout_box.addWidget(pill)
        self.show()
        self.raise_()
        self.adjustSize()

    def change(self, status, drive, companion):
        self.buddy.change(status)
        self.buddy.setVisible(companion)
        # A resize changes KWin's scene and invalidates the field being
        # verified. Reserve room for routine labels in the current font.
        metrics = self.status.fontMetrics()
        self.status.setMinimumWidth(max(map(metrics.horizontalAdvance, STATUSES)) + 2)
        self.status.setText(status)
        self.setVisible(
            drive
            or companion
            or not self.marks.isHidden()
            or self.pill is not None
            or status in ("Thinking", "Working", "Waiting", "Paused", "Done", "Error")
        )
        self.adjustSize()

    def closeEvent(self, event):
        self.stop()
        super().closeEvent(event)


class Panel(QWidget):
    def __init__(self, p, runtime, settings, changed, retry):
        super().__init__(None, Qt.Tool | Qt.WindowStaysOnTopHint)
        self.setWindowTitle("Freefall")
        self.setAccessibleName("Freefall command box")
        self.p, self.runtime, self.settings, self.changed, self.retry = p, runtime, settings, changed, retry
        self.layers = Layers(self)
        runtime.guide_supported = self.layers.supported
        self.directions = {}
        self.mark_serial = 0
        self.sources = {}
        self.activity = Activity(self.stop, runtime.send)
        self.connected = False
        self.local_voice = False
        self.speech_stopped = False
        self.pending_stops = 0
        self.text_after_stop = False
        self.last_status = 0
        self.held = False
        self.pending = []
        self.tasks = {}
        self.session = 0
        self.final_answer = None
        self.background_destination = False
        self.answer_revision = 0
        self.inserting = None
        self.insert_used = False
        self.connection = 0
        self.reconnecting = False
        self.current = None
        self.consent = None
        self.queued_replay = None
        self.history = History(self.replay)
        self.archive = p.directory / "history.json"
        try:
            self.tasks = restored(storage.read(self.archive, []))
        except (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError, RecursionError):
            self.archive = None
            self.history.notice.setText("Could not load History. New tasks will stay in this session.")
        layout = QVBoxLayout(self)
        layout.setContentsMargins(14, 12, 14, 9)
        self.status = label("Not connected")
        gear = button("", settings, "configure")
        gear.setAccessibleName("Settings")
        if gear.icon().isNull():
            gear.setText("Settings")
        layout.addWidget(row(label("Freefall"), None, self.status, gear))
        self.message = label()
        self.retry_button = button("Retry", retry)
        self.retry_button.hide()
        layout.addWidget(row(self.message, self.retry_button))
        self.offer = label()
        self.choose = button("Pick a real model", self.accept_offer)
        self.other = button("Other models", lambda: settings("Models"))
        layout.addWidget(self.offer)
        layout.addWidget(row(self.choose, self.other, None))
        self.ask = QLineEdit(placeholderText="Ask Freefall to do something")
        self.ask.setAccessibleName(self.ask.placeholderText())
        self.ask.returnPressed.connect(self.submit)
        self.mic = button("", self.talk, "audio-input-microphone")
        self.mic.setCheckable(True)
        self.mic.setAccessibleName("Talk")
        if self.mic.icon().isNull():
            self.mic.setText("Talk")
        layout.addWidget(row(self.mic, self.ask))
        self.meter = QProgressBar()
        self.meter.setAccessibleName("Microphone level")
        self.meter.setTextVisible(False)
        self.mic_warning = label()
        layout.addWidget(self.meter)
        layout.addWidget(self.mic_warning)
        self.microphone(False)
        self.hint = label()
        layout.addWidget(row(self.hint, None, label("Instant: “scroll down”")))
        self.bound_talk = None
        self.assignments = ""
        self.shortcut = label()
        self.shortcut.hide()
        layout.addWidget(self.shortcut)
        self.live = QCheckBox("Live")
        self.live.clicked.connect(lambda on: runtime.send("live", on=on))
        self.detail = label("Talk while it watches and acts")
        layout.addWidget(row(self.live, self.detail))
        self.mode_box = modes(p, self.pick)
        layout.addWidget(self.mode_box)
        self.note = label()
        layout.addWidget(self.note)
        self.scroll = QScrollArea(widgetResizable=True)
        body = QWidget()
        area = QVBoxLayout(body)
        area.setContentsMargins(0, 0, 0, 0)
        self.answer = QGroupBox()
        card = QVBoxLayout(self.answer)
        self.text = label()
        self.text.setTextInteractionFlags(Qt.TextSelectableByMouse | Qt.TextSelectableByKeyboard)
        card.addWidget(self.text)
        self.copy_button = button("Copy", self.copy, "edit-copy")
        self.insert_button = button("Insert", self.insert)
        self.insert_button.setToolTip("Insert one line in the original field. Freefall checks the field again.")
        self.copy_note = label()
        self.report_button = button("Copy a report", self.report)
        card.addWidget(
            row(
                self.copy_button,
                self.insert_button,
                self.report_button,
                self.copy_note,
                None,
                button("Dismiss", self.answer.hide),
            )
        )
        self.answer.hide()
        area.addWidget(self.answer)
        self.direction = label()
        self.direction.setTextInteractionFlags(Qt.TextSelectableByMouse | Qt.TextSelectableByKeyboard)
        self.direction.setAccessibleName("Guide directions")
        self.direction.hide()
        area.addWidget(self.direction)
        self.now = QGroupBox("Now")
        now = QVBoxLayout(self.now)
        self.title, self.elapsed, self.steps = label(), label(), label()
        now.addWidget(row(self.title, None, self.elapsed, button("Stop", self.stop, "process-stop")))
        now.addWidget(self.steps)
        area.addWidget(self.now)
        self.now.hide()
        area.addWidget(row(label("Recent"), None, button("See all", self.history.show)))
        self.recent = label("Nothing yet. Ask for something above.")
        area.addWidget(self.recent)
        area.addStretch()
        self.scroll.setWidget(body)
        layout.addWidget(self.scroll)
        layout.addWidget(
            row(
                button("History", self.history.show),
                button("Settings", settings),
                None,
                button("Quit", QApplication.quit),
            )
        )
        self.clock = QTimer(self, interval=250)
        self.clock.timeout.connect(self.tick)
        self.clock.start()
        self.refresh()
        self.resize(max(360, self.minimumSizeHint().width()), 510)
        runtime.speech.status.connect(self.copy_note.setText)
        self.update_tasks(save=False)
        runtime.event.connect(self.receive)
        self.p.accounts_changed.connect(self.refresh)
        p.memory.changed.connect(self.sync_memory)

    def update_activity(self):
        if not self.connected or self.held or (self.p.mode != "guide" and not self.p["companion"]):
            self.clear_visuals()
        self.activity.marks.setVisible(self.connected and self.p.mode == "guide")
        self.activity.change(
            self.status.text(), self.connected and self.p.mode == "drive", self.connected and self.p["companion"]
        )

    def refresh(self):
        self.update_activity()
        p = self.p
        talk = display(p["talk_shortcut"]) if self.bound_talk is None else self.bound_talk
        self.hint.setText(f"Hold {talk} to talk from any app" if talk else "Talk shortcut unavailable")
        enabled = self.connected and not self.held
        # A pending Stop resets both checkboxes before the worker can
        # confirm a new recording. Keep the toggles in sync with it.
        can_record = enabled and not self.pending_stops and not (p.remote and p.voice_local)
        self.live.setEnabled(can_record and not (p.voice_local or self.local_voice))
        self.mic.setEnabled(can_record)
        self.insert_button.setEnabled(
            enabled
            and not self.pending_stops
            and not self.current
            and self.inserting is None
            and not self.insert_used
            and self.can_insert()
        )
        self.ask.setEnabled(not self.pending and not self.held)
        for mode, b in zip(MODES, self.mode_box.group.buttons()):
            b.setEnabled(mode != "drive" or (p["drive_consent"] and ConfirmPill is not None))
            b.setToolTip(
                MODES[mode]
                if b.isEnabled()
                else "Drive requires the control widgets and permission in Settings > Safety."
            )
            b.setChecked(mode == p["mode"])
        vendor = p["provider"]
        demo = vendor == "fake" and not p.remote
        self.note.setText(
            "The Demo model always runs as a dry run (or Guide): it plans and clicks nothing."
            if demo and p["mode"] != "guide"
            else MODES[p.mode]
        )
        offer = p["auto"] and (demo or vendor in KEYS and vendor not in p.saved)
        self.offer.setVisible(offer)
        self.choose.setVisible(offer)
        self.offered = (
            "chatgpt"
            if p.accounts.get("codex") == accounts.SIGNED_IN
            else next((v for v in KEYS if v in p.saved), None)
        )
        self.other.setVisible(offer and bool(self.offered))
        self.offer.setText(
            "This is the Demo model. It is a scripted demo: it shows a plan and where it would act, but it never clicks or types. Pick a real model to get work done."
            if demo
            else f"{PROVIDERS[vendor]} needs a key before it can work."
        )
        self.choose.setText(
            "Use my ChatGPT plan"
            if self.offered == "chatgpt"
            else "Use " + PROVIDERS[self.offered]
            if self.offered
            else "Pick a real model"
        )

    def accept_offer(self):
        if self.offered:
            self.p.select(self.offered)
            self.changed()
        else:
            self.settings("Models")

    def pick(self, mode):
        if mode != self.p["mode"]:
            self.p.set("mode", mode)
            self.changed()

    def needs_app_focus(self):
        return self.p.mode == "drive" or (self.p.mode == "guide" and self.p["private"])

    def hideEvent(self, event):
        if self.connected and self.needs_app_focus():
            self.runtime.send("panel_hidden")
        super().hideEvent(event)

    def present(self, *, prepared=False):
        if self.insert_used and self.inserting is None:
            self.answer_revision += 1
        if self.connected and self.needs_app_focus() and not self.isVisible() and not prepared and not self.held:
            if self.runtime.send("prepare"):
                return
        self.setMaximumHeight(max(1, self.screen().availableGeometry().height() - 48))
        self.show()
        self.raise_()
        self.activateWindow()
        self.ask.setFocus()

    def keyPressEvent(self, event):
        if event.key() == Qt.Key_Escape:
            self.runtime.speech.stop()
            if self.directions:
                self.clear_guide()
            elif self.activity.pill:
                self.activity.cancel()
            else:
                self.hide()
        else:
            super().keyPressEvent(event)

    def copy(self):
        if self.final_answer is not None:
            self.copy_text(self.final_answer)

    def copy_text(self, text):
        clipboard = QApplication.clipboard()
        data = QMimeData()
        data.setText(text)
        clipboard.setMimeData(data)
        self.copy_note.setText(
            "Copied" if clipboard.ownsClipboard() or clipboard.mimeData() is data else "Could not copy"
        )

    def report(self):
        # Allowlist only app-controlled facts. Exclude URLs, user-defined
        # model names, log lines, requests and model or screen text.
        p = self.p
        lines = [
            f"Freefall {__version__} for Linux",
            f"Mode: {p.mode}",
            f"Private: {p['private']}",
            f"Provider: {p['provider']}",
            f"Connected: {self.connected}",
            f"Drive allowed: {p['drive_consent']}",
            f"Capture paused: {self.held}",
        ]
        if self.tasks:
            last = next(reversed(self.tasks.values()))
            lines.append(f"Last task steps: {len(last['steps'])}")
        self.copy_text("\n".join(lines))

    def can_insert(self):
        return self.p.mode in ("dry-run", "drive") or (self.p.mode == "background" and self.background_destination)

    def insert(self):
        if self.p.mode == "guide":
            return
        if not self.connected:
            self.copy_note.setText("Not connected to the brain.")
            return
        if (
            not self.final_answer
            or self.inserting is not None
            or self.insert_used
            or self.current
            or self.pending_stops
            or self.held
            or not self.can_insert()
        ):
            return
        text = insert_text(self.final_answer)[:MAX_TYPE_CHARS]
        if not text:
            self.copy_note.setText("Nothing to insert")
            return
        self.hide()
        self.insert_used = True
        self.insert_button.setEnabled(False)
        revision = self.answer_revision
        generation = self.session

        def send():
            if generation != self.session or revision != self.answer_revision:
                return
            if self.connected and not self.held and not self.isVisible() and self.can_insert():
                if self.runtime.send("insert", text=text):
                    self.inserting = revision
                    self.copy_note.setText("Inserting")
                else:
                    self.copy_note.setText("Could not insert")

        QTimer.singleShot(350, send)

    def talk(self):
        self.runtime.speech.stop()
        if self.mic.isChecked():
            self.clear_answer()
        elif self.needs_app_focus():
            self.hide()
        self.runtime.send("ptt", down=self.mic.isChecked())

    def microphone(self, on, live=False, level=0):
        self.mic.setChecked(on and not live)
        self.mic.setAccessibleName("Stop listening" if self.mic.isChecked() else "Talk")
        self.mic_warning.hide()
        self.meter.setVisible(on)
        if on:
            # Each worker sample spans 40 ms. Match BuddyModel's attack and release.
            target = min(level, 1) if level > 0.001 else 0
            tau = 40 if target > self.level else 180
            self.level += (target - self.level) * (1 - exp(-40 / tau))
        else:
            self.level = 0
        self.meter.setValue(round(self.level * 100))

    def replay(self, task):
        if (
            self.current
            or self.status.text() in ("Thinking", "Working", "Waiting")
            or self.held
            or self.pending
            or self.live.isChecked()
            or self.mic.isChecked()
            or self.queued_replay
        ):
            self.history.notice.setText("Finish or stop the current request before replaying.")
            return
        self.runtime.speech.stop()
        if self.p["mode"] != "dry-run":
            self.pick("dry-run")
        self.queued_replay = (task["title"], self.p.consent_summary())
        if self.connected:
            self.send_replay()
        elif self.status.text() != "Connecting":
            self.retry()

    def send_replay(self):
        text, scope = self.queued_replay
        self.queued_replay = None
        if (
            not self.held
            and self.p.mode == "dry-run"
            and self.p.consent_summary() == scope
            and self.runtime.send("replay", text=text)
        ):
            self.submitted()
            self.history.notice.setText("Replaying in Dry-run")
        else:
            self.history.notice.setText("Replay cancelled. Check the sharing settings and try again.")

    def submit(self):
        text = self.ask.text().strip()
        if not text or self.pending or self.held or self.queued_replay:
            return
        self.runtime.speech.stop()
        if self.needs_app_focus():
            self.hide()
        if self.connected and self.runtime.send("text", text=text):
            self.ask.clear()
            self.submitted()
        else:
            self.pending = [text]
            self.ask.setEnabled(False)
            if self.status.text() != "Connecting":
                self.retry()

    def submitted(self):
        self.clear_answer()
        if self.pending_stops:
            self.text_after_stop = True
        else:
            self.speech_stopped = self.live.isChecked()
        self.state("Thinking")

    def stop(self):
        self.activity.cancel()
        if self.consent:
            self.consent.reject()
        if self.runtime.send("cancel") and self.connected:
            self.pending_stops += 1
        self.reset_task()

    def clear_guide(self):
        if self.directions:
            self.runtime.send("drawing", event="cleared", ids=[])
        self.clear_visuals()

    def dismiss(self, key, user=True):
        if key not in self.directions:
            return
        self.layers.dismiss(key)
        self.sources.pop(key, None)
        del self.directions[key]
        self.update_marks()
        if user:
            self.runtime.send("drawing", event="dismissed", ids=[] if key.startswith(":") else [key])

    def update_marks(self):
        self.direction.setText("\n".join(self.directions.values()))
        self.direction.setVisible(bool(self.directions))
        menu = self.activity.marks.menu()
        menu.clear()
        self.activity.marks.setEnabled(bool(self.directions))
        for key, text in self.directions.items():
            action = menu.addAction(" ".join(text.split())[:60].replace("&", "&&"))
            action.triggered.connect(lambda checked=False, key=key: self.dismiss(key))

    def clear_visuals(self):
        self.layers.clear()
        self.directions.clear()
        self.sources.clear()
        self.update_marks()

    def reset_task(self):
        self.clear_visuals()
        self.text_after_stop = False
        self.speech_stopped = True
        self.runtime.speech.stop()
        self.runtime.speech.microphone(False)
        self.activity.cancel()
        if self.consent:
            self.consent.reject()
        self.session += 1
        self.inserting = None
        self.clear_answer()
        if not self.connected:
            self.held = False
        self.pending.clear()
        self.queued_replay = None
        self.ask.setEnabled(True)
        self.live.setChecked(False)
        self.microphone(False)
        self.detail.setText("Talk while it watches and acts")
        for task in self.tasks.values():
            if task["state"] in ("active", "queued"):
                task["end"] = time()
                task["state"] = "stopped"
        self.current = None
        self.update_tasks()
        self.state("Ready" if self.connected else "Not connected")
        self.refresh()

    def state(self, status):
        if self.held:
            status = "Paused"
        self.last_status += 1
        sequence = self.last_status
        if status in ("Error", "Paused", "Thinking") or (self.p.mode != "guide" and status in ("Done", "Ready")):
            self.clear_visuals()
        self.status.setText(status)
        self.update_activity()
        if status in ("Done", "Error"):
            QTimer.singleShot(
                2000, lambda: self.state("Ready") if self.last_status == sequence and self.connected else None
            )

    def clear_answer(self):
        self.answer_revision += 1
        self.background_destination = False
        self.final_answer = None
        self.answer.hide()

    def show_answer(self, text, problem=False, partial=False, destination=False):
        self.clear_answer()
        if text.strip():
            self.text.setText(text.strip())
            self.copy_note.clear()
            self.answer.setTitle("What happened" if problem else "Answer")
            if not problem and not partial:
                self.final_answer = text.strip()
                self.background_destination = self.p.mode == "background" and destination
                self.insert_used = False
            self.copy_button.setVisible(self.final_answer is not None)
            self.insert_button.setVisible(self.final_answer is not None and self.can_insert())
            self.refresh()
            self.report_button.setVisible(problem)
            self.answer.show()
            self.scroll.verticalScrollBar().setValue(0)

    def tick(self):
        if self.current:
            seconds = int(time() - self.current["start"])
            self.elapsed.setText(f"{seconds // 60}:{seconds % 60:02}")

    def update_tasks(self, save=True):
        finished = [k for k, v in self.tasks.items() if v["state"] not in ("active", "queued")]
        for old in finished[:-200]:
            del self.tasks[old]
        if save and self.archive:
            try:
                storage.write(self.archive, [saved_task(t) for t in self.tasks.values()])
            except (OSError, ValueError):
                self.history.notice.setText("Could not save History.")
        tasks = list(reversed(self.tasks.values()))
        recent = [t for t in tasks if t["state"] != "active"]
        self.recent.setText("\n".join(t["title"] for t in recent[:3]) or "Nothing yet. Ask for something above.")
        self.history.tasks = tasks
        self.history.filter()
        self.now.setVisible(bool(self.current))
        if self.current:
            self.title.setText(self.current["title"])
            self.steps.setText("\n".join(self.current["steps"]))
            self.tick()

    def sync_memory(self):
        if self.connected:
            self.runtime.send("memory", text=self.p.memory.context if self.p["remember"] else "")

    def task(self, data):
        key = (self.connection, str(data["task_id"]))
        t = self.tasks.setdefault(key, dict(start=time(), steps=[], actions=[], mode=self.p.mode))
        notes = data.get("notes")
        if isinstance(notes, str):
            notes = [notes]
        if notes is not None:
            t["notes"] = [redact(n) for n in notes]
        t.setdefault("notes", [])
        t.update(title=redact(data["title"]), state=data["state"])
        if sensitive_request(t["title"]):
            t.update(title="type [typed text]" if t["title"].lower().startswith("type ") else "[redacted]", notes=[])
        if t["state"] in ("done", "stopped"):
            t.setdefault("end", time())
        if t["state"] == "active":
            if self.current is not t:
                self.clear_answer()
            if data.get("origin") == "user" and not t.get("remembered"):
                t["remembered"] = True
                if self.p["remember"]:
                    self.p.memory.record(data["title"])
            self.current = t
            self.state("Working")
        elif self.current is t:
            self.current = None
            self.activity.cancel()
            if t["state"] != "done":
                self.clear_visuals()
            if self.status.text() != "Error":
                self.state({"done": "Done", "failed": "Error"}.get(t["state"], "Ready"))
        self.update_tasks()
        self.refresh()

    def receive(self, event):
        kind = event["type"]
        data = event.get("data") or event
        message = data.get("message", "")
        if kind == "open":
            self.present(prepared=True)
        elif kind == "consent":
            if self.consent:
                self.consent.reject()
            worker = self.runtime.generation
            identity = event.get("id")
            if not isinstance(identity, str) or not identity or not message:
                self.runtime.fail("The Linux client returned an invalid sharing disclosure.")
                return
            dialog = self.consent = QDialog(self)
            dialog.setWindowTitle("Before Freefall starts")
            layout = QVBoxLayout(dialog)
            layout.addWidget(label(message))
            buttons = QDialogButtonBox(QDialogButtonBox.Cancel)
            buttons.addButton("I understand", QDialogButtonBox.AcceptRole)
            buttons.accepted.connect(dialog.accept)
            buttons.rejected.connect(dialog.reject)
            buttons.button(QDialogButtonBox.Cancel).setDefault(True)
            layout.addWidget(buttons)
            n = self.session

            def answer(result):
                if self.consent is not dialog:
                    return
                self.consent = None
                if n == self.session and worker == self.runtime.generation:
                    if result == QDialog.Accepted and self.p["private"] and self.needs_app_focus():
                        self.hide()
                    self.runtime.send("consent", id=identity, allow=result == QDialog.Accepted)
                dialog.deleteLater()

            dialog.finished.connect(answer)
            dialog.open()
        elif kind == "reconnected" and self.connected:
            # The worker sends ready with the new disclosure immediately before this notice.
            self.message.setText("\n".join(filter(None, (self.message.text(), message))))
        elif kind in ("ready", "reconnected"):
            if not self.connected:
                self.pending_stops = 0
                self.connection += 1
                self.speech_stopped = False
                if self.needs_app_focus() and self.isVisible():
                    self.runtime.send("panel_visible")
            self.connected = True
            if self.p["remember"] and self.p.memory.context:
                self.sync_memory()
            self.reconnecting = False
            self.local_voice = data.get("voice_local", self.local_voice)
            if data.get("missing_key_env"):
                message += " Missing key: " + str(data["missing_key_env"]) + "."
                message += " Check the remote brain configuration." if self.p.remote else " Open Settings > Models."
            if data.get("verified") is False:
                message += " The brain was started separately."
            if self.p.remote and self.p.voice_local:
                message += " Microphone and Live are off for this remote brain."
            elif self.local_voice:
                message += (
                    " Talk sends audio to the remote brain for transcription. Live is off."
                    if self.p.remote
                    else " Voice stays on this computer. Live is off."
                )
            if data.get("verified") and hasattr(self.runtime, "port"):
                message += f" MCP brain port: {self.runtime.port}."
            self.message.setText(message.strip())
            self.retry_button.hide()
            self.state("Ready")
            self.refresh()
            if self.queued_replay:
                self.send_replay()
            if self.pending:
                self.pending.clear()
                self.ask.setEnabled(True)
                self.submit()
        elif kind in ("stopped", "failure", "reconnecting"):
            self.connected = False
            if kind != "reconnecting":
                self.bound_talk = None
                self.assignments = ""
                self.shortcut.hide()
            if kind != "reconnecting" or not self.reconnecting:
                self.reset_task()
            elif self.consent:
                self.consent.reject()
            self.reconnecting = kind == "reconnecting"
            self.state("Connecting" if kind == "reconnecting" else "Not reachable")
            self.message.setText(message)
            self.retry_button.setVisible(kind != "reconnecting")
            self.refresh()
            if kind != "reconnecting":
                self.present()
        elif kind == "cancelled":
            # The worker drains earlier events before acknowledging Stop.
            # Clear any stale task or meter state, preserving only text sent
            # after the last local Stop. A shortcut Stop has no local reset.
            if self.pending_stops:
                self.pending_stops -= 1
                if self.pending_stops:
                    return
            resume = self.text_after_stop
            self.reset_task()
            if resume:
                self.speech_stopped = False
                self.state("Thinking")
        elif kind == "confirm_closed":
            if event.get("id") == self.activity.request:
                self.activity.cancel()
        elif kind == "capture_hold":
            self.activity.cancel()
            self.held = bool(message)
            if self.held:
                self.runtime.speech.stop()
                self.runtime.speech.microphone(False)
                self.session += 1
                self.inserting = None
                if self.p.mode == "background":
                    self.background_destination = False
                    self.insert_button.hide()
                if self.p.mode == "drive":
                    self.insert_used = True
                self.pending.clear()
                self.queued_replay = None
                self.microphone(False)
                self.live.setChecked(False)
                self.detail.setText("Talk while it watches and acts")
            self.refresh()
            self.message.setText(message or "")
            self.state("Working" if self.current else "Ready")
        elif kind == "guide_expire":
            # Geometry may have changed. Keep the written directions in
            # the panel so opening it to read a long answer still works.
            for key, source in list(self.sources.items()):
                if source == event.get("frame") or "frame" not in event:
                    self.layers.dismiss(key)
                    del self.sources[key]
        elif kind == "guide_escape":
            self.clear_guide()
        elif kind == "guide_erase":
            self.dismiss(event["id"], False)
        elif kind == "visual_clear":
            self.clear_visuals()
        elif kind in ("guide", "companion") and (self.pending_stops or self.held or not self.connected):
            # The worker can still drain marks from the cancelled task.
            return
        elif kind == "guide" and self.p.mode == "guide":
            self.mark_serial += 1
            key = event.get("id") or f":{self.mark_serial}"
            if key not in self.directions and len(self.directions) >= 6:
                self.dismiss(next(iter(self.directions)), False)
            self.sources[key] = event.get("frame")
            self.directions[key] = event["direction"]
            self.update_marks()
            self.layers.guide(dict(event, id=key))
        elif kind == "companion":
            if self.p["companion"] and self.p.mode == "drive" and not self.activity.pill:
                self.layers.target(event)
        elif kind == "confirm":
            self.clear_visuals()
            self.activity.confirm(event, self.p["countdown_s"])
        elif kind == "task.updated":
            self.task(data)
        elif kind == "computer.label.updated":
            status = data.get("label")
            # The brain publishes Listening after task completion even with
            # the microphone closed. Only local audio events start listening.
            if status == "Listening" and self.meter.isHidden():
                status = None if self.status.text() in ("Done", "Error") else "Ready"
            if status in STATUSES:
                if status != self.status.text():
                    self.activity.cancel()
                self.state(status)
            detail = data.get("detail")
            if detail and self.current:
                steps = self.current["steps"]
                if not steps or detail != steps[-1]:
                    steps.append(redact(detail))
                    del steps[:-50]
                    self.update_tasks(save=False)
            elif detail:
                self.message.setText(redact(detail))
        elif kind in ("clock.report", "step_result"):
            for (connection, _), task in reversed(self.tasks.items()):
                if connection != self.connection:
                    continue
                for step in task["actions"]:
                    if step["id"] == data["cmd_id"]:
                        if kind == "step_result":
                            step["ok"] = data["ok"]
                        else:
                            step["clock"] = {
                                k: data[k]
                                for k in CLOCKS
                                if isinstance(data.get(k), (float, int)) and 0 <= data[k] < 1e10
                            }
                        self.update_tasks(save="end" in task)
                        return
        elif kind == "computer.commands" and self.current:
            for cmd in data.get("cmds", []):
                verb = cmd["line"].partition(" ")[0]
                if verb not in ACTIONS:
                    continue
                self.current["actions"].append(dict(id=cmd["cmd_id"], verb=verb, ok=None, clock={}))
                self.current["steps"].append(
                    {"type": "Type text", "press": "Press", "open": "Open", "click": "Click"}.get(
                        verb, verb.capitalize()
                    )
                )
            self.update_tasks(save=False)
        elif (
            kind == "error"
            and self.insert_used
            and self.final_answer
            and data.get("code") in ("agent_acting", "acting_lock")
        ):
            self.message.setText(message)
        elif kind == "error" and data.get("code") == "insert":
            revision, self.inserting = self.inserting, None
            self.refresh()
            if revision != self.answer_revision:
                return
            self.copy_note.setText("Could not insert. Check the field before using Copy.")
            self.activity.cancel()
            self.state("Error")
        elif kind in ("say", "say.partial", "error"):
            if kind == "say.partial" and data.get("withdrawn"):
                self.clear_answer()
                return
            self.show_answer(
                message if kind == "error" else data.get("text", ""),
                kind == "error",
                kind == "say.partial",
                destination=data.get("can_insert") is True,
            )
            if kind == "error":
                self.inserting = None
                self.activity.cancel()
                self.state("Error")
            elif (
                kind == "say"
                and self.connected
                and not self.held
                and not self.live.isChecked()
                and not self.pending_stops
                and not self.speech_stopped
            ):
                self.runtime.speech.answer(event)
        elif kind == "inserted":
            revision, self.inserting = self.inserting, None
            self.refresh()
            if revision != self.answer_revision:
                return
            self.copy_note.setText(
                "Check the original field before using Copy."
                if not data.get("ok")
                else "Dry run"
                if data.get("dry_run")
                else "Inserted"
            )
        elif kind == "microphone_warning" and not self.meter.isHidden():
            self.mic_warning.setText(message)
            self.mic_warning.show()
            self.meter.setValue(0)
            self.level = 0
        elif kind == "live.transcript":
            self.detail.setText(data.get("text", ""))
        elif kind == "live.activity":
            self.detail.setText("Speaking" if data["who"] == "agent" and data["active"] else "Listening and watching")
        elif kind == "microphone":
            if self.pending_stops:
                return
            if data["on"]:
                self.speech_stopped = bool(data.get("live"))
            elif self.mic.isChecked() and self.needs_app_focus():
                self.hide()  # Global Talk shortcut released over the panel.
            self.runtime.speech.microphone(data["on"])
            if data["on"] and self.meter.isHidden():
                self.clear_visuals()
                self.clear_answer()
            self.microphone(data["on"], data.get("live"), data.get("level", 0))
            if not self.current and (data["on"] or self.status.text() == "Listening"):
                status = "Listening" if data["on"] else "Ready"
                if status != self.status.text():
                    self.state(status)
        elif kind == "live.state":
            # The worker reports Live off before the brain has drained its
            # replies. Only a fresh text or Talk request can resume playback.
            if data["on"]:
                self.speech_stopped = True
                self.runtime.speech.stop()
                if self.needs_app_focus() and not self.pending_stops:
                    self.hide()
            self.live.setChecked(data["on"])
            self.detail.setText(
                data.get("error") or ("Listening and watching" if data["on"] else "Talk while it watches and acts")
            )
        elif kind == "shortcut_error":
            self.shortcut.setText("\n".join(filter(None, (self.assignments, message))))
            self.shortcut.show()
        elif kind == "shortcuts":
            self.bound_talk = data.get("talk") or ""
            self.assignments = "   ".join(
                f"{name}: {data[key]}" for key, name in (("open", "Open"), ("stop", "Stop")) if data.get(key)
            )
            self.shortcut.setText(self.assignments)
            self.shortcut.setVisible(bool(self.shortcut.text()))
            self.refresh()
