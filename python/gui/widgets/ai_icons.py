"""Painted vector icons and the Advisor mark.

The advisor used emoji glyphs for its controls (🎤, ⏹, ↑). Emoji are rendered
by whichever colour font fontconfig happens to find, so they change shape
between distros, ignore the palette, and look blurry at fractional DPI. These
painted equivalents are crisp at any scale, inherit the theme tokens, and give
the microphone a recording state that reads at a glance.

Everything is drawn on a 24x24 design grid and scaled to the widget, so a
16 px toolbar icon and a 32 px header mark stay identical in weight.
"""

from __future__ import annotations

import math

from PyQt6.QtCore import QPointF, QRectF, Qt, QTimer
from PyQt6.QtGui import QColor, QLinearGradient, QPainter, QPainterPath, QPen
from PyQt6.QtWidgets import QPushButton, QWidget

from ..theme import C

__all__ = ["AdvisorMark", "GlyphButton", "MIC", "STOP", "SEND", "COPY", "RETRY"]

MIC = "mic"
STOP = "stop"
SEND = "send"
COPY = "copy"
RETRY = "retry"

_GLYPHS = (MIC, STOP, SEND, COPY, RETRY)


def _color(value: str) -> QColor:
    """QColor for a theme token, falling back to the body text colour."""
    color = QColor(value)
    return color if color.isValid() else QColor(C["text"])


def _paint_mic(painter: QPainter) -> None:
    # Capsule, then a cradle whose radius hugs it — a wider arc reads as
    # shoulders at 15 px, which is how the first draft looked.
    capsule = QPainterPath()
    capsule.addRoundedRect(QRectF(9.5, 3.0, 5.0, 9.5), 2.5, 2.5)
    painter.drawPath(capsule)
    painter.drawArc(QRectF(6.5, 7.5, 11.0, 10.0), 180 * 16, -180 * 16)
    painter.drawLine(QPointF(12.0, 17.7), QPointF(12.0, 21.0))
    painter.drawLine(QPointF(9.0, 21.0), QPointF(15.0, 21.0))


def _paint_stop(painter: QPainter) -> None:
    painter.setBrush(painter.pen().color())
    painter.drawRoundedRect(QRectF(7.0, 7.0, 10.0, 10.0), 2.4, 2.4)


def _paint_send(painter: QPainter) -> None:
    painter.drawLine(QPointF(12.0, 19.0), QPointF(12.0, 5.5))
    painter.drawLine(QPointF(6.2, 11.2), QPointF(12.0, 5.5))
    painter.drawLine(QPointF(17.8, 11.2), QPointF(12.0, 5.5))


def _paint_copy(painter: QPainter) -> None:
    # Back sheet as an open corner, front sheet as a full rounded rect.
    painter.drawLine(QPointF(6.5, 14.5), QPointF(6.5, 6.5))
    painter.drawLine(QPointF(6.5, 6.5), QPointF(14.5, 6.5))
    painter.drawRoundedRect(QRectF(9.5, 9.5, 9.5, 9.5), 2.0, 2.0)


def _paint_retry(painter: QPainter) -> None:
    # Three-quarter arc with an arrowhead at its open end.
    painter.drawArc(QRectF(5.0, 5.0, 14.0, 14.0), 70 * 16, 300 * 16)
    tip = QPointF(12.0 + 7.0 * math.cos(math.radians(70)),
                  12.0 - 7.0 * math.sin(math.radians(70)))
    painter.drawLine(tip, QPointF(tip.x() - 3.4, tip.y() - 0.6))
    painter.drawLine(tip, QPointF(tip.x() - 0.6, tip.y() + 3.4))


_PAINTERS = {
    MIC: _paint_mic,
    STOP: _paint_stop,
    SEND: _paint_send,
    COPY: _paint_copy,
    RETRY: _paint_retry,
}


