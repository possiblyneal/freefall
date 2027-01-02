"""The one-run grant stays plain text and requires an explicit Yes."""

import os

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
pytest.importorskip("PySide6")
from PySide6.QtCore import Qt, QTimer
from PySide6.QtWidgets import QApplication, QMessageBox

from freefall_desktop.window_consent import ask


@pytest.mark.parametrize("button", [QMessageBox.Cancel, QMessageBox.Yes])
def test_window_session_requires_explicit_approval(button):
    app = QApplication.instance() or QApplication([])
    observed = []

    def choose():
        box = app.activeModalWidget()
        observed.append((box.textFormat(), box.text(), box.defaultButton() == box.button(QMessageBox.Cancel)))
        box.button(button).click()

    QTimer.singleShot(0, choose)
    assert ask("<b>recipient</b>") == (button == QMessageBox.Yes)
    assert observed == [(Qt.PlainText, "<b>recipient</b>", True)]
