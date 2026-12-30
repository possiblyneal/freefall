"""Synthetic global logical coordinates. Never connect to a real display."""

import os
import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
pytest.importorskip("PySide6")
from PySide6.QtCore import QPointF, QRectF, Qt
from PySide6.QtWidgets import QApplication
from freefall_desktop.visuals import Layers, beside


@pytest.fixture
def app():
    return QApplication.instance() or QApplication([])


def test_drop_clears_target_and_stop_on_an_offset_display(app):
    display = QRectF(-1200, -40, 1200, 800)
    point = QPointF(-101.5, 17.5)
    stop = QRectF(-98, 0, 98, 90)
    box = beside(display, point, [stop], 28, 28)
    assert display.contains(box) and not box.contains(point) and not box.intersects(stop)
    assert beside(display, point, [display], 28, 28) is None


def test_layer_lifecycle_on_debian_qt(app):
    if not os.getenv("FREEFALL_TEST_LAYER"):
        pytest.skip("requires the Debian LayerShellQt QML module")
    layers = Layers(app)
    region = app.primaryScreen().geometry().getRect()
    event = dict(region=region, point=[100.5, 101.5], avoid=[])
    assert layers.target(event)
    app.processEvents()
    (window,) = layers.windows
    assert window.isVisible()
    assert window.flags() & Qt.WindowTransparentForInput
    assert window.flags() & Qt.WindowDoesNotAcceptFocus
    assert not layers.target(dict(event, region=[-1200, 0, 1200, 800]))
    assert not window.isVisible() and not layers.windows
