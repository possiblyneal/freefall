"""The Drop from BuddyViews.swift, drawn in logical points with the desktop palette."""

from PySide6.QtCore import QBuffer, QIODevice, QLineF, QObject, QPointF, QRectF, Qt, QTimer, QUrl
from PySide6.QtGui import QFontMetrics, QImage, QPainter, QPainterPath, QPen
from PySide6.QtWidgets import QApplication, QWidget


def drop(painter, palette, status):
    painter.setRenderHint(QPainter.Antialiasing)
    body = QPainterPath(QPointF(3, 3))
    body.arcTo(QRectF(7, 7, 18, 18), 74.3, -238.6)
    body.closeSubpath()
    painter.setPen(QPen(palette.windowText(), 1))
    painter.setBrush(palette.highlight())
    painter.drawPath(body)
    painter.setPen(QPen(palette.highlightedText(), 2, Qt.SolidLine, Qt.RoundCap, Qt.RoundJoin))
    if status in ("Waiting", "Paused"):
        for x in (14, 18):
            painter.drawLine(x, 13, x, 19)
    elif status == "Done":
        painter.drawPolyline([QPointF(12, 16), QPointF(15, 19), QPointF(20, 13)])
    elif status == "Error":
        painter.drawLine(16, 12, 16, 16)
        painter.drawPoint(16, 20)
    elif status == "Listening":
        for x, h in ((12, 1), (16, 4), (20, 2)):
            painter.drawLine(x, 16 - h, x, 16 + h)
    elif status == "Thinking":
        for x in (12, 16, 20):
            painter.drawPoint(x, 16)
    elif status == "Working":
        painter.drawArc(12, 12, 8, 8, 0, 270 * 16)


class Buddy(QWidget):
    def __init__(self):
        super().__init__()
        self.setFixedSize(28, 28)
        self.setAttribute(Qt.WA_TransparentForMouseEvents)
        self.change("Ready")

    def change(self, status):
        self.status = status
        self.setAccessibleName(f"Freefall companion, {status}")
        self.update()

    def paintEvent(self, event):
        with QPainter(self) as painter:
            drop(painter, self.palette(), self.status)


def beside(screen, point, avoid, width, height):
    for dx in (12, -12 - width):
        for dy in (12, -12 - height):
            box = QRectF(round(point.x() + dx), round(point.y() + dy), width, height)
            if screen.contains(box) and not any(box.intersects(area) for area in avoid):
                return box


# Qt's normal top-level window positions are compositor decisions on Wayland.
# Anchor each small surface on the selected output without reserving work area.
_LAYER = b"""
import QtQuick
import org.kde.layershell 1.0 as Layer
Window {
    property int offsetX
    property int offsetY
    property url picture
    color: "transparent"
    flags: Qt.FramelessWindowHint | Qt.WindowTransparentForInput | Qt.WindowDoesNotAcceptFocus
    Layer.Window.layer: Layer.Window.LayerOverlay
    Layer.Window.anchors: Layer.Window.AnchorLeft | Layer.Window.AnchorTop
    Layer.Window.exclusionZone: -1
    Layer.Window.keyboardInteractivity: Layer.Window.KeyboardInteractivityNone
    Layer.Window.scope: "on-screen-display"
    Layer.Window.margins.left: offsetX
    Layer.Window.margins.top: offsetY
    Image { anchors.fill: parent; source: picture; cache: false }
}
"""


