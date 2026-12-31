"""Native grouped settings. All changes use the same session restart boundary."""

from pathlib import Path
from shiboken6 import isValid
import sys
import re

from PySide6.QtCore import Qt, QUrl, QProcess, QTimer, QStandardPaths
from PySide6.QtGui import QDesktopServices, QIcon, QKeySequence
from PySide6.QtWidgets import (
    QWidget,
    QLabel,
    QComboBox,
    QGroupBox,
    QCheckBox,
    QPushButton,
    QHBoxLayout,
    QVBoxLayout,
    QFormLayout,
    QLineEdit,
    QPlainTextEdit,
    QListWidget,
    QListWidgetItem,
    QScrollArea,
    QSpinBox,
    QSlider,
    QKeySequenceEdit,
    QButtonGroup,
    QMessageBox,
)

from freefall import __version__, accounts, first_model
from freefall.app_notes import AppNotes
from freefall.config import load_config
from freefall.audio.languages import LANGUAGES
from freefall.providers import chatgpt
from .config import PROVIDERS, KEYS, MODES, applications, microphones, secret, clean_env
from .runtime import Job, environment, endpoint


def login_page(line):
    match = re.search(rb"(?:^|\s|<)(https://auth\.openai\.com/[^\s<>]+)", line)
    if match:
        url = QUrl.fromEncoded(match[1], QUrl.StrictMode)
        if url.isValid() and url.authority() == "auth.openai.com":
            return url
    return None


def label(text=""):
    view = QLabel()
    view.setTextFormat(Qt.PlainText)
    view.setWordWrap(True)
    view.setText(text)
    return view


def button(title, action, icon=""):
    b = QPushButton(title)
    if icon:
        b.setIcon(QIcon.fromTheme(icon))
    b.clicked.connect(lambda: action())
    return b


def row(*items):
    box = QWidget()
    layout = QHBoxLayout(box)
    layout.setContentsMargins(0, 0, 0, 0)
    layout.setSpacing(4)
    for item in items:
        if item is None:
            layout.addStretch()
        else:
            layout.addWidget(item)
    return box


def picker(items, current, change):
    widget = QComboBox()
    for k, v in items.items():
        widget.addItem(v, k)
    widget.setCurrentIndex(widget.findData(current))
    widget.activated.connect(lambda _: change(widget.currentData()))
    return widget


def modes(p, change):
    group = QButtonGroup()
    buttons = []
    for mode, note in MODES.items():
        b = button(mode.capitalize(), lambda m=mode: change(m))
        b.setCheckable(True)
        b.setChecked(mode == p["mode"])
        b.setEnabled(mode != "drive" or p["drive_consent"])
        b.setToolTip(note if b.isEnabled() else "Allow Drive mode in Settings > Safety.")
        group.addButton(b)
        buttons.append(b)
    box = row(*buttons)
    group.setParent(box)
    box.group = group
    return box


def display(shortcut):
    return (
        shortcut.replace("LOGO", "Meta")
        .replace("CTRL", "Ctrl")
        .replace("SHIFT", "Shift")
        .replace("space", "Space")
        .replace("Escape", "Esc")
    )


def portal(sequence):
    text = sequence.toString(QKeySequence.PortableText)
    parts = text.split("+")
    if text and (
        not {"Meta", "Ctrl", "Alt"}.intersection(parts[:-1])
        or len(parts) < 2
        or not parts[-1]
        or parts[-1] in ("Tab", "Delete")
        or text in ("Alt+F4", "Ctrl+Esc")
    ):
        raise ValueError
    return "+".join(
        [{"Meta": "LOGO"}.get(k, k.upper()) for k in parts[:-1]]
        + [{"Space": "space", "Esc": "Escape"}.get(parts[-1], parts[-1].lower() if len(parts[-1]) == 1 else parts[-1])]
    )


