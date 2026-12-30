"""Opt-in reply playback. Live stays text-only."""

import json
from collections import deque

from PySide6.QtCore import QObject, QProcess, Signal, Slot, QUrl, QTimer
from PySide6.QtNetwork import QNetworkAccessManager, QNetworkRequest, QNetworkProxy, QNetworkReply

from freefall.audio.languages import LANGUAGES
from .config import clean_env, secret
from .runtime import Job, environment

PLAYBACK_MS = 600_000
ESPEAK = "/usr/bin/espeak-ng"
PACAT = "/usr/bin/pacat"
TEST_REPLY = "Hi, I'm Freefall. Hold the talk keys and tell me what to do."
SYSTEM = {("cmn" if k == "zh" else k): name for k, name in LANGUAGES.items()}
CLOUD = {v: v.capitalize() for v in "alloy ash coral echo fable nova onyx sage shimmer".split()}


class Speech(QObject):
    status = Signal(str)

    def __init__(self, parent, prefs):
        super().__init__(parent)
        self.p = prefs
        self.pending = deque()
        self.seen = deque(maxlen=256)
        self.process = self.lookup = self.reply = self.network = None
        self.recording = False
        self.watchdog = QTimer(self, singleShot=True)
        self.watchdog.timeout.connect(self.expire)

    @property
    def busy(self):
        return self.process is not None or self.lookup is not None or self.reply is not None

    def stop(self):
        self.pending.clear()
        self.stop_current()

    def expire(self):
        self.stop_current()
        self.status.emit("Speech timed out.")
        self.advance()

    def stop_current(self):
        self.watchdog.stop()
        if self.lookup:
            self.lookup.requestInterruption()
            self.lookup = None
        self.abort_request()
        proc, self.process = self.process, None
        if proc:
            proc.kill()
            proc.waitForFinished(100)
            proc.deleteLater()

    def abort_request(self):
        reply, self.reply = self.reply, None
        if reply:
            reply.abort()
            reply.deleteLater()

    def microphone(self, on):
        self.recording = on
        if on:
            self.stop()

    def preview(self):
        self.stop()
        if self.recording:
            self.status.emit("Stop recording before testing a voice.")
        elif self.p["speak"]:
            self.pending.append(TEST_REPLY)
            self.advance()

    def answer(self, event):
        identity = event.get("id")
        if identity:
            if identity in self.seen:
                return
            self.seen.append(identity)
        text = (event.get("data") or event).get("text", "").strip()
        if text and self.p["speak"] and not self.recording:
            self.pending.append(text)
            self.advance()

    def advance(self):
        if self.busy or not self.pending:
            return
        self.watchdog.start(PLAYBACK_MS)
        self.status.emit("")
        self.text = self.pending.popleft()
        self.speed = round(2 ** (max(0, min(100, self.p["voice_rate"])) / 50 - 1), 2)
        voice = self.p["voice_name"]
        if self.p["voice_engine"] == "openai":
            self.voice = voice if voice in CLOUD else "alloy"
            self.lookup = Job(self, lambda: secret("OPENAI_API_KEY"), self.hosted)
            self.lookup.start()
        else:
            self.local(voice)

    def local(self, voice=""):
        args = ["--stdin", "-b", "1", "-s", str(round(175 * self.speed))]
        if voice in SYSTEM:
            args += ["-v", voice]
        proc = self.player(ESPEAK, args)
        proc.write(self.text.encode())
        proc.closeWriteChannel()

    def player(self, program, args):
        proc = self.process = QProcess(self)
        proc.setProcessEnvironment(environment(clean_env()))
        proc.setStandardErrorFile(QProcess.nullDevice())
        proc.setStandardOutputFile(QProcess.nullDevice())

        def done(ok):
            if proc is not self.process:
                return
            self.process = None
            proc.deleteLater()
            if program == PACAT and proc.error() == QProcess.FailedToStart:
                self.abort_request()
                self.status.emit("Audio player unavailable. Using the system voice.")
                self.local()
                return
            self.watchdog.stop()
            if not ok or self.reply:
                self.abort_request()
                self.status.emit("Speech unavailable. Check eSpeak NG, pacat and Plasma Sound settings.")
            self.advance()

        proc.errorOccurred.connect(lambda _: done(False))
        proc.finished.connect(lambda code, status: done(code == 0 and status == QProcess.NormalExit))
        proc.start(program, args)
        return proc

    @Slot(object)
    def hosted(self, key):
        if self.sender() is not self.lookup or not self.lookup:
            return
        self.lookup = None
        if not key:
            self.status.emit("OpenAI key unavailable. Using the system voice.")
            self.local()
            return
        if not self.network:
            self.network = QNetworkAccessManager(self)
            self.network.setProxy(QNetworkProxy(QNetworkProxy.NoProxy))
        request = QNetworkRequest(QUrl("https://api.openai.com/v1/audio/speech"))
        request.setAttribute(QNetworkRequest.RedirectPolicyAttribute, QNetworkRequest.ManualRedirectPolicy)
        request.setTransferTimeout(20000)
        request.setRawHeader(b"Authorization", b"Bearer " + key.encode())
        request.setRawHeader(b"Content-Type", b"application/json")
        body = dict(
            model="gpt-4o-mini-tts", voice=self.voice, speed=self.speed, input=self.text[:4000], response_format="pcm"
        )
        reply = self.reply = self.network.post(request, json.dumps(body).encode())
        reply.readyRead.connect(self.stream)
        reply.finished.connect(self.finished)

    def stream(self):
        reply = self.reply
        if not reply or self.sender() is not reply or reply.attribute(QNetworkRequest.HttpStatusCodeAttribute) != 200:
            return
        if not self.process:
            self.player(PACAT, ["--playback", "--raw", "--format=s16le", "--rate=24000", "--channels=1"])
        self.process.write(reply.readAll())

    def finished(self):
        if not self.reply or self.sender() is not self.reply:
            return
        reply, self.reply = self.reply, None
        reply.deleteLater()
        if not self.process:
            self.status.emit("OpenAI speech unavailable. Using the system voice.")
            self.local()
        else:
            if reply.error() != QNetworkReply.NoError:
                self.status.emit("OpenAI speech interrupted.")
            self.process.closeWriteChannel()
