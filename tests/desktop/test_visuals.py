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


def test_guide_layer_shapes_avoid_stop_and_expire_together(app):
    if not os.getenv("FREEFALL_TEST_LAYER"):
        pytest.skip("requires the Debian LayerShellQt QML module")
    layers = Layers(app)
    screen = app.screens()[-1]
    bounds = screen.geometry()
    x, y = bounds.x() + 100, bounds.y() + 120
    for shape, coords in [
        ("point", [x, y]),
        ("highlight", [x, y, 120, 50]),
        ("circle", [x, y, 40, 40]),
        ("arrow", [x, y, x + 160, y + 120]),
    ]:
        event = dict(
            shape=shape, region=bounds.getRect(), coords=coords, label="Search" if shape == "point" else "", avoid=[]
        )
        assert not layers.guide(dict(event, avoid=[[x - 4, y - 4, 32, 32]]))
        assert layers.guide(event)
        app.processEvents()
        assert layers.windows[-1].screen() == screen
        assert layers.windows[-1].flags() & Qt.WindowTransparentForInput
    assert len(layers.windows) == 4
    from PySide6.QtTest import QTest

    QTest.qWait(100)
    layers.expiry.start(1)
    QTest.qWait(50)
    assert not layers.windows
