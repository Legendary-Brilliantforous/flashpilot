"""Chat housekeeping commands and selected-language answers in the GUI.

Covers both surfaces: the cloud Advisor request gets the selected UI language
explicitly, and language/quit commands are handled locally for both Advisor
Send and Ask Assistant without a provider round-trip.
"""

from __future__ import annotations

import time

import pytest
from PyQt6.QtWidgets import QApplication

FLOWS = [
    {
        "key": "odin_flash_tar",
        "label": "Flash firmware tar",
        "job": "Flash Firmware",
        "mode": "ADB",
    },
]


def _settle(rounds=200, until=None):
    for _ in range(rounds):
        QApplication.processEvents()
        if until is not None and until():
            return True
        time.sleep(0.01)
    return until() if until is not None else True


@pytest.fixture()
def ready_advisor(monkeypatch):
    from python.gui.pages import ai as mod

    monkeypatch.setattr(mod.ai_keys, "available", lambda: (True, ""))
    monkeypatch.setattr(mod.ai_keys, "get_key", lambda _preset: "sk-test")
    monkeypatch.setattr(mod.ai_keys, "backend_name", lambda: "test-keyring")
    monkeypatch.setattr(mod.bridge, "flow_list", lambda: FLOWS)
    monkeypatch.setattr(mod.ai_retrieval, "default_index", lambda: None)
    seen = {"calls": 0, "messages": None}

    def stub_stream(config, messages, cancel=None, usage_out=None):
        seen["calls"] += 1
        seen["messages"] = messages
        yield "answer"

    monkeypatch.setattr(mod.ai_provider, "stream_chat", stub_stream)
    return seen


def _configure(win):
    win.settings.setValue("ai_preset", "openai")
    win.settings.setValue("ai_base_url", "https://api.example.test/v1")
    win.settings.setValue("ai_model", "gpt-test")
    win.settings.setValue("ai_include_device", False)
    win.settings.setValue("ai_include_log", False)
    win.settings.setValue("ai_include_docs", False)


def test_selected_language_and_housekeeping_commands_in_both_paths(
    test_window, ready_advisor, monkeypatch
):
    from python.core.ai import assistant as ai_assistant
    from python.gui import qt_app  # noqa: F401 - import before stubbing i18n
    from python.gui.pages import ai as mod

    state = {"language": "ar"}
    monkeypatch.setattr(mod.i18n, "current_language", lambda: state["language"])
    switched = []

    def fake_switch(code):
        switched.append(code)
        state["language"] = code
        return True

    win = test_window(settings_clear=("ui_language",))
    _configure(win)
    win._on_section("ai")
    monkeypatch.setattr(win, "_switch_ui_language", fake_switch)
    closed = []
    monkeypatch.setattr(win, "close", lambda: closed.append(True))

    # 1. Cloud Advisor receives the selected UI language explicitly.
    win._ai_chat().clear()
    win._ai_input.setPlainText("explain how Odin download mode works")
    win._ai_send()
    assert _settle(until=lambda: not win._ai_busy)
    assert ready_advisor["calls"] == 1
    system = ready_advisor["messages"][0]["content"]
    assert "Arabic (العربية, code ar)" in system
    assert "Do not auto-detect" in system

    # 2. Advisor Send with a language command never reaches the provider; it
    # switches the persisted UI language and confirms in the new language.
    win._ai_chat().clear()
    win._ai_input.setPlainText("change language to German")
    win._ai_send()
    assert _settle(until=lambda: not win._ai_busy)
    assert ready_advisor["calls"] == 1
    assert switched == ["de"]
    assert win.settings.value("ui_language") == "de"
    answer = win._ai_chat().messages[-1]["content"]
    assert "Sprache auf Deutsch geändert" in answer

    # 3. Ask Assistant refuses to quit while a device flow is running.
    monkeypatch.setattr(mod, "_ai_flows_running", lambda: 1)
    win._ai_chat().clear()
    win._ai_input.setPlainText("quit the app")
    win._ai_ask_local()
    assert _settle(until=lambda: not win._ai_busy)
    assert closed == []
    blocked = win._ai_chat().messages[-1]["content"]
    assert blocked == ai_assistant._QUIT_BLOCKED_SOURCE

    # 4. When idle, the same command from the Advisor path closes the app.
    monkeypatch.setattr(mod, "_ai_flows_running", lambda: 0)
    win._ai_chat().clear()
    win._ai_input.setPlainText("quit the app")
    win._ai_send()
    assert _settle(until=lambda: closed)
    assert closed == [True]
    win.settings.setValue("ui_language", "en")


def test_language_action_switches_the_real_ui_and_persists(
    test_window, monkeypatch
):
    from PyQt6.QtWidgets import QApplication

    from python.gui import i18n

    app = QApplication.instance() or QApplication([])
    i18n.reset_for_tests()
    win = test_window(settings_clear=("ui_language",))
    try:
        win._on_section("ai")
        win._ai_chat().clear()
        win._ai_chat().append("assistant", "kept transcript")
        assert win._ai_apply_action(
            {"type": "set_language", "language": "de"}
        ) is True
        for _ in range(10):
            QApplication.processEvents()
        assert i18n.current_language() == "de"
        assert win.settings.value("ui_language") == "de"
        # The rebuilt page reloads the transcript, so the confirmation and the
        # prior conversation are still visible.
        assert any(
            "kept transcript" in (m.get("content") or "")
            for m in win._ai_chat().messages
        )
        # Unsupported codes are rejected without touching the UI.
        assert win._ai_apply_action(
            {"type": "set_language", "language": "xx"}
        ) is False
        assert i18n.current_language() == "de"
    finally:
        i18n.reset_for_tests()
        app.setLayoutDirection(i18n.layout_direction("en"))
        win.settings.setValue("ui_language", "en")
