"""One owned local brain and one existing freefall-linux session process."""

import json
import re
import secrets
import socket
import sys
from pathlib import Path

from PySide6.QtCore import QObject, QProcess, QProcessEnvironment, QTimer, Signal, QThread
from PySide6.QtWidgets import QApplication, QInputDialog

from .config import KEYS, clean_env, remote_url


def drive_output(screens):
    if len(screens) < 2:
        return None
    names = [screen.name() for screen in screens]
    if not all(names) or len(set(names)) != len(names):
        raise ValueError("Cannot identify the displays. Check Plasma Display Configuration.")
    labels = []
    for screen in screens:
        rect = screen.geometry()
        labels.append(f"{screen.name()}  ·  {rect.width()} × {rect.height()}  ({rect.x()}, {rect.y()})")
    selected, ok = QInputDialog.getItem(
        None,
        "Share a display with Drive",
        "KDE grants remote control across the desktop. Freefall reads and acts on one display.\nChoose the display to share.",
        labels,
        0,
        False,
    )
    if not ok:
        raise ValueError("Display sharing cancelled.")
    return names[labels.index(selected)]


class Job(QThread):
    result = Signal(object)

    def __init__(self, parent, work, callback):
        super().__init__(parent)
        self.work = work
        self.result.connect(callback)
        self.finished.connect(self.deleteLater)

    def run(self):
        try:
            value = self.work()
        except Exception:
            value = None
        self.work = None
        self.result.emit(value)


def environment(values):
    env = QProcessEnvironment()
    for k, v in values.items():
        env.insert(k, v)
    return env


def endpoint(url, auto):
    if remote_url(url):
        if auto:
            raise ValueError("Turn off automatic startup before using a remote brain.")
        return None
    match = re.fullmatch(r"ws://(?:localhost|127\.0\.0\.1):(\d{1,5})/v1/session", url)
    if not match or not 1 <= int(match[1]) <= 65535:
        raise ValueError("Use ws://127.0.0.1:8765/v1/session or wss://host/v1/session with automatic startup off.")
    port = int(match[1])
    if not auto:
        return port
    for candidate in range(port, min(port + 11, 65536)):
        with socket.socket() as s:
            try:
                s.bind(("127.0.0.1", candidate))
                return candidate
            except OSError:
                continue
    raise ValueError("The brain's ports are in use. Quit the other Freefall and try again.")


