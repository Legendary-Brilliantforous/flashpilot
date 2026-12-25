"""Painted advisor icons: every glyph must actually draw, and the mic must
show a distinct recording state.

Rendering into an offscreen pixmap is the only honest check here — a widget
with a broken painter still constructs fine and would fail silently in the
real window (an invisible button looks like a dead control).
"""

from __future__ import annotations

import os

import pytest

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

from PyQt6.QtCore import QRectF  # noqa: E402
from PyQt6.QtGui import QColor, QImage, QPainter  # noqa: E402
from PyQt6.QtWidgets import QApplication  # noqa: E402


@pytest.fixture(scope="module")
def app():
    instance = QApplication.instance() or QApplication([])
    yield instance


def _icons():
    from python.gui.widgets import ai_icons

    return ai_icons


def _render(widget, size=32):
    image = QImage(size, size, QImage.Format.Format_ARGB32)
    image.fill(QColor(0, 0, 0, 0))
    painter = QPainter(image)
    widget.render(painter)
    painter.end()
    return image


def _ink(image):
    """Set of opaque (x, y) positions, so two glyphs can be compared.

    ``QColor(int)`` ignores the alpha channel (it builds an opaque colour from
    the rgb bits), so the alpha has to be read with ``fromRgba``.
    """
    return {
        (x, y)
        for y in range(image.height())
        for x in range(image.width())
        if QColor.fromRgba(image.pixel(x, y)).alpha() > 40
    }


def test_every_glyph_draws_visible_ink(app):
    ai_icons = _icons()
    for name in ai_icons._GLYPHS:
        image = QImage(32, 32, QImage.Format.Format_ARGB32)
        image.fill(QColor(0, 0, 0, 0))
        painter = QPainter(image)
        ai_icons.paint_glyph(painter, name, QRectF(0, 0, 32, 32),
                             QColor("#ffffff"))
        painter.end()
        assert len(_ink(image)) > 30, f"{name} painted almost nothing"


def test_glyphs_are_distinct(app):
    ai_icons = _icons()
    shapes = {}
    for name in ai_icons._GLYPHS:
        image = QImage(32, 32, QImage.Format.Format_ARGB32)
        image.fill(QColor(0, 0, 0, 0))
        painter = QPainter(image)
        ai_icons.paint_glyph(painter, name, QRectF(0, 0, 32, 32),
                             QColor("#ffffff"))
        painter.end()
        shapes[name] = _ink(image)
    names = list(shapes)
    for i, first in enumerate(names):
        for second in names[i + 1:]:
            assert shapes[first] != shapes[second], (
                f"{first} and {second} render identically"
            )


def test_mic_button_switches_between_record_and_stop(app):
    ai_icons = _icons()
    button = ai_icons.MicButton(tooltip="Record voice", accessible_name="Record")
    assert button.glyph == ai_icons.MIC
    button.set_recording(True)
    assert button.glyph == ai_icons.STOP
    assert button.is_active()
    button.set_recording(False)
    assert button.glyph == ai_icons.MIC
    assert not button.is_active()
    assert button.accessibleName() == "Record"
    assert button.toolTip() == "Record voice"


def test_active_button_paints_a_ring(app):
    ai_icons = _icons()
    button = ai_icons.GlyphButton(ai_icons.MIC, size=30)
    idle = _ink(_render(button, 30))
    button.set_active(True)
    button._phase = 0.25
    button.update()
    pulsing = _ink(_render(button, 30))
    assert len(pulsing) > len(idle), "recording state adds no visual feedback"


def test_advisor_mark_renders_a_tile(app):
    ai_icons = _icons()
    mark = ai_icons.AdvisorMark(size=28)
    ink = _ink(_render(mark, 28))
    assert len(ink) > 200, "advisor mark is blank"
