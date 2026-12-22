"""AI request settings and global STOP integration, using the real window."""

from __future__ import annotations

import os
from types import SimpleNamespace

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest
from PyQt6.QtWidgets import QApplication, QComboBox, QDoubleSpinBox, QLabel


@pytest.fixture(scope="module", autouse=True)
def qapp():
    """Keep one offscreen QApplication alive for the real-window fixture."""
    return QApplication.instance() or QApplication([])


def _show_ai_settings(win):
    win._switch_settings("ai")
    return win._settings_pages.currentWidget()


def test_ai_settings_contains_timeout_and_transcription_language(test_window):
    win = test_window(settings_clear=("ai_timeout", "ai_language"))
    page = _show_ai_settings(win)
    labels = [label.text() for label in page.findChildren(QLabel)]
    assert "Request timeout" in labels
    assert "Transcription language" in labels

    timeout = win._ai_timeout
    assert isinstance(timeout, QDoubleSpinBox)
    assert timeout.value() == 60.0
    assert timeout.minimum() == 5.0
    assert timeout.singleStep() == 5.0
    assert timeout.suffix() == " s"

    language = win._ai_language
    assert isinstance(language, QComboBox)
    assert language.currentData() == ""
    assert [language.itemData(i) for i in range(language.count())] == [
        "", "en", "de", "fr", "es", "it", "pt", "ru",
    ]


def test_ai_settings_changes_persist_immediately(test_window):
    win = test_window(settings_clear=("ai_timeout", "ai_language"))
    _show_ai_settings(win)

    win._ai_timeout.setValue(42.5)
    win._ai_language.setCurrentIndex(win._ai_language.findData("de"))

    assert float(win.settings.value("ai_timeout")) == 42.5
    assert win.settings.value("ai_language") == "de"


def test_ai_settings_rebuild_restores_persisted_values(test_window):
    win = test_window(settings_clear=("ai_timeout", "ai_language"))
    win.settings.setValue("ai_timeout", 37.5)
    win.settings.setValue("ai_language", "ru")

    page = win._build_settings_ai()

    assert win._ai_timeout.value() == 37.5
    assert win._ai_language.currentData() == "ru"
    labels = [label.text() for label in page.findChildren(QLabel)]
    assert "Request timeout" in labels
    assert "Transcription language" in labels


def test_global_stop_cancels_advisor_before_device_job(test_window, monkeypatch):
    from python.gui import qt_app
    from python.gui.pages import ai as ai_page

    win = test_window()
    advisor_calls = []

    def cancel_advisor():
        advisor_calls.append(True)
        return True

    # raising=False also lets this test run while the hook is being introduced.
    monkeypatch.setattr(ai_page, "cancel_active_ai", cancel_advisor, raising=False)
    monkeypatch.setattr(
        qt_app.jobs, "active_jobs",
        lambda: [SimpleNamespace(device_key="adb:test-device")],
    )
    device_calls = []
    monkeypatch.setattr(
        qt_app.jobs, "cancel_device", lambda key: device_calls.append(key)
    )
    legacy_calls = []
    monkeypatch.setattr(
        qt_app.core, "request_cancel", lambda: legacy_calls.append("core")
    )
    monkeypatch.setattr(
        qt_app.bridge, "request_cancel", lambda: legacy_calls.append("bridge")
    )
    toasts = []
    win._ui.toast.connect(
        lambda level, title, message: toasts.append((level, title, message))
    )

    win._last_stop[0] = 0.0
    win.on_stop()

    assert advisor_calls == [True]
    assert device_calls == ["adb:test-device"]
    assert legacy_calls == []
    assert (
        "warn", win.tr("Stopping"), win.tr("Advisor request cancelled"),
    ) in toasts
