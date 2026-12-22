"""The global STOP button remains usable during advisor requests."""

from __future__ import annotations

import os
import threading

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

from PyQt6.QtWidgets import QApplication


def test_global_stop_tracks_advisor_activity(test_window, monkeypatch):
    from python.gui import qt_app
    from python.gui.pages import ai as ai_page

    win = test_window()
    assert QApplication.instance() is not None
    monkeypatch.setattr(qt_app, "_flows_running", lambda: 0)
    monkeypatch.setattr(ai_page, "_ACTIVE_AI_CANCEL", None)
    win._ai_busy = False
    win.global_stop_btn.setEnabled(False)

    win._global_stop_timer.timeout.emit()
    assert win.global_stop_btn.isEnabled() is False

    # These are the real states set by _ai_submit while a request is in flight.
    monkeypatch.setattr(ai_page, "_ACTIVE_AI_CANCEL", threading.Event())
    win._ai_busy = True
    win._global_stop_timer.timeout.emit()
    assert win.global_stop_btn.isEnabled() is True

    # _ai_finish clears both states when the request completes.
    monkeypatch.setattr(ai_page, "_ACTIVE_AI_CANCEL", None)
    win._ai_busy = False
    win._global_stop_timer.timeout.emit()
    assert win.global_stop_btn.isEnabled() is False


def test_global_stop_button_cancels_advisor(test_window, monkeypatch):
    from python.gui import qt_app
    from python.gui.pages import ai as ai_page

    win = test_window()
    monkeypatch.setattr(qt_app, "_flows_running", lambda: 0)
    monkeypatch.setattr(ai_page, "_ACTIVE_AI_CANCEL", threading.Event())
    win._ai_busy = True
    win._global_stop_timer.timeout.emit()
    assert win.global_stop_btn.isEnabled() is True

    advisor_calls = []

    def cancel_advisor():
        advisor_calls.append(True)
        return True

    monkeypatch.setattr(ai_page, "cancel_active_ai", cancel_advisor)
    monkeypatch.setattr(qt_app.jobs, "active_jobs", lambda: [])
    device_calls = []
    monkeypatch.setattr(
        qt_app.core, "request_cancel", lambda: device_calls.append("core")
    )
    monkeypatch.setattr(
        qt_app.bridge, "request_cancel", lambda: device_calls.append("bridge")
    )
    win._last_stop[0] = 0.0

    win.global_stop_btn.click()

    assert advisor_calls == [True]
    # The pre-existing zero-device cancellation path is unchanged.
    assert device_calls == ["core", "bridge"]
