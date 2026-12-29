"""Exercise real Qt widgets with an isolated screen and a fake monotonic clock."""

import pytest

pytest.importorskip("PySide6")

from PySide6.QtCore import QEvent, QPoint, Qt, QPointF
from PySide6.QtGui import QEnterEvent
from PySide6.QtTest import QTest
from PySide6.QtWidgets import QApplication

from freefall.desktop import controls


@pytest.fixture
def screen(monkeypatch):
    monkeypatch.setenv("QT_QPA_PLATFORM", "offscreen")
    app = QApplication.instance() or QApplication([])
    assert app.platformName() == "offscreen"
    now = [0.0]
    monkeypatch.setattr(controls, "monotonic", lambda: now[0])
    replies = []
    pill = controls.ConfirmPill("k", "Send", 60, lambda *args: replies.append(args))
    pill.show()
    app.processEvents()
    yield pill, now, replies
    pill.close()


def test_stop_and_cancel_do_not_wait(screen):
    pill, _, replies = screen
    stops = []
    stop = controls.StopButton(lambda: stops.append(True))
    assert stop.accessibleName() == "Stop Freefall"
    stop.click()
    assert stops == [True]
    QTest.keyClick(pill, Qt.Key.Key_Escape)
    pill.now.click()
    assert replies == [("k", False)]


def test_timeout_and_hide_deny_once(screen):
    pill, now, replies = screen
    assert pill.time_label.text() == "in 10 s"
    QApplication.sendEvent(pill, QEvent(QEvent.Type.Leave))
    now[0] = 10.1
    pill._tick()
    assert replies == [("k", False)]
    pill.hide()
    assert len(replies) == 1


def test_real_click_requires_settle_and_rest_and_return_never_accepts(screen):
    pill, now, replies = screen
    QApplication.sendEvent(pill, QEnterEvent(QPointF(2, 2), QPointF(2, 2), QPointF(2, 2)))
    QTest.mouseMove(pill.windowHandle(), QPoint(3, 3))
    now[0] = 0.6
    pill._tick()
    assert not pill.now.isEnabled()
    now[0] = 11
    pill._tick()
    assert pill.now.isEnabled()
    pill.now.click()
    QTest.keyClick(pill.now, Qt.Key.Key_Return)
    QTest.keyClick(pill.now, Qt.Key.Key_Space)
    assert not replies
    QTest.mouseClick(pill.now, Qt.MouseButton.LeftButton)
    assert replies == [("k", True)]


def test_leave_disarms_and_hiding_pending_request_denies(screen):
    pill, now, replies = screen
    now[0] = 2
    QApplication.sendEvent(pill, QEvent(QEvent.Type.Leave))
    assert not pill.now.isEnabled()
    pill.hide()
    pill.cancel_button.click()
    assert replies == [("k", False)]