class Settings(QWidget):
    pages = {
        "General": "configure",
        "Voice": "audio-input-microphone",
        "Models": "cpu",
        "Safety": "security-high",
        "Shortcuts": "preferences-desktop-keyboard",
        "Privacy": "object-locked",
        "Memory": "view-history",
        "App Notes": "document-edit",
        "About": "help-about",
    }

    def __init__(self, p, changed, retry, speech=None):
        super().__init__()
        self.speech = speech
        self.p = p
        self.changed = changed
        self.retry = retry
        self.setWindowTitle("Freefall Settings")
        self.resize(700, 520)
        layout = QHBoxLayout(self)
        self.sidebar = QListWidget()
        self.sidebar.setFixedWidth(170)
        for name, icon in self.pages.items():
            self.sidebar.addItem(QListWidgetItem(QIcon.fromTheme(icon), name))
        layout.addWidget(self.sidebar)
        self.scroll = QScrollArea(widgetResizable=True)
        layout.addWidget(self.scroll)
        self.sidebar.currentTextChanged.connect(self.render)
        self.login = self.login_url = None
        self.login_note = ""
        self.account_request = self.selection = self.login_selection = self.committed = 0
        self.download = None
        self.model_error = ""
        self.scanning = False
        self.wallet_busy = False
        self.wallet_failed = False
        self.sidebar.setCurrentRow(0)
        self.p.selection_changed.connect(self.selection_changed)
        self.p.memory.changed.connect(self.refresh_memory)

    def open_page(self, page="General"):
        self.sidebar.setCurrentRow(list(self.pages).index(page))
        self.render()
        self.show()
        self.raise_()
        self.activateWindow()

    def render(self, *_):
        self.wallet_ui = None
        self.provider_box = None
        page = self.sidebar.currentItem().text()
        body = QWidget()
        self.column = QVBoxLayout(body)
        self.column.addWidget(label(page))
        getattr(self, page.lower().replace(" ", "_"))()
        self.column.addStretch()
        self.scroll.setWidget(body)

    def group(self, title):
        box = QGroupBox(title)
        self.column.addWidget(box)
        form = QFormLayout(box)
        form.setRowWrapPolicy(QFormLayout.WrapLongRows)
        form.setFieldGrowthPolicy(QFormLayout.AllNonFixedFieldsGrow)
        return form

    def set(self, key, value, reload=False):
        if self.p[key] == value:
            return
        self.p.set(key, value)
        self.changed()
        if reload:
            QTimer.singleShot(0, self.render)

    def toggle(self, form, title, key, reload=False):
        check = QCheckBox(title)
        check.setChecked(self.p[key])
        check.clicked.connect(lambda value: self.set(key, value, reload))
        form.addRow(check)

    def general(self):
        f = self.group("Behaviour")
        self.toggle(f, "Show the Freefall companion", "companion")
        f.addRow("Input mode", modes(self.p, lambda v: self.set("mode", v)))
        speed = picker({0: "Careful", 1: "Normal", 2: "Fast"}, self.p["speed"], lambda v: self.set("speed", v))
        f.addRow("Speed", speed)
        f.addRow(
            label(
                "Careful waits for the screen to settle between actions. Normal keeps the usual pace. "
                "Fast checks for screen updates sooner. Safety checks stay on at every speed."
            )
        )
        f.addRow(label("Background opens apps, folders and links. Other actions need a verified Private app."))
        f = self.group("Startup")
        path = (
            Path(QStandardPaths.writableLocation(QStandardPaths.ConfigLocation)) / "autostart/ai.freefall.app.desktop"
        )
        check = QCheckBox("Open Freefall at login")
        check.setChecked(path.exists())

        def startup(on):
            try:
                if on:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    source = Path(sys.prefix) / "share/applications/ai.freefall.app.desktop"
                    path.write_bytes(source.read_bytes())
                else:
                    path.unlink(missing_ok=True)
            except OSError:
                check.setChecked(path.exists())
                QMessageBox.warning(self, "Freefall", "Could not change startup settings.")

        check.clicked.connect(startup)
        f.addRow(check)
        self.safety()
        self.brain()

    def safety(self):
        f = self.group("Safety")
        self.toggle(f, "Ask before sending, deleting, paying or entering a password", "confirm_risky")
        f.addRow(label("Off: Freefall asks only before quitting an app or closing a window or tab."))
        step = QSpinBox(minimum=1, maximum=10, suffix=" s", value=self.p["countdown_s"])
        step.valueChanged.connect(lambda n: self.set("countdown_s", n))
        f.addRow("Countdown", step)
        f.addRow(label("How long a confirmation waits. If you don't choose Now, Freefall does not do it."))
        self.toggle(f, "Allow Drive mode", "drive_consent", True)
        f.addRow(label("Drive uses your real mouse and keyboard. Use Stop or the Plasma stop shortcut to stop."))

    def refresh_inputs(self):
        def finished(devices):
            self.scanning = False
            current = self.p["microphone"]
            previous = current if current in self.p.devices else None
            self.p.devices = devices or {}
            if previous != (current if current in self.p.devices else None):
                self.changed()
            if self.sidebar.currentItem().text() == "Voice":
                self.render()

        self.scanning = True
        self.render()
        Job(self, microphones, finished).start()

    def voice(self):
        f = self.group("Voice")
        devices = {"": "System default", **self.p.devices}
        devices.setdefault(self.p["microphone"], "Not connected (system default)")
        f.addRow("Microphone", picker(devices, self.p["microphone"], lambda v: self.set("microphone", v, True)))
        refresh = button("Refresh microphones", self.refresh_inputs, "view-refresh")
        refresh.setEnabled(not self.scanning)
        f.addRow(refresh)
        if self.p["microphone"] and self.p["microphone"] not in self.p.devices:
            f.addRow(label("Selected microphone unavailable. Using the system default. Check Plasma Sound settings."))
        f.addRow("Format", label("24 kHz mono, 40 ms chunks"))
        f.addRow(
            label(
                "The microphone opens while you hold the talk keys and stays open while Live is on. "
                "If the selected microphone is missing at startup, Freefall uses the system default. "
                "If you unplug the selected microphone during a recording, Freefall won't switch to another input."
            )
        )
        f = self.group("Speech to text")
        self.toggle(f, "Voice stays on this computer", "voice_local", True)
        f.addRow(
            label(
                "Use a local Whisper server (default 127.0.0.1:8178) or select a downloaded model below. Live streams microphone audio to its provider, so it stays off with local recognition. Your text still goes to the selected model."
            )
        )
        f.addRow(
            "Language",
            picker({"": "Automatic", **LANGUAGES}, self.p["language"], lambda v: self.set("language", v, True)),
        )

        f.addRow(
            label(
                "Language and model apply to the brain Freefall starts. A separately started brain controls its own recognition."
            )
        )
        self.speech_models()
        if self.speech:
            self.spoken_replies()

    def spoken_replies(self):
        from .speech import CLOUD, SYSTEM

        form = self.group("Spoken replies")
        enabled = QCheckBox("Speak replies")
        enabled.setChecked(self.p["speak"])
        form.addRow(enabled)
        form.addRow(
            label(
                "Off by default. Answers stay on screen. Talk, Esc or Stop interrupts playback. Live stays text-only."
            )
        )

        def change(key, value):
            self.speech.stop()
            self.p.set(key, value)
            status.clear()

        def choose(value):
            if value == self.p["voice_engine"]:
                return
            if value == "openai":
                answer = QMessageBox.question(
                    self,
                    "Use OpenAI speech?",
                    "Send reply text and test replies to OpenAI for speech using your saved key? Charges may apply. This also applies with local microphone recognition.",
                    QMessageBox.Yes | QMessageBox.No,
                    QMessageBox.No,
                )
                # A device scan or model operation can rebuild the page
                # while the disclosure is running its nested event loop.
                if not isValid(engine):
                    return
                if answer != QMessageBox.Yes:
                    engine.setCurrentIndex(0)
                    return
            change("voice_engine", value)
            self.p.set("voice_name", "")
            update()

        def update():
            cloud = self.p["voice_engine"] == "openai"
            voice.clear()
            for key, title in {"": "Default", **(CLOUD if cloud else SYSTEM)}.items():
                voice.addItem(title, key)
            voice.setCurrentIndex(max(0, voice.findData(self.p["voice_name"])))
            for control in (engine, voice, rate, test):
                control.setEnabled(enabled.isChecked())
            note.setText(
                "OpenAI receives reply text and test replies. Save a key in Models. If unavailable, Freefall uses the system voice."
                if cloud
                else "eSpeak NG speaks on this computer without sending text to a service."
            )

        def toggle(on):
            change("speak", on)
            update()

        engine = picker({"system": "On this computer", "openai": "OpenAI (cloud)"}, self.p["voice_engine"], choose)
        form.addRow("Voice engine", engine)
        voice = picker({}, "", lambda v: change("voice_name", v))
        form.addRow("Voice", voice)
        rate = QSlider(Qt.Horizontal)
        rate.setRange(0, 100)
        rate.setValue(self.p["voice_rate"])
        rate.setAccessibleName("Speech rate")
        rate.valueChanged.connect(lambda n: change("voice_rate", n))
        form.addRow("Rate", row(label("Slow"), rate, label("Fast")))
        test = button("Play a test reply", self.speech.preview, "media-playback-start")
        form.addRow(test)
        note, status = label(), label()
        form.addRow(note)
        form.addRow(status)
        self.speech.status.connect(status.setText)
        enabled.clicked.connect(toggle)
        update()

    def keyPressEvent(self, event):
        if self.speech and event.key() == Qt.Key_Escape:
            self.speech.stop()
        super().keyPressEvent(event)

    def app_notes(self):
        directory = self.p.directory
        if not self.p.custom_store:
            try:
                cfg = load_config()
            except (ValueError, OSError) as exc:
                self.column.addWidget(label(str(exc)))
                return
            directory = cfg.data_dir
            if not cfg.app_notes:
                self.column.addWidget(label("Application instructions are disabled in your brain configuration."))
        if not self.p["auto"]:
            self.column.addWidget(label("A separately started brain may use different notes."))
        self.notes = NotesEditor(AppNotes.in_data_dir(directory), applications())
        self.column.addWidget(self.notes, 1)

    def memory(self):
        self.remember = QCheckBox("Remember my recent tasks and preferences")
        self.remember.setChecked(self.p["remember"])
        self.column.addWidget(self.remember)
        self.column.addWidget(
            label(
                "Freefall keeps memory in ~/.freefall/memory.json. When enabled, the selected model can receive a short summary and recent requests and results for follow-ups. Turning memory off keeps saved entries. Clearing it leaves History intact. Both stop the current session."
            )
        )
        self.memory_list = QPlainTextEdit(readOnly=True)
        self.memory_list.setAccessibleName("Stated preferences and recent tasks")
        self.column.addWidget(self.memory_list, 1)
        self.clear_memory = button("Clear memory", self.forget)
        self.column.addWidget(self.clear_memory)
        self.remember.clicked.connect(self.toggle_memory)
        self.refresh_memory()

    def refresh_memory(self):
        if self.sidebar.currentItem().text() != "Memory":
            return
        store = self.p.memory
        lines = [store.warning] if store.warning else []
        if store.filtered and not store.warning:
            lines.append("Privacy filters omitted some saved entries. Clear memory to remove them.")
        for title, rows in (("Stated preferences", store.preferences), ("Recent tasks", store.tasks)):
            if rows:
                lines.extend([title, *rows, ""])
        self.memory_list.setPlainText("\n".join(lines) or "Nothing remembered yet.")
        self.clear_memory.setEnabled(bool(lines) and not store.unreadable)

    def toggle_memory(self, enabled):
        self.p.set("remember", enabled)
        if not enabled:
            self.p.memory.changed.emit()
        self.changed()

    def forget(self):
        self.p.memory.clear()
        self.changed()

    def privacy(self):
        f = self.group("What leaves your computer")
        self.toggle(f, "Private mode: one app", "private", True)
        if self.p["private"]:
            self.toggle(f, "Share window pixels in Background", "private_pixels", True)
            f.addRow(
                label(
                    "KWin will ask before sharing this app’s windows and dialogs, including covered content. "
                    "Press Esc twice to revoke sharing."
                    if self.p["private_pixels"]
                    else "For Background, choose an app with one visible window. Freefall shares its accessible controls "
                    "and text, including covered text, with no screen pixels."
                )
            )
            f.addRow(
                label(
                    "Private Guide and Drive share this app’s windows and dialogs, including covered content. "
                    "When KWin asks, focus the app and press Ctrl+Shift+F12 for this session. Press Esc twice to stop."
                )
            )
            names = applications()
            if self.p["app"] and self.p["app"] not in names:
                names.append(self.p["app"])
            f.addRow(
                "App to share",
                picker({"": "Pick an app", **{s: s for s in names}}, self.p["app"], lambda v: self.set("app", v)),
            )
        else:
            f.addRow(
                label(
                    "Every window on the display you are using streams to the model while Freefall runs, plus the text and controls of the app you ask Freefall to use, even when another window covers it, and your voice."
                )
            )
        f = self.group("What the model sees")
        self.toggle(f, "Hide password managers", "hide_password_managers")
        self.toggle(f, "Let the model see Freefall", "see_freefall")
        self.toggle(f, "Show Guide drawings to the model on shared screens", "see_drawings")
        f.addRow(label("Hiding drawings also hides Freefall windows during Guide. Private always excludes drawings."))
        f.addRow(label("Browser extension popups are not covered."))
        f = self.group("Permissions")
        f.addRow(label("Plasma asks before sharing your screen or allowing remote control."))
        f.addRow(button("Retry", self.retry))

    def shortcuts(self):
        f = self.group("Keys")
        keys = {
            "talk_shortcut": "Push to talk (hold)",
            "open_shortcut": "Open the command box",
            "stop_shortcut": "Also stop with",
        }

        def record(key, edit):
            try:
                seq = portal(edit.keySequence())
                if (
                    not seq
                    and key == "talk_shortcut"
                    or seq
                    and any(QKeySequence(display(self.p[k])) == edit.keySequence() for k in keys if k != key)
                ):
                    raise ValueError
            except ValueError:
                edit.setKeySequence(QKeySequence(display(self.p[key])))
                QMessageBox.warning(self, "Freefall", "Pick another shortcut with a modifier.")
                return
            self.set(key, seq)

        for k, name in keys.items():
            edit = QKeySequenceEdit(QKeySequence(display(self.p[k])))
            edit.setMaximumSequenceLength(1)
            edit.setClearButtonEnabled(k != "talk_shortcut")
            edit.editingFinished.connect(lambda key=k, w=edit: record(key, w))
            f.addRow(name, edit)
        f.addRow(
            "Confirm / cancel",
            label(
                "Rest the pointer on Now, then click to approve. Choose Cancel to decline. Esc cancels in the command box."
            ),
        )
        f.addRow(label("Plasma confirms which global shortcuts are available."))

    def provider(self, vendor):
        self.p.select(vendor)
        self.changed()

    def selection_changed(self):
        self.committed += 1
        self.selection += 1
        self.refresh_selection()

    def refresh_selection(self):
        # Discovery, the command box and saving the first key can all change
        # the provider while this page is open. Leave the key editor intact.
        if self.provider_box is None:
            return
        vendor = self.p["provider"]
        self.provider_box.setCurrentIndex(self.provider_box.findData(vendor))
        self.model_edit.setText(self.p.model)
        self.unsafe_model.setVisible(first_model.unsafe(self.p.model))
        self.plan.setChecked(vendor == "chatgpt")
        self.plan.setEnabled(vendor == "chatgpt" or self.p.accounts.get("codex") == accounts.SIGNED_IN)

    def brain(self):
        f = self.group("Brain")
        url = QLineEdit(self.p["brain"])

        def save_url():
            value = url.text().strip()
            try:
                endpoint(value, self.p["auto"] and value.startswith("wss://"))
            except ValueError as exc:
                url.setText(self.p["brain"])
                QMessageBox.warning(self, "Freefall", str(exc))
                return
            self.set("brain", value)

        url.editingFinished.connect(save_url)
        f.addRow("Brain", row(url, button("Retry", self.retry)))
        self.toggle(f, "Start the brain automatically", "auto")
        f.addRow(
            label(
                "Automatic startup runs a local brain. Turn it off to use wss://host:port/v1/session. A separate brain manages its own model and keys. Choose only a server you trust."
            )
        )
        self.provider_box = picker(PROVIDERS, self.p["provider"], self.provider)
        self.model_edit = QLineEdit()

        def commit():
            if self.model_edit.text().strip() != self.p.model:
                self.p.select(self.p["provider"], self.model_edit.text())
                self.changed()

        def toggle_plan(on):
            before = self.p["before_plan"]
            self.provider("chatgpt" if on else before if before in KEYS or before == "ollama" else "openrouter")

        def editing():
            self.selection += 1

        self.model_edit.textEdited.connect(editing)
        self.model_edit.editingFinished.connect(commit)
        f.addRow("Provider and model", row(self.provider_box, self.model_edit))
        self.unsafe_model = label("This model failed a safety check in the benchmark.")
        f.addRow(self.unsafe_model)
        self.plan = QCheckBox("Use my ChatGPT plan")
        self.plan.clicked.connect(toggle_plan)
        f.addRow(self.plan)
        self.refresh_selection()
        f.addRow(
            label(
                "Plans with your ChatGPT plan through the Codex CLI you signed in with. Freefall only runs the CLI and never reads your Codex sign-in."
            )
        )
        self.account_status = label()
        self.login_button = button("", self.sign_in)
        f.addRow(self.account_status)
        self.check_button = button("Check again", self.check_accounts)
        self.browser = button("Open sign-in page", lambda: QDesktopServices.openUrl(self.login_url))
        f.addRow(row(self.login_button, self.browser, self.check_button))
        self.refresh_accounts()

    def refresh_accounts(self):
        if self.provider_box is None:
            return
        state = self.p.accounts.get("codex")
        busy = self.login is not None
        usable = state == accounts.SIGNED_IN
        self.plan.setEnabled(self.plan.isChecked() or usable)
        self.provider_box.model().item(self.provider_box.findData("chatgpt")).setEnabled(usable)
        self.login_button.setText("Cancel" if busy else "Sign in to ChatGPT")
        self.login_button.setVisible(busy or state not in (None, accounts.MISSING, accounts.SIGNED_IN))
        self.check_button.setEnabled(not busy)
        self.browser.setVisible(self.login_url is not None)
        lines = accounts.summary(self.p.accounts) if self.p.accounts else ["Checking CLI accounts…"]
        if state == accounts.MISSING:
            lines.append("Install a trusted Codex CLI to sign in to ChatGPT.")
        if self.login_note:
            lines.append(self.login_note)
        self.account_status.setText("\n".join(lines))

    def check_accounts(self, signed_in=False, *, note=""):
        self.account_request += 1
        request = self.account_request
        selection = self.login_selection if self.login else self.selection
        committed = self.committed
        self.login_note = note
        self.refresh_accounts()

        def done(states):
            if request != self.account_request:
                return
            self.p.accounts = states or {cli.id: accounts.UNKNOWN for cli in accounts.CLIS}
            self.p.accounts_changed.emit()
            if self.login:
                self.login.deleteLater()
                self.login = None
            verified = self.p.accounts.get("codex") == accounts.SIGNED_IN
            if signed_in and not verified:
                self.login_note = "Could not verify a ChatGPT plan. Check your sign-in and try again."
            self.refresh_accounts()
            if signed_in and verified and selection == self.selection:
                self.provider("chatgpt")
            elif (
                not signed_in
                and not note
                and self.p["auto"]
                and self.p["provider"] == "chatgpt"
                and committed == self.committed
            ):
                # A different account can return exactly the same status.
                self.changed()

        Job(self, lambda: accounts.detect(env=clean_env()), done).start()

    def cancel_login(self, note="Sign-in cancelled.", *, closing=False):
        proc = self.login
        self.login = self.login_url = None
        if proc.processId():
            chatgpt.kill_pid_tree(proc.processId())
        proc.kill()
        if closing:
            proc.waitForFinished(1000)
        proc.deleteLater()
        if not closing:
            self.check_accounts(note=note)

    def sign_in(self):
        if self.login:
            self.cancel_login()
            return
        self.account_request += 1
        self.login_selection = self.selection
        proc = self.login = QProcess(self)
        self.login_note = "Looking for a trusted Codex CLI…"
        self.refresh_accounts()

        def start(path):
            if self.login is not proc:
                return
            if not path:
                self.cancel_login("Trusted Codex CLI not found.")
                return
            proc.setWorkingDirectory(str(Path.home()))
            env = clean_env()
            login_env = chatgpt.child_env(path, env=env)
            for name in (
                "WAYLAND_DISPLAY",
                "DISPLAY",
                "XDG_RUNTIME_DIR",
                "XDG_CURRENT_DESKTOP",
                "DBUS_SESSION_BUS_ADDRESS",
            ):
                if name in env:
                    login_env[name] = env[name]
            proc.setProcessEnvironment(environment(login_env))
            proc.setUnixProcessParameters(QProcess.UnixProcessFlag.CreateNewSession)
            proc.setStandardInputFile(QProcess.nullDevice())
            proc.setProcessChannelMode(QProcess.MergedChannels)

            def output():
                # Only offer the CLI's OpenAI page during this login. Discard all other output.
                while proc.canReadLine():
                    line = bytes(proc.readLine(8192))
                    if self.login is proc and self.login_url is None:
                        page = login_page(line)
                        if page:
                            self.login_url = page
                            self.refresh_accounts()
                if proc.bytesAvailable() > 8192:
                    proc.readAll()

            def ended(*_):
                if self.login is not proc:
                    return
                timer.stop()
                self.login_url = None
                ok = (
                    proc.error() == QProcess.UnknownError
                    and proc.exitStatus() == QProcess.NormalExit
                    and proc.exitCode() == 0
                )
                self.check_accounts(ok, note="" if ok else "Codex could not finish signing in. Try again.")

            proc.readyReadStandardOutput.connect(output)
            proc.finished.connect(ended)
            proc.errorOccurred.connect(lambda err: ended() if err == QProcess.FailedToStart else None)
            timer = QTimer(proc, singleShot=True)
            timer.timeout.connect(
                lambda: (
                    self.cancel_login("Sign-in timed out.")
                    if self.login is proc and proc.state() != QProcess.NotRunning
                    else None
                )
            )
            timer.start(180000)
            self.login_note = "Finish signing in in your browser."
            self.refresh_accounts()
            proc.start(path, ["login"])

        Job(self, lambda: accounts.find(accounts.CLIS[0]), start).start()

    def wallet_result(self, ok):
        self.wallet_failed = not ok
        if self.wallet_ui and not self.wallet_busy:
            self.wallet_ui()

    def models(self):
        self.brain()
        f = self.group("API keys")
        key = picker(KEYS, getattr(self, "account", "openai"), lambda _: reset())
        f.addRow("Key", key)
        draft = QLineEdit(placeholderText="Paste the key")
        draft.setEchoMode(QLineEdit.Password)
        failed = label("Could not access Secret Service. Unlock your wallet and try again.")
        saved = row(
            label("Saved in Secret Service"),
            button("Replace", lambda: reset(True)),
            button("Remove", lambda: save(True)),
        )

        def save(remove=False):
            if self.wallet_busy:
                return
            vendor = key.currentData()
            value = draft.text().strip()
            if not remove and not value:
                return
            self.wallet_busy = True
            draft.clear()
            f.parentWidget().setEnabled(False)
            if remove:
                if (
                    QMessageBox.question(
                        self,
                        "Freefall",
                        f"Remove {KEYS[vendor]} from Secret Service?",
                        QMessageBox.Yes | QMessageBox.Cancel,
                        QMessageBox.Cancel,
                    )
                    != QMessageBox.Yes
                ):
                    self.wallet_busy = False
                    if self.wallet_ui:
                        self.wallet_ui()
                    return

            def done(ok):
                self.wallet_busy = False
                if ok:
                    (self.p.saved.discard if remove else self.p.saved.add)(vendor)
                    if not remove and self.p["provider"] == "fake":
                        self.p.select(vendor)
                    self.changed()
                self.wallet_failed = not ok
                if self.wallet_ui:
                    self.wallet_ui(finished=True)

            Job(self, lambda: secret(KEYS[vendor], None if remove else value, remove=remove), done).start()

        submit = button("Save", save)
        draft.textChanged.connect(lambda text: submit.setEnabled(bool(text.strip())))
        editing = row(draft, submit)

        replacing = False

        def reset(replace=False):
            nonlocal replacing
            replacing = replace
            self.account = key.currentData()
            draft.clear()
            submit.setEnabled(False)
            refresh()

        def refresh(finished=False):
            nonlocal replacing
            if finished:
                replacing = False
            f.parentWidget().setEnabled(not self.wallet_busy)
            failed.setVisible(self.wallet_failed)
            stored = key.currentData() in self.p.saved and not replacing and not draft.text()
            saved.setVisible(stored)
            editing.setVisible(not stored)

        f.addRow(saved)
        f.addRow(editing)
        f.addRow(failed)
        self.wallet_ui = refresh
        reset()
        f.addRow(
            label(
                "Keys are stored in Secret Service. Freefall passes model and recognition keys to the brain it starts. If you select OpenAI for spoken replies, the panel also uses your OpenAI key directly, even with a separate brain. Saving a key or changing the model restarts that brain."
            )
        )

    def about(self):
        f = self.group("Freefall")
        f.addRow(label("Freefall " + __version__))
        f.addRow(label("Open-source voice-and-screen computer-use agent"))

    def speech_models(self):
        from freefall.audio import local_speech

        f = self.group("Speech recognition")
        ready = {k for k in local_speech.MODELS if local_speech.installed(k)}
        selected = self.p["speech_model"]
        choices = {
            "": "Local Whisper server" if self.p["voice_local"] else "Brain default (may use cloud)",
            **{k: k for k in local_speech.MODELS if k in ready or k == selected},
        }
        if selected and selected not in local_speech.MODELS:
            choices[selected] = "Unknown model"
        f.addRow("Understand speech with", picker(choices, selected, lambda v: self.set("speech_model", v, True)))
        f.addRow(
            label(
                "On-device speech keeps voice on this computer. The text still goes to your model. Live is off while a local model is in use."
                if self.p.voice_local
                else "Download a model from Hugging Face to transcribe here without a key."
            )
        )
        f = self.group("Models on this computer")
        available = local_speech.python_supported() and local_speech.runtime_available()
        if selected:
            if selected not in local_speech.MODELS:
                f.addRow(label("Unknown speech model. Choose a supported model."))
            elif selected not in ready:
                f.addRow(label(f"{selected} is missing or incomplete. Download it again. Live stays off."))
            elif available:
                f.addRow(
                    label(
                        f"{selected} is installed and ready for local recognition. It takes precedence over the server switch."
                    )
                )
                if local_speech.language_fallback(selected, self.p["language"]) is not None:
                    f.addRow(label("This model uses its default language. Choose Whisper for automatic detection."))
        if not available:
            f.addRow(label("On-device speech needs Python 3.12 or 3.13 with the local-stt extra."))
        for spec, model in local_speech.MODELS.items():
            size = sum(file[1] for file in model.files.values()) // 1_000_000
            action = "remove" if spec in ready else "install"
            if self.download and self.downloading == spec:
                control = button("Cancel", self.download.terminate)
                self.progress = label()
                f.addRow(spec, row(self.progress, control))
            else:
                control = button(
                    "Remove" if spec in ready else "Download", lambda s=spec, a=action: self.manage_model(s, a)
                )
                control.setEnabled(not self.download and (available or spec in ready))
                f.addRow(f"{spec} ({size} MB)", control)
        if self.model_error:
            f.addRow(label(self.model_error))

    def manage_model(self, spec, action):
        self.model_error = ""
        self.downloading = spec
        proc = self.download = QProcess(self)
        proc.setProcessEnvironment(environment(clean_env()))
        proc.setStandardErrorFile(QProcess.nullDevice())

        def progress():
            while proc.canReadLine():
                line = bytes(proc.readLine()).decode(errors="replace").strip()
                if line.startswith("progress ") and isValid(self.progress):
                    self.progress.setText(f"{float(line.split()[1]):.0%}")

        def done(*_):
            if self.download is not proc:
                return
            self.download = None
            if proc.error() != QProcess.UnknownError or proc.exitCode() != 0:
                if proc.exitCode() != 143:
                    self.model_error = "Could not update the speech model. Try again."
            elif action == "install":
                self.set("speech_model", spec)
            elif self.p["speech_model"] == spec:
                # Removing weights is not consent to upload the next recording.
                self.p.set("voice_local", True)
                self.set("speech_model", "")
            proc.deleteLater()
            self.render()

        proc.readyReadStandardOutput.connect(progress)
        proc.finished.connect(done)
        proc.errorOccurred.connect(done)
        self.render()
        proc.start(sys.executable, ["-I", "-m", "freefall.cli", "speech-model", action, spec])


