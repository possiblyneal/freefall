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


def test_drive_picker_uses_a_unique_connector_even_for_equal_sizes(app, monkeypatch):
    from types import SimpleNamespace

    from PySide6.QtCore import QRect
    from freefall_desktop.runtime import QInputDialog, Runtime, drive_output

    first = SimpleNamespace(name=lambda: "DP-1", geometry=lambda: QRect(0, 0, 1200, 900))
    left = SimpleNamespace(name=lambda: "DP-2", geometry=lambda: QRect(-1200, -25, 1200, 900))
    assert drive_output([first]) is None
    with pytest.raises(ValueError, match="identify"):
        drive_output([first, first])

    def choose(parent, title, prompt, labels, current, editable):
        assert "remote control" in prompt and not editable
        assert "DP-2" in labels[1] and "(-1200, -25)" in labels[1]
        return labels[1], True

    monkeypatch.setattr(QInputDialog, "getItem", choose)

    class Prefs(dict):
        def start(self):
            return dict(mode="drive", private=None)

    monkeypatch.setattr(QApplication, "screens", lambda: [first, left])
    runtime = Runtime(app, Prefs(auto=False, brain="ws://127.0.0.1:8765/v1/session"))
    starts = []
    runtime.run_client = lambda: starts.append(runtime.start.copy())
    runtime.launch()
    assert starts[0]["drive_output"] == "DP-2"
    monkeypatch.setattr(QInputDialog, "getItem", lambda *_: ("", False))
    failures = []
    runtime.event.connect(failures.append)
    runtime.launch()
    assert len(starts) == 1 and "cancelled" in failures[0]["message"]


def test_private_guide_anchors_crop_to_screen_and_stays_in_verified_window(app, monkeypatch):
    from freefall_desktop import visuals

    if not os.getenv("FREEFALL_TEST_LAYER"):
        # Exercise Qt positioning without requiring the compositor layer plugin.
        monkeypatch.setattr(
            visuals,
            "_LAYER",
            b"""
    import QtQuick
    Window {
        property int offsetX
        property int offsetY
        property url picture
    }
    """,
        )
    layers = Layers(app)
    event = dict(shape="point", coords=[210, 180], label="", region=[140, 100, 300, 200], avoid=[], private=True)
    assert layers.guide(event)
    (mark,) = layers.windows
    assert mark.property("offsetX") == 197
    assert mark.property("offsetY") == 167
    assert not layers.guide(dict(event, shape="arrow", coords=[210, 180, 450, 180]))
    # The neighboring window begins at x=300. Even the halo must stay clear.
    for scale in (1.25, 1.5):
        neighbor = dict(event, avoid=[[300, 100, 140, 200]])
        assert layers.guide(dict(neighbor, coords=[287 - 0.5 / scale, 180]))
        assert not layers.guide(dict(neighbor, coords=[287 + 0.5 / scale, 180]))
        assert not layers.guide(dict(neighbor, coords=[300 + 0.5 / scale, 180]))
    assert not layers.guide(dict(event, private=False))
    layers.clear()


def test_extended_marks_are_individually_dismissible_without_accepting_input(app):
    if not os.getenv("FREEFALL_TEST_LAYER"):
        pytest.skip("requires the Debian LayerShellQt QML module")
    layers = Layers(app)
    screen = app.primaryScreen().geometry()
    assert layers.supported()
    for shape in ["step", "card", "answer", "label"]:
        mark = dict(
            region=screen.getRect(), coords=[110, 110], shape=shape, number=2, label="Next step", id=shape, avoid=[]
        )
        assert not layers.guide(dict(mark, avoid=[screen.getRect()]))
        assert layers.guide(mark)
        assert layers.windows[-1].flags() & Qt.WindowTransparentForInput
    badge, card, answer, tag = layers.windows
    assert badge.width() > 60
    assert badge.property("offsetX") <= 110 <= badge.property("offsetX") + badge.width()
    layers.dismiss("card")
    assert not card.isVisible() and layers.windows == [badge, answer, tag]
    assert layers.guide(mark)
    assert not tag.isVisible() and len(layers.windows) == 3
    layers.clear()
    assert not layers.windows


def test_missing_layer_keeps_guide_on_basic_directions(app, monkeypatch):
    from freefall_desktop import visuals
    from freefall_desktop.runtime import Runtime

    class Prefs(dict):
        def start(self):
            return dict(mode="guide", private=None)

    monkeypatch.setattr(visuals, "_LAYER", b"import MissingFreefallLayer 1.0\nWindow {}")
    layers = Layers(app)
    runtime = Runtime(app, Prefs(auto=False, brain="ws://127.0.0.1:8765/v1/session"))
    runtime.guide_supported = layers.supported
    starts = []
    runtime.run_client = lambda: starts.append(runtime.start.copy())
    runtime.launch()
    assert not starts[0]["guide_layer"] and not layers.windows