class Layers(QObject):
    def __init__(self, parent):
        super().__init__(parent)
        self.windows = []
        self.component = None
        self.expiry = QTimer(self, singleShot=True)
        self.expiry.timeout.connect(self.clear)
        app = QApplication.instance()
        app.screenAdded.connect(self.watch)
        app.screenRemoved.connect(self.clear)
        app.aboutToQuit.connect(self.clear)
        for screen in app.screens():
            self.watch(screen)

    def watch(self, screen):
        self.clear()
        screen.geometryChanged.connect(self.clear)
        screen.logicalDotsPerInchChanged.connect(self.clear)

    def clear(self):
        self.expiry.stop()
        for window in self.windows:
            window.hide()
            window.deleteLater()
        self.windows.clear()

    def show(self, region, box, draw, duration, *, private=False):
        if not box or not region.contains(box):
            return False
        screens = [
            s
            for s in QApplication.screens()
            if (QRectF(s.geometry()).contains(region) if private else QRectF(s.geometry()) == region)
        ]
        if len(screens) != 1 or QApplication.platformName() not in ("wayland", "offscreen"):
            return False
        screen = screens[0]
        if self.component is None:
            try:
                from PySide6.QtQml import QQmlComponent, QQmlEngine
                from PySide6.QtQuick import QQuickWindow  # noqa: F401 - register the QML window wrapper
            except ImportError:
                return False
            self.engine = QQmlEngine(self)
            self.component = QQmlComponent(self.engine, self)
            self.component.setData(_LAYER, QUrl())
        if not self.component.isReady():
            return False
        scale = screen.devicePixelRatio()
        size = box.size().toSize()
        pixels = size * scale
        if pixels.width() * pixels.height() > 8_000_000:
            return False
        image = QImage(pixels, QImage.Format_ARGB32_Premultiplied)
        image.setDevicePixelRatio(scale)
        image.fill(Qt.transparent)
        with QPainter(image) as painter:
            draw(painter, QApplication.palette())
        buffer = QBuffer()
        buffer.open(QIODevice.WriteOnly)
        if not image.save(buffer, "PNG"):
            return False
        window = self.component.createWithInitialProperties(
            dict(
                offsetX=round(box.x() - screen.geometry().x()),
                offsetY=round(box.y() - screen.geometry().y()),
                picture=QUrl("data:image/png;base64," + bytes(buffer.data().toBase64()).decode()),
                width=size.width(),
                height=size.height(),
            )
        )
        if window is None:
            return False
        window.setScreen(screen)
        self.windows.append(window)
        window.show()
        self.expiry.start(duration)
        return True

    def target(self, event):
        self.clear()
        region = QRectF(*event["region"])
        point = QPointF(*event["point"])
        avoid = [QRectF(*r) for r in event["avoid"]]
        if not region.contains(point) or any(r.contains(point) for r in avoid):
            return False
        box = beside(region, point, avoid, 28, 28)
        return self.show(region, box, lambda p, palette: drop(p, palette, "Working"), 1200)

    def guide(self, event):
        if len(self.windows) >= 6 or "region" not in event:
            return False
        region = QRectF(*event["region"])
        avoid = [QRectF(*r) for r in event["avoid"]]
        x, y, *args = event["coords"]
        start = QPointF(x, y)
        shape = event["shape"]
        path = QPainterPath()
        label = None
        if shape == "point":
            path.addEllipse(start, 9, 9)
            if event["label"]:
                metrics = QFontMetrics(QApplication.font())
                text = metrics.elidedText(event["label"], Qt.ElideRight, 240)
                label = beside(region, start, avoid, metrics.horizontalAdvance(text) + 20, metrics.height() + 10)
        elif shape == "highlight":
            path.addRoundedRect(QRectF(x, y, *args), 4, 4)
        elif shape == "circle":
            path.addEllipse(start, *args)
        elif shape == "arrow":
            tip = QPointF(*args)
            shaft = QLineF(tip, start)
            shaft.setLength(min(14, shaft.length() / 2))
            path.moveTo(start)
            path.lineTo(tip)
            for angle in (-30, 30):
                wing = QLineF(shaft)
                wing.setAngle(shaft.angle() + angle)
                path.moveTo(tip)
                path.lineTo(wing.p2())
        else:
            return False

        bounds = path.boundingRect().adjusted(-4, -4, 4, 4)
        if label:
            bounds = bounds.united(label)
        private = event.get("private", False)
        if private and not region.contains(path.boundingRect()):
            return False
        box = QRectF(bounds.toAlignedRect()).intersected(region)
        if box.isEmpty() or any(box.intersects(r) for r in avoid):
            return False

        def draw(p, palette):
            p.setRenderHint(QPainter.Antialiasing)
            p.translate(-box.topLeft())
            for color, width in ((palette.highlightedText(), 7), (palette.highlight(), 3)):
                p.setPen(QPen(color, width, Qt.SolidLine, Qt.RoundCap, Qt.RoundJoin))
                p.drawPath(path)
            if label:
                p.setBrush(palette.highlight())
                p.setPen(QPen(palette.highlightedText(), 1))
                p.drawRoundedRect(label, 6, 6)
                p.drawText(label, Qt.AlignCenter, text)

        return self.show(region, box, draw, 8000, private=private)
