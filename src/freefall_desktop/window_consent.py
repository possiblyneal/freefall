"""One invocation, one Private Background grant. The client owns its lifetime."""

import sys

from PySide6.QtCore import Qt
from PySide6.QtWidgets import QApplication, QMessageBox


def ask(message):
    dialog = QMessageBox()
    dialog.setWindowTitle("Freefall — Private window session")
    dialog.setTextFormat(Qt.PlainText)
    dialog.setText(message)
    dialog.setStandardButtons(QMessageBox.Yes | QMessageBox.Cancel)
    dialog.setDefaultButton(QMessageBox.Cancel)
    return dialog.exec() == QMessageBox.Yes


if __name__ == "__main__":
    app = QApplication([])
    sys.exit(0 if ask(sys.stdin.read()) else 1)