class Runtime(QObject):
    event = Signal(dict)
    wallet = Signal(bool)

    def __init__(self, parent, prefs, client=None):
        super().__init__(parent)
        self.prefs = prefs
        from .speech import Speech

        self.speech = Speech(self, prefs)
        self.client = client or str(Path(sys.executable).with_name("freefall-linux"))
        self.worker = self.brain = None
        self.generation = 0
        self.reason = ""
        self.timer = QTimer(self, interval=100)
        self.timer.timeout.connect(self.poll)

    def launch(self):
        self.shutdown()
        p = self.prefs
        generation = self.generation
        try:
            self.start = p.start()
            if self.start["mode"] == "guide":
                self.start["guide_layer"] = getattr(self, "guide_supported", lambda: False)()
            if self.start["mode"] == "drive" and not self.start["private"]:
                output = drive_output(QApplication.screens())
                if generation != self.generation:
                    return
                self.start["drive_output"] = output
            self.port = endpoint(p["brain"], p["auto"])
        except ValueError as e:
            if generation == self.generation:
                self.fail(str(e))
            return
        self.url = p["brain"] if self.port is None else f"ws://127.0.0.1:{self.port}/v1/session"
        self.owner = {}
        if not p["auto"]:
            self.run_client()
            return
        self.owner = {"FREEFALL_OWNER_TOKEN": secrets.token_hex(32), "FREEFALL_OWNER_BRAIN": self.url}
        n = self.generation
        Job(self, p.keys, lambda keys: self.run_brain(keys) if n == self.generation else None).start()

    def process(self, owner):
        proc = QProcess(self)
        proc.setProcessEnvironment(environment(clean_env() | owner))
        proc.setStandardErrorFile(QProcess.nullDevice())
        proc.errorOccurred.connect(lambda _: self.exited(proc))
        proc.finished.connect(lambda *_: self.exited(proc))
        return proc

    def exited(self, proc):
        if proc is self.worker:
            self.read(proc)
        if proc is self.worker or proc is self.brain:
            self.fail(
                "The brain stopped. Try again."
                if proc is self.brain
                else self.reason or "The Linux session stopped. Check the client installation and sharing permissions."
            )

    def run_brain(self, keys):
        p = self.prefs
        if keys is None:
            self.wallet.emit(False)
            if p["provider"] in KEYS:
                self.fail("Could not read Secret Service. Unlock your wallet and try again.")
                return
            # Local, Demo and CLI accounts can work without voice credentials.
            keys = {}
        else:
            for vendor in p.key_vendors():
                (p.saved.add if KEYS[vendor] in keys else p.saved.discard)(vendor)
            self.wallet.emit(True)
        args = [
            "-I",
            "-m",
            "freefall.cli",
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            str(self.port),
            "--app-provider",
            p["provider"] + ":" + p.model,
        ]
        if p["speech_model"]:
            args += ["--stt", p["speech_model"]]
        elif p["voice_local"]:
            args += ["--stt", "whisper-local"]
        if p["language"]:
            args += ["--stt-language", p["language"]]
        self.brain = self.process(
            self.owner | keys | {"FREEFALL_APP_KEYS": ",".join(sorted(keys)), "FREEFALL_EXIT_WITH_APP": "1"}
        )
        self.brain.setStandardOutputFile(QProcess.nullDevice())
        self.brain.start(sys.executable, args)
        self.remaining = 100
        self.timer.start()

    def poll(self):
        with socket.socket() as probe:
            probe.settimeout(0.05)
            if probe.connect_ex(("127.0.0.1", self.port)) == 0:
                self.timer.stop()
                self.run_client()
                return
        self.remaining -= 1
        if self.remaining <= 0:
            self.fail("The brain did not answer in time, so nothing was sent to it.")

    def run_client(self):
        self.reason = ""
        proc = self.worker = self.process(self.owner)
        proc.readyReadStandardOutput.connect(lambda: self.read(proc))
        proc.start(self.client, ["desktop", "--brain", self.url])
        self.send(**self.start)

    def send(self, type, **fields):
        if type in ("text", "ptt", "cancel", "stop", "live", "insert"):
            self.speech.stop()
        if self.worker:
            return self.worker.write((json.dumps(dict(type=type, **fields)) + "\n").encode()) >= 0
        return False

    def read(self, proc):
        while proc is self.worker and proc.canReadLine():
            try:
                event = json.loads(bytes(proc.readLine()))
                if not isinstance(event, dict) or not isinstance(event.get("type"), str):
                    raise ValueError
            except ValueError:
                self.fail("The Linux client returned an invalid event.")
                return
            if event["type"] in ("error", "stopped", "failure"):
                self.reason = event.get("message") or self.reason
            elif event["type"] in ("ready", "reconnected", "task.updated"):
                self.reason = ""
            self.event.emit(event)

    def fail(self, message):
        self.shutdown()
        self.event.emit(dict(type="failure", message=message))

    def shutdown(self):
        self.speech.stop()
        self.speech.microphone(False)
        self.timer.stop()
        self.generation += 1
        self.send("stop")
        children = self.worker, self.brain
        self.worker = self.brain = None
        self.owner = {}
        for proc in children:
            if proc:
                proc.closeWriteChannel()
                if not proc.waitForFinished(1000):
                    proc.kill()
                    proc.waitForFinished(1000)
                proc.deleteLater()
