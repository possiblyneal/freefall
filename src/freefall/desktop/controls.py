"""Native overlay controls. The desktop owns placement and the session owns the reply."""

import math
from time import monotonic
from collections.abc import Callable

from PySide6.QtCore import QEvent, QRectF, Qt, QTimer
from PySide6.QtGui import QIcon, QKeySequence, QPainter, QPen, QShortcut
from PySide6.QtWidgets import QDialogButtonBox, QHBoxLayout, QLabel, QPushButton, QWidget


class StopButton(QPushButton):
    def __init__(self, stop: Callable[[], None], parent=None):
        super().__init__(QIcon.fromTheme("process-stop"), "Stop", parent)
        self.setAccessibleName("Stop Freefall")
        self.setAutoDefault(False)
        self.clicked.connect(stop)


class _Ring(QLabel):
    def paintEvent(self, event):
        p = QPainter(self)
        p.setRenderHint(QPainter.RenderHint.Antialiasing)
        pen = QPen(self.palette().highlight(), 2)
        pen.setCapStyle(Qt.PenCapStyle.RoundCap)
        p.setPen(pen)
        p.drawArc(QRectF(self.rect()).adjusted(2, 2, -2, -2), 90 * 16, -round(360 * 16 * self.fraction))
        p.end()
        super().paintEvent(event)


class ConfirmPill(QWidget):
    """One decision. Hover pauses the countdown, never the brain's own deadline."""

    def __init__(
        self,
        request_id: str,
        summary: str,
        countdown_s: float,
        reply: Callable[[str, bool], None],
        parent=None,
        *,
        limit=10.0,
    ):
        super().__init__(parent)
        self._reply = reply
        self._id = request_id
        cap = min(10, limit) if math.isfinite(limit) and limit > 0 else 10
        self._total = max(1, min(cap, countdown_s)) if math.isfinite(countdown_s) and countdown_s > 0 else max(1, cap)
        self._start = self._hover = self._rest = None
        self._paused = 0.0
        self._remaining = self._total
        self.setAccessibleName(f"Freefall wants to {summary.lower()} in {math.ceil(self._total)} seconds")
        row = QHBoxLayout(self)
        row.setContentsMargins(6, 0, 6, 0)
        self.ring = _Ring(self)
        self.ring.setAlignment(Qt.AlignmentFlag.AlignCenter)
        size = max(self.fontMetrics().height(), self.fontMetrics().horizontalAdvance("10")) + 10
        self.ring.setFixedSize(size, size)
        self.ring.fraction = 1
        label = QLabel(self)
        label.setTextFormat(Qt.TextFormat.PlainText)
        label.setText(summary)
        label.setWordWrap(True)
        self.time_label = QLabel(self)
        self.buttons = QDialogButtonBox(self)
        self.cancel_button = self.buttons.addButton("Cancel", QDialogButtonBox.ButtonRole.RejectRole)
        self.cancel_button.setIcon(QIcon.fromTheme("dialog-cancel"))
        self.now = self.buttons.addButton("Now", QDialogButtonBox.ButtonRole.AcceptRole)
        self.now.setAccessibleName("Do it now")
        self.now.setAccessibleDescription("Rest the pointer here, then click to approve. Esc cancels.")
        for button in (self.now, self.cancel_button):
            button.setAutoDefault(False)
            button.setDefault(False)
        self.now.setEnabled(False)
        self._pressed = False
        self.cancel_button.clicked.connect(self.cancel)
        self.setFocusProxy(self.cancel_button)
        self.escape = QShortcut(QKeySequence(Qt.Key.Key_Escape), self)
        self.escape.activated.connect(self.cancel)
        for widget in (self.ring, label, self.time_label, self.buttons):
            row.addWidget(widget)
        for widget in [self, *self.findChildren(QWidget)]:
            widget.setMouseTracking(True)
            widget.installEventFilter(self)
        self.timer = QTimer(self)
        self.timer.timeout.connect(self._tick)

    def showEvent(self, event):
        if self._start is None and self._reply:
            self._start = monotonic()
            self.timer.start(33)
            self._tick()
        super().showEvent(event)

    def hideEvent(self, event):
        self.cancel()
        super().hideEvent(event)

    def eventFilter(self, obj, event):
        if obj is self.now:
            if event.type() in (QEvent.Type.MouseButtonPress, QEvent.Type.MouseButtonRelease):
                down = event.type() == QEvent.Type.MouseButtonPress
                genuine = (
                    event.spontaneous()
                    and event.source() == Qt.MouseEventSource.MouseEventNotSynthesized
                    and event.button() == Qt.MouseButton.LeftButton
                    and obj.rect().contains(event.position().toPoint())
                )
                self._gesture(down, genuine)
                return True
        if event.type() == QEvent.Type.MouseMove and self._hover is not None:
            # A window appearing under a stationary cursor cannot arm Now.
            if not event.spontaneous() or event.source() != Qt.MouseEventSource.MouseEventNotSynthesized:
                self._rest = None
            elif self._rest is None:
                self._rest = monotonic()
        return False

    def enterEvent(self, event):
        if self._hover is None:
            self._hover = monotonic()
        super().enterEvent(event)

    def leaveEvent(self, event):
        if self._hover is not None:
            self._paused += monotonic() - self._hover
        self._pressed = False
        self._rest = self._hover = None
        self.now.setEnabled(False)
        super().leaveEvent(event)

    def _tick(self):
        if self._start is None or not self._reply:
            return
        t = monotonic()
        self._remaining = self._total - ((self._hover if self._hover is not None else t) - self._start - self._paused)
        if self._remaining <= 0 or t - self._start >= 60:
            self.cancel()
            return
        secs = str(math.ceil(self._remaining))
        self.ring.setText(secs)
        self.ring.fraction = self._remaining / self._total
        self.ring.update()
        self.time_label.setText(f"in {secs} s")
        self.now.setEnabled(t - self._start >= 1 and self._rest is not None and t - self._rest >= 0.8)

    def _gesture(self, down, genuine):
        self._tick()
        armed = genuine and self.now.isEnabled() and self.isVisible()
        was_pressed = self._pressed
        self._pressed = down and armed
        self.now.setDown(self._pressed)
        if not down and was_pressed and armed:
            self._finish(True)

    def cancel(self):
        self._finish(False)

    def _finish(self, allow):
        reply, self._reply = self._reply, None
        if reply:
            self.timer.stop()
            self.hide()
            reply(self._id, allow)