def paint_glyph(painter: QPainter, name: str, box: QRectF, color: QColor,
                stroke: float = 1.9) -> None:
    """Draw *name* inside *box* using the 24x24 design grid.

    Public so the page header, the session buttons and any future surface draw
    from one definition instead of copying path data around.
    """
    draw = _PAINTERS.get(name)
    if draw is None:
        return
    side = min(box.width(), box.height())
    if side <= 0:
        return
    painter.save()
    painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)
    painter.translate(box.center())
    painter.scale(side / 24.0, side / 24.0)
    painter.translate(-12.0, -12.0)
    pen = QPen(color)
    pen.setWidthF(stroke)
    pen.setCapStyle(Qt.PenCapStyle.RoundCap)
    pen.setJoinStyle(Qt.PenJoinStyle.RoundJoin)
    painter.setPen(pen)
    painter.setBrush(Qt.BrushStyle.NoBrush)
    draw(painter)
    painter.restore()


class AdvisorMark(QWidget):
    """The advisor's logo: a champagne spark on an inset tile.

    Deliberately the same mark on the page header, the floating panel and the
    AI settings card, so the three surfaces read as one feature instead of
    three unrelated text headings.
    """

    def __init__(self, parent=None, size: int = 26):
        super().__init__(parent)
        self._size = size
        self.setFixedSize(size, size)
        self.setAttribute(Qt.WidgetAttribute.WA_TransparentForMouseEvents, True)

    def sizeHint(self):  # noqa: N802 (Qt override)
        from PyQt6.QtCore import QSize

        return QSize(self._size, self._size)

    def paintEvent(self, event):  # noqa: N802 (Qt override)
        painter = QPainter(self)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)
        rect = QRectF(0.5, 0.5, self.width() - 1.0, self.height() - 1.0)
        radius = rect.width() * 0.30

        tile = QLinearGradient(rect.topLeft(), rect.bottomRight())
        tile.setColorAt(0.0, QColor(C["card_hover"]))
        tile.setColorAt(1.0, QColor(C["accent_dim"]))
        painter.setBrush(tile)
        border = QColor(C["accent"])
        border.setAlpha(110)
        painter.setPen(QPen(border, 1.0))
        painter.drawRoundedRect(rect, radius, radius)

        centre = rect.center()
        spark = QPainterPath()
        radius_out = rect.width() * 0.30
        waist = radius_out * 0.22
        spark.moveTo(centre.x(), centre.y() - radius_out)
        spark.quadTo(centre.x() + waist, centre.y() - waist,
                     centre.x() + radius_out, centre.y())
        spark.quadTo(centre.x() + waist, centre.y() + waist,
                     centre.x(), centre.y() + radius_out)
        spark.quadTo(centre.x() - waist, centre.y() + waist,
                     centre.x() - radius_out, centre.y())
        spark.quadTo(centre.x() - waist, centre.y() - waist,
                     centre.x(), centre.y() - radius_out)
        painter.setPen(Qt.PenStyle.NoPen)
        painter.setBrush(QColor(C["accent_hi"]))
        painter.drawPath(spark)

        # A single satellite dot: enough to read as a signal, not a sunburst.
        dot = QColor(C["accent_hi"])
        dot.setAlpha(150)
        painter.setBrush(dot)
        r = max(0.9, rect.width() * 0.055)
        painter.drawEllipse(
            QPointF(rect.right() - rect.width() * 0.24,
                    rect.top() + rect.width() * 0.24), r, r)
        painter.end()


