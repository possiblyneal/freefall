"""Freefall for Plasma. A second launch reopens the existing command box."""

import os
import sys
from pathlib import Path

from PySide6.QtCore import QLockFile, QStandardPaths, QTimer, Qt
from PySide6.QtGui import QIcon
from PySide6.QtNetwork import QLocalServer, QLocalSocket
from PySide6.QtWidgets import QApplication, QMenu, QSystemTrayIcon, QMessageBox

from .config import Preferences, discover, microphones
from .panel import Panel, ConfirmPill
from .runtime import Runtime, Job
from .settings import Settings


class Desktop:
    def __init__(self, app):
        self.app = app
        self.p = Preferences()
        self.runtime = Runtime(app, self.p)
        self.settings = Settings(self.p, self.changed, self.connect, self.runtime.speech)
        self.panel = Panel(self.p, self.runtime, self.settings.open_page, self.changed, self.connect)
        self.runtime.wallet.connect(self.settings.wallet_result)
        self.menu = QMenu()
        self.tray = QSystemTrayIcon(app.windowIcon(), app)
        self.tray.setToolTip("Freefall")
        for title, icon, action in [
            ("Open the command box", "edit-find", self.panel.present),
            ("Stop", "process-stop", self.panel.stop),
            ("History", "view-history", self.panel.history.show),
            ("Settings", "configure", lambda: self.settings.open_page()),
            ("Quit", "application-exit", app.quit),
        ]:
            self.menu.addAction(QIcon.fromTheme(icon), title, action)
        self.tray.setContextMenu(self.menu)
        self.tray.activated.connect(self.activate)
        self.tray.show()
        self.starting = True
        self.prompt = None
        self.restart = QTimer(app, interval=200, singleShot=True)
        self.restart.timeout.connect(self.connect)
        app.aboutToQuit.connect(self.close)
        self.panel.state("Connecting")
        self.panel.present()
        Job(self.runtime, lambda: (discover(), microphones()), self.initial).start()

    def activate(self, reason):
        if reason == QSystemTrayIcon.Trigger:
            if self.panel.isVisible() and self.panel.isActiveWindow():
                self.panel.hide()
            else:
                self.panel.present()

    def initial(self, result):
        if result:
            (self.p.saved, states, spec), self.p.devices = result
            if not self.settings.account_request:
                self.p.accounts = states
            self.settings.refresh_accounts()
            if not self.settings.account_request and not self.p.store.contains("provider"):
                self.p.select(*spec.split(":", 1))
        if not self.p["chosen"] and not self.p["drive_step"] and not self.p["drive_consent"] and ConfirmPill:
            self.p.set("drive_step", True)
            box = QMessageBox()
            box.setWindowTitle("Freefall")
            box.setText("Freefall works in Drive")
            box.setInformativeText(
                "It uses your real mouse and keyboard while it acts.\nWhile it acts, its pill with Stop stays on screen.\nUse Stop or the Plasma stop shortcut to stop it.\nBackground opens apps, folders and links without moving your pointer. Other actions need a verified Private app."
            )
            drive = box.addButton("Use Drive", QMessageBox.ActionRole)
            background = box.addButton("Use Background instead", QMessageBox.RejectRole)
            box.setDefaultButton(background)
            box.exec()
            if box.clickedButton() is drive:
                self.p.set("drive_consent", True)
                self.p.set("mode", "drive")
            else:
                self.p.set("mode", "background")
        self.starting = False
        self.panel.refresh()
        self.connect()

    def changed(self):
        self.disconnect()
        self.panel.refresh()
        self.restart.start()

    def disconnect(self):
        if self.prompt:
            self.prompt.reject()
        self.panel.connected = False
        self.panel.reset_task()
        self.runtime.shutdown()

    def connect(self):
        if self.starting or self.prompt:
            return
        self.restart.stop()
        p = self.p
        panel = self.panel
        if panel.connected or self.runtime.worker or self.runtime.brain:
            self.disconnect()
        if p["private"] and not p["app"].strip():
            panel.receive(dict(type="failure", message="Pick an app to share in Settings > Privacy."))
            self.settings.open_page("Privacy")
            return
        if p.mode == "drive" and not ConfirmPill:
            panel.receive(dict(type="failure", message="Drive needs the Freefall control widgets."))
            return
        summary = p.consent_summary()
        if p["share"] != summary:
            dialog = self.prompt = QMessageBox()
            dialog.setWindowTitle("Freefall")
            dialog.setTextFormat(Qt.PlainText)
            dialog.setText("Before Freefall starts")
            dialog.setInformativeText(summary)
            understand = dialog.addButton("I understand", QMessageBox.AcceptRole)
            private = dialog.addButton(
                "Share the whole screen" if p["private"] else "Use Private mode instead", QMessageBox.ActionRole
            )
            dialog.setDefaultButton(dialog.addButton(QMessageBox.Cancel))
            generation = self.runtime.generation
            dialog.exec()
            self.prompt = None
            if generation != self.runtime.generation or summary != p.consent_summary():
                return
            if dialog.clickedButton() is private:
                p.set("private", not p["private"])
                if not p["private"]:
                    self.changed()
                    return
                self.settings.open_page("Privacy")
            if dialog.clickedButton() is not understand:
                panel.reset_task()
                panel.retry_button.show()
                return
            p.set("share", summary)
        panel.state("Connecting")
        panel.message.clear()
        panel.retry_button.hide()
        self.runtime.launch()

    def close(self):
        self.restart.stop()
        self.disconnect()
        if self.settings.login:
            self.settings.cancel_login(closing=True)
        proc = self.settings.download
        if proc:
            proc.terminate()
            if not proc.waitForFinished(1000):
                proc.kill()
                proc.waitForFinished(1000)
        jobs = self.runtime.findChildren(Job) + self.settings.findChildren(Job)
        for job in jobs:
            job.requestInterruption()
        for job in jobs:
            job.wait()
        self.tray.hide()


def main():
    os.umask(0o077)
    app = QApplication(sys.argv[:1])
    app.setApplicationName("Freefall")
    app.setDesktopFileName("ai.freefall.app")
    app.setWindowIcon(
        QIcon.fromTheme(
            "ai.freefall.app", QIcon(str(Path(sys.prefix) / "share/icons/hicolor/256x256/apps/ai.freefall.app.png"))
        )
    )
    app.setQuitOnLastWindowClosed(False)
    root = QStandardPaths.writableLocation(QStandardPaths.RuntimeLocation)
    if not root:
        return 1
    path = root + "/ai.freefall.app"
    lock = QLockFile(path + ".lock")
    lock.setStaleLockTime(0)
    if not lock.tryLock(0):
        peer = QLocalSocket()
        peer.connectToServer(path)
        return 0 if peer.waitForConnected(1000) else 1
    QLocalServer.removeServer(path)
    server = QLocalServer()
    server.setSocketOptions(QLocalServer.UserAccessOption)
    if not server.listen(path):
        return 1
    desktop = Desktop(app)

    def reopen():
        server.nextPendingConnection().deleteLater()
        desktop.panel.present()

    server.newConnection.connect(reopen)
    return app.exec()


if __name__ == "__main__":
    sys.exit(main())