class NotesEditor(QWidget):
    """Use the CLI store. A stale selection can never edit another line."""

    def __init__(self, store, choices):
        super().__init__()
        self.store = store
        self.store.blocking = False  # Never stall Stop while the CLI holds the lock.
        self.choices = choices
        layout = QVBoxLayout(self)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.addWidget(
            label(
                "The selected model may receive notes matching the verified executable. Private mode uses the shared app even when another app is in front. Whole-screen sharing uses the active app. Avoid secrets."
            )
        )
        self.rows = QListWidget()
        self.rows.setAccessibleName("Saved application instructions")
        self.rows.setWordWrap(True)
        layout.addWidget(self.rows)
        self.app = QComboBox(editable=True)
        self.app.setAccessibleName("Exact executable name")
        self.app.setInsertPolicy(QComboBox.NoInsert)
        self.app.setCompleter(None)  # Tab must preserve case and exact names.
        self.app.lineEdit().setPlaceholderText("Executable name, for example kate")
        layout.addWidget(self.app)
        self.line = QLineEdit(placeholderText="One instruction")
        self.line.setAccessibleName("Application instruction")
        layout.addWidget(self.line)
        self.add = button("Add", self.append)
        self.edit = button("Save edit", lambda: self.replace(self.line.text()))
        self.remove = button("Remove", lambda: self.replace(None))
        self.clear = button("Remove all…", self.remove_all)
        layout.addWidget(row(self.add, self.edit, self.remove))
        layout.addWidget(row(button("Refresh", self.refresh), None, self.clear))
        self.message = label()
        layout.addWidget(self.message)
        self.rows.currentItemChanged.connect(self.select)
        self.app.currentTextChanged.connect(self.enable_edit)
        self.refresh()

    def refresh(self):
        self.message.clear()
        self.rows.clear()
        self.app.clear()
        self.line.clear()
        self.clear.setEnabled(False)
        self.enable_edit()
        try:
            apps = self.store.all()
        except (OSError, ValueError) as exc:
            self.message.setText(str(exc))
            return
        self.app.addItems(sorted(set(self.choices).union(apps), key=str.casefold))
        self.app.setCurrentIndex(-1)
        for name, lines in sorted(apps.items()):
            for line in lines:
                item = QListWidgetItem(f"{name} — {line}")
                item.setData(Qt.UserRole, (name, line))
                self.rows.addItem(item)
        self.clear.setEnabled(bool(apps))
        if not apps:
            self.message.setText("No application instructions yet.")

    def select(self, item):
        if item:
            name, line = item.data(Qt.UserRole)
            self.app.setCurrentText(name)
            self.line.setText(line)
        self.enable_edit()

    def enable_edit(self):
        item = self.rows.currentItem()
        enabled = bool(item and item.data(Qt.UserRole)[0] == self.app.currentText())
        self.edit.setEnabled(enabled)
        self.remove.setEnabled(enabled)

    def change(self, operation):
        try:
            operation()
        except (OSError, ValueError) as exc:
            self.message.setText(str(exc))
            return
        self.refresh()

    def append(self):
        self.change(lambda: self.store.add(self.app.currentText(), self.line.text(), exact=True))

    def replace(self, replacement):
        name, old = self.rows.currentItem().data(Qt.UserRole)
        self.change(lambda: self.store.edit(name, old, replacement))

    def remove_all(self):
        if (
            QMessageBox.question(
                self,
                "Remove all application instructions?",
                "This removes every saved note from Freefall and the CLI.",
                QMessageBox.Yes | QMessageBox.No,
                QMessageBox.No,
            )
            == QMessageBox.Yes
        ):
            self.change(self.store.clear)