class GlyphButton(QPushButton):
    """A round/square painted-icon button with an honest recording state.

    ``set_active(True)`` shows a pulsing ring behind the glyph instead of
    swapping in a red dot that would be invisible on the champagne theme. The
    pulse only runs while the button is active and visible, so a stopped
    recorder costs nothing.
    """

    def __init__(self, glyph: str, parent=None, size: int = 30,
                 primary: bool = False, tooltip: str = "",
                 accessible_name: str = ""):
        super().__init__(parent)
        self._glyph = glyph
        self._primary = primary
        self._active = False
        self._phase = 0.0
        self._icon_side = max(10, int(size * (0.62 if glyph == MIC else 0.52)))
        self.setFixedSize(size, size)
        self.setCursor(Qt.CursorShape.PointingHandCursor)
        self.setFocusPolicy(Qt.FocusPolicy.TabFocus)
        if tooltip:
            self.setToolTip(tooltip)
        if accessible_name:
            self.setAccessibleName(accessible_name)
        self._refresh_style()

        self._pulse = QTimer(self)
        self._pulse.setInterval(40)
        self._pulse.timeout.connect(self._tick)

    # -- state ---------------------------------------------------------
    @property
    def glyph(self) -> str:
        return self._glyph

    def set_glyph(self, glyph: str) -> None:
        if glyph != self._glyph:
            self._glyph = glyph
            self._icon_side = max(
                10, int(self.width() * (0.62 if glyph == MIC else 0.52))
            )
            self.update()

    def is_active(self) -> bool:
        return self._active

    def set_active(self, active: bool) -> None:
        active = bool(active)
        if active == self._active:
            return
        self._active = active
        self._phase = 0.0
        if active:
            self._pulse.start()
        else:
            self._pulse.stop()
        self.update()

    def _tick(self) -> None:
        if not self._active or not self.isVisible():
            return
        self._phase = (self._phase + 0.045) % 1.0
        self.update()

    # -- painting ------------------------------------------------------
    def _refresh_style(self) -> None:
        if self._primary:
            background = C["accent"]
            hover = C["accent_hi"]
            pressed = C["grad_a"]
            radius = self.width() // 2
            self.setStyleSheet(
                f"QPushButton {{ background:{background}; border:none;"
                f" border-radius:{radius}px; }}"
                f"QPushButton:hover {{ background:{hover}; }}"
                f"QPushButton:pressed {{ background:{pressed}; }}"
                f"QPushButton:disabled {{ background:{C['inset']}; }}"
                f"QPushButton:focus {{ border:1px solid {C['accent_hi']}; }}"
            )
        else:
            radius = 9
            self.setStyleSheet(
                f"QPushButton {{ background:rgba(255,255,255,8);"
                f" border:1px solid rgba(141,168,200,0.14);"
                f" border-radius:{radius}px; }}"
                f"QPushButton:hover {{ background:rgba(255,255,255,18);"
                f" border-color:{C['border_hi']}; }}"
                f"QPushButton:pressed {{ background:rgba(0,0,0,40); }}"
                f"QPushButton:focus {{ border-color:{C['accent']}; }}"
            )

    def paintEvent(self, event):  # noqa: N802 (Qt override)
        super().paintEvent(event)
        painter = QPainter(self)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)
        rect = QRectF(self.rect())
        if self._active:
            # Ring sits just outside the glyph and fades as it grows, so the
            # recording state is visible without a colour swap.
            radius = rect.width() * 0.42 + 2.4 * self._phase
            ring = QRectF(rect.center().x() - radius, rect.center().y() - radius,
                          radius * 2, radius * 2)
            glow = QColor(C["accent_hi"])
            glow.setAlpha(int(170 * (1.0 - self._phase)))
            pen = QPen(glow, 1.6)
            painter.setPen(pen)
            painter.setBrush(Qt.BrushStyle.NoBrush)
            painter.drawEllipse(ring)

        side = float(self._icon_side)
        glyph_box = QRectF(rect.center().x() - side / 2,
                           rect.center().y() - side / 2, side, side)
        if self._primary:
            color = _color(C["bg"] if self.isEnabled() else C["mute"])
        else:
            color = _color(C["accent_hi"] if self._active else C["text"])
            if not self.isEnabled():
                color = _color(C["mute"])
        paint_glyph(painter, self._glyph, glyph_box, color,
                    stroke=1.9 if side >= 15 else 2.1)
        painter.end()


class MicButton(GlyphButton):
    """Microphone button that swaps to a stop square while recording."""

    def __init__(self, parent=None, size: int = 30, tooltip: str = "",
                 accessible_name: str = ""):
        super().__init__(MIC, parent=parent, size=size, tooltip=tooltip,
                         accessible_name=accessible_name)

    def set_recording(self, recording: bool) -> None:
        self.set_glyph(STOP if recording else MIC)
        self.set_active(recording)
