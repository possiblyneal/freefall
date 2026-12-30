"""One Qt 6 entry on the test's Xvfb. Report the widget's text, not the AT-SPI reply."""

import json
import os
import sys
from pathlib import Path

from PyQt6.QtCore import Qt, qVersion
from PyQt6.QtWidgets import QApplication, QLineEdit, QPushButton, QScrollBar, QVBoxLayout, QWidget


def main():
    status = Path(sys.argv[1])
    app = QApplication(["freefall-qt"])
    entry = QLineEdit()
    entry.setAccessibleName("Name")
    window = QWidget()
    layout = QVBoxLayout(window)
    button = QPushButton("Press me")
    bar = QScrollBar(Qt.Orientation.Horizontal)
    bar.setRange(0, 100)
    pressed = 0
    for widget in (entry, button, bar):
        layout.addWidget(widget)
    window.move(850, 100)  # Beside the two GTK fixtures.

    def save():
        tmp = status.with_suffix(".tmp")
        tmp.write_text(
            json.dumps({"pid": os.getpid(), "name": entry.text(), "pressed": pressed, "range": bar.value()}),
            encoding="utf-8",
        )
        tmp.replace(status)

    entry.textChanged.connect(save)

    def click():
        nonlocal pressed
        pressed += 1
        save()

    button.clicked.connect(click)
    bar.valueChanged.connect(save)
    window.show()
    save()
    print(f"Qt {qVersion()} QLineEdit ready", flush=True)
    return app.exec()


if __name__ == "__main__":
    sys.exit(main())
