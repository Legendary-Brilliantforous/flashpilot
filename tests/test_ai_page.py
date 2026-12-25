"""AI advisor GUI: page, floating panel, settings section, streaming.

The provider is stubbed so these tests never touch the network. Everything
else is the real window: real QSettings, real transcript file (redirected to
a temp XDG_DATA_HOME by ``tests/conftest.py``), real worker thread and the
real ``_ui.ui`` marshalling back to the GUI thread.
"""

from __future__ import annotations

import os
import threading
import time
from types import SimpleNamespace

import pytest
from PyQt6.QtWidgets import QApplication

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

FLOWS = [
    {"key": "odin_flash_tar", "label": "Flash firmware tar", "job": "Flash Firmware", "mode": "ADB"},
    {"key": "odin_frp", "label": "Remove FRP", "job": "Remove FRP", "mode": "Download"},
]


def _settle(rounds=60, until=None):
    for _ in range(rounds):
        QApplication.processEvents()
        if until is not None and until():
            return True
        time.sleep(0.01)
    return until() if until is not None else True


def _ai_module():
    from python.gui.pages import ai as ai_page

    return ai_page


@pytest.fixture()
def ready_advisor(monkeypatch):
    """Keyring + provider config that validate cleanly, with a stub stream."""
    mod = _ai_module()
    monkeypatch.setattr(mod.ai_keys, "available", lambda: (True, ""))
    monkeypatch.setattr(mod.ai_keys, "get_key", lambda _preset: "sk-test")
    monkeypatch.setattr(mod.ai_keys, "backend_name", lambda: "test-keyring")
    monkeypatch.setattr(mod.bridge, "flow_list", lambda: FLOWS)
    monkeypatch.setattr(mod.ai_retrieval, "default_index", lambda: None)

    seen = {"calls": 0}

    def stub_stream(config, messages, cancel=None, usage_out=None):
        seen["calls"] += 1
        seen["messages"] = messages
        for piece in ("What happened: ", "the device left download mode."):
            if cancel is not None and cancel():
                return
            yield piece
        if usage_out is not None:
            usage_out.update({"in": 21, "out": 7})

    monkeypatch.setattr(mod.ai_provider, "stream_chat", stub_stream)
    return seen


def _configure(win):
    win.settings.setValue("ai_preset", "openai")
    win.settings.setValue("ai_base_url", "https://api.example.test/v1")
    win.settings.setValue("ai_model", "gpt-test")
    win.settings.setValue("ai_temperature", 0.2)
    win.settings.setValue("ai_include_device", True)
    win.settings.setValue("ai_include_log", True)
    win.settings.setValue("ai_include_docs", True)


# --------------------------------------------------------------------------
# Page
# --------------------------------------------------------------------------

def test_page_has_transcript_input_and_read_only_note(test_window):
    from PyQt6.QtWidgets import QLabel

    win = test_window(settings_clear=("ai_preset",))
    win._on_section("ai")
    assert win._ai_view is not None
    assert win._ai_input.placeholderText()
    assert win._ai_send_btn.glyph == _ai_module().SEND
    assert win._ai_stop_btn.isEnabled() is False
    # The read-only promise is visible on the page itself.
    page = win._ai_view.parent()
    labels = [label.text() for label in page.findChildren(QLabel)]
    assert any("Read-only" in text for text in labels)


def test_page_build_sweeps_only_stale_advisor_wav_recordings(
    test_window, tmp_path, monkeypatch
):
    mod = _ai_module()
    prefix = mod._AI_RECORDING_PREFIX
    stale = tmp_path / f"{prefix}stale.wav"
    fresh = tmp_path / f"{prefix}fresh.wav"
    unrelated = tmp_path / "unrelated-stale.wav"
    wrong_suffix = tmp_path / f"{prefix}stale.txt"
    directory = tmp_path / f"{prefix}directory.wav"
    link_target = tmp_path / "link-target.bin"
    link = tmp_path / f"{prefix}link.wav"
    for path in (stale, fresh, unrelated, wrong_suffix, link_target):
        path.write_bytes(b"keep or remove according to the sweep contract")
    directory.mkdir()
    link.symlink_to(link_target)
    old = time.time() - mod._AI_RECORDING_STALE_SECONDS - 60
    for path in (stale, unrelated, wrong_suffix, directory, link_target):
        os.utime(path, (old, old))
    os.utime(link, (old, old), follow_symlinks=False)
    monkeypatch.setattr(mod.tempfile, "gettempdir", lambda: str(tmp_path))

    test_window()  # The real advisor page build performs the sweep.

    assert not stale.exists()
    assert fresh.exists()
    assert unrelated.exists()
    assert wrong_suffix.exists()
    assert directory.is_dir()
    assert link.is_symlink()
    assert link_target.exists()


def test_disabled_state_explains_why_and_disables_send(test_window, monkeypatch):
    mod = _ai_module()
    monkeypatch.setattr(
        mod.ai_keys, "available", lambda: (False, "no Secret Service backend")
    )
    win = test_window()
    win._on_section("ai")
    assert "AI disabled" in win._ai_status.text()
    assert "no Secret Service backend" in win._ai_status.text()
    assert win._ai_send_btn.isEnabled() is False


def test_local_preset_is_ready_without_a_keyring(test_window, monkeypatch):
    mod = _ai_module()
    monkeypatch.setattr(
        mod.ai_keys, "available", lambda: (False, "no Secret Service backend")
    )
    win = test_window()
    win.settings.setValue("ai_preset", "local")
    win.settings.setValue("ai_base_url", "http://127.0.0.1:11434/v1")
    win.settings.setValue("ai_model", "llama3.2")
    ready, reason = win._ai_ready()
    assert ready is True, reason


def test_diagnose_button_sends_the_prompt(test_window, ready_advisor):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    win._ai_diagnose()
    assert _settle(until=lambda: not win._ai_busy)
    messages = win._ai_chat().messages
    assert [m["role"] for m in messages[-2:]] == ["user", "assistant"]
    assert "Explain exactly why" in messages[-2]["content"]
    assert win._ai_input.toPlainText() == ""


def test_ask_local_answers_from_the_knowledge_base(test_window):
    win = test_window()
    win._on_section("ai")
    win._ai_input.setPlainText("what is the odin frp flow")
    win._ai_ask_local()
    text = win._ai_view.toPlainText()
    # The local assistant answered from the real corpus and cited sources.
    assert "Sources:" in text
    assert [m["role"] for m in win._ai_chat().messages[-2:]] == ["user", "assistant"]
    assert win._ai_chat().messages[-2]["content"] == "what is the odin frp flow"
    assert win._ai_chat().messages[-1]["content"].strip()


def test_local_answers_use_the_gui_translator(test_window, monkeypatch):
    mod = _ai_module()
    monkeypatch.setattr(mod.bridge, "flow_list", lambda: FLOWS)
    translators = []

    def from_default(cls, flows=None, translate=None):
        translators.append(translate)
        return cls(flows=flows, translate=translate)

    monkeypatch.setattr(
        mod.ai_assistant.FlashPilotAssistant,
        "from_default",
        classmethod(from_default),
    )
    win = test_window()
    win._on_section("ai")
    win._ai_chat().clear()
    monkeypatch.setattr(
        win,
        "tr",
        lambda text: (
            "TRANSLATED LOCAL ANSWER"
            if text.startswith("Hey — I'm the FlashPilot Assistant.")
            else text
        ),
    )

    assert win._ai_assistant_intent("hello") == "greeting"
    assert win._ai_answer_local(
        "hello", include_device=False, include_log=False
    )
    assert win._ai_chat().messages[-1]["content"] == "TRANSLATED LOCAL ANSWER"
    assert len(translators) == 2
    assert all(callable(translate) for translate in translators)


def test_retry_regenerates_the_last_answer(test_window, ready_advisor):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    chat = win._ai_chat()
    chat.clear()
    chat.append("user", "first question")
    chat.append("assistant", "first answer")
    chat.append("user", "why did odin fail again?")
    chat.append("assistant", "stale answer")
    win._ai_render_history()
    assert win._ai_retry_btn.isEnabled() is True

    win._ai_retry_btn.click()
    assert _settle(until=lambda: not win._ai_busy)

    messages = chat.messages
    assert [message["role"] for message in messages] == [
        "user", "assistant", "user", "assistant"
    ]
    assert [message["content"] for message in messages[:3]] == [
        "first question", "first answer", "why did odin fail again?"
    ]
    assert "download mode" in messages[-1]["content"]
    assert "stale answer" not in [message["content"] for message in messages]
    assert ready_advisor["calls"] == 1
    assert "why did odin fail again?" in ready_advisor["messages"][-1]["content"]
    assert win._ai_retry_btn.isEnabled() is True


def test_copy_puts_the_last_assistant_answer_on_the_clipboard(
    test_window, monkeypatch
):
    win = test_window()
    win._on_section("ai")
    chat = win._ai_chat()
    chat.clear()
    win._ai_render_history()
    assert win._ai_copy_btn.isEnabled() is False
    chat.append("assistant", "older answer")
    chat.append("assistant", "latest answer")
    win._ai_render_history()
    assert win._ai_copy_btn.isEnabled() is True

    toasts = []
    monkeypatch.setattr(win, "show_toast", lambda *args: toasts.append(args))
    clipboard = QApplication.clipboard()
    clipboard.clear()
    win._ai_copy_btn.click()
    assert clipboard.text() == "latest answer"
    assert toasts[-1] == ("Answer copied", "", "success")


def test_copy_reports_an_unavailable_clipboard(test_window, monkeypatch):
    win = test_window()
    win._on_section("ai")
    chat = win._ai_chat()
    chat.clear()
    chat.append("assistant", "answer")
    win._ai_render_history()
    toasts = []
    monkeypatch.setattr(win, "show_toast", lambda *args: toasts.append(args))
    monkeypatch.setattr(QApplication, "clipboard", lambda: None)

    win._ai_copy_btn.click()
    assert toasts[-1] == (
        "Copy failed", "Clipboard is unavailable.", "error"
    )


# --------------------------------------------------------------------------
# Streaming
# --------------------------------------------------------------------------

def test_send_streams_into_the_view_and_persists(test_window, ready_advisor):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()

    win._ai_input.setPlainText("why did odin fail?")
    win._ai_send()
    assert _settle(until=lambda: not win._ai_busy)

    text = win._ai_view.toPlainText()
    assert "the device left download mode." in text
    assert win._ai_chat().messages[-1]["role"] == "assistant"
    assert "download mode" in win._ai_chat().messages[-1]["content"]
    assert win._ai_stop_btn.isEnabled() is False
    assert ready_advisor["calls"] == 1
    # The console tail / device block reached the provider as one user turn.
    final = ready_advisor["messages"][-1]["content"]
    assert "why did odin fail?" in final


def test_send_offline_falls_back_to_local_assistant_when_disabled(test_window, monkeypatch):
    """No provider backend configured → the Advisor answers via the local
    FlashPilot Assistant (offline fallback) instead of refusing outright."""
    mod = _ai_module()
    monkeypatch.setattr(mod.ai_keys, "available", lambda: (False, "no keyring"))
    calls = {"n": 0}
    monkeypatch.setattr(
        mod.ai_provider,
        "stream_chat",
        lambda *a, **k: calls.__setitem__("n", calls["n"] + 1),
    )
    win = test_window()
    # Pin a key-needing preset so earlier tests' QSettings (e.g. the local
    # preset) cannot make the advisor look ready.
    _configure(win)
    win._ai_chat().clear()
    win._ai_input.setPlainText("what is the odin frp flow")
    win._ai_send()
    assert _settle(until=lambda: not win._ai_busy)
    # The offline fallback answers from the local KB; the provider stream is
    # never touched.
    assert calls["n"] == 0
    assert [m["role"] for m in win._ai_chat().messages[-2:]] == ["user", "assistant"]
    assert win._ai_chat().messages[-2]["content"] == "what is the odin frp flow"
    assert win._ai_chat().messages[-1]["content"].strip()


def test_send_greeting_uses_local_assistant_when_advisor_is_ready(test_window, ready_advisor):
    """Small talk is answered by the local assistant even when a provider IS
    configured — deterministic intent, no provider round-trip."""
    win = test_window()
    win._on_section("ai")
    win._ai_chat().clear()
    win._ai_input.setPlainText("hello")
    win._ai_send()
    assert _settle(until=lambda: not win._ai_busy)
    assert ready_advisor["calls"] == 0
    assert [m["role"] for m in win._ai_chat().messages[-2:]] == ["user", "assistant"]
    assert win._ai_chat().messages[-2]["content"] == "hello"
    assert "FlashPilot Assistant" in win._ai_chat().messages[-1]["content"]


def test_device_status_probe_is_worker_scoped_and_never_leaks_raw_dicts(
    test_window, ready_advisor, monkeypatch
):
    mod = _ai_module()
    win = test_window()
    _configure(win)
    win._display_key = "adb:selected-phone"
    win._ai_chat().clear()
    gui_thread = threading.current_thread()
    seen = {}
    audit_events = []

    def probe(*, pinned_key=None, timeout=20.0):
        seen.update(
            thread=threading.current_thread(),
            pinned_key=pinned_key,
            timeout=timeout,
            busy=win._ai_busy,
        )
        return [
            mod.ai_device_probe.DeviceProbe(
                key="adb:selected-phone",
                transport="ADB",
                engine="samsung",
                model="Galaxy S24",
                brand="Samsung",
                serial="R5CX123456A",
                identity_source="adb",
                model_known=True,
            )
        ]

    monkeypatch.setattr(mod.ai_device_probe, "probe_devices", probe)
    monkeypatch.setattr(
        mod.ai_audit,
        "log_event",
        lambda event, **fields: audit_events.append((event, fields)),
    )
    win._ai_input.setPlainText("which device is connected?")
    win._ai_ask_local()
    assert _settle(until=lambda: not win._ai_busy)

    assert seen["thread"] is not gui_thread
    assert seen["pinned_key"] == "adb:selected-phone"
    assert seen["timeout"] == 20
    assert seen["busy"] is True
    assert ready_advisor["calls"] == 0
    messages = win._ai_chat().messages
    assert [message["role"] for message in messages[-2:]] == [
        "user", "assistant"
    ]
    answer = messages[-1]["content"]
    assert "Samsung Galaxy S24 is connected" in answer
    assert "model_known" not in answer
    assert "identity_source" not in answer
    assert "'model':" not in answer
    assert [event for event, _fields in audit_events] == ["local"]
    assert audit_events[0][1]["intent"] == "device_status"


def test_local_answer_and_no_answer_refusal_are_audited(test_window, monkeypatch):
    mod = _ai_module()
    monkeypatch.setattr(mod.bridge, "flow_list", lambda: FLOWS)
    monkeypatch.setattr(mod.ai_retrieval, "default_index", lambda: None)
    events = []
    monkeypatch.setattr(
        mod.ai_audit,
        "log_event",
        lambda event, **fields: events.append((event, fields)),
    )
    win = test_window()
    monkeypatch.setattr(win, "show_toast", lambda *args: None)

    assert win._ai_answer_local(
        "hello", include_device=False, include_log=False
    )
    assert events[-1][0] == "local"
    assert events[-1][1]["provider"] == "local"
    assert events[-1][1]["intent"] == "greeting"

    class RefusingAssistant:
        def intent(self, question, log_tail=""):
            return "knowledge"

        def ask(self, question, **kwargs):
            return SimpleNamespace(
                complete=False, answer="", sources=[], corrections=[]
            )

    monkeypatch.setattr(
        mod.ai_assistant.FlashPilotAssistant,
        "from_default",
        classmethod(lambda cls, **kwargs: RefusingAssistant()),
    )
    assert not win._ai_answer_local(
        "an unanswerable flashing question",
        include_device=False,
        include_log=False,
    )
    assert events[-1][0] == "refusal"
    assert events[-1][1]["provider"] == "local"
    assert events[-1][1]["intent"] == "knowledge"


def test_offline_intent_and_answer_run_off_the_gui_thread(test_window, monkeypatch):
    mod = _ai_module()
    monkeypatch.setattr(mod.ai_keys, "available", lambda: (False, "offline"))
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    gui_thread = threading.current_thread()
    threads = []

    def intent(question, log_tail=""):
        threads.append(threading.current_thread())
        return "knowledge"

    def answer(*args, **kwargs):
        threads.append(threading.current_thread())
        win._ai_chat().append("assistant", "offline answer")
        return True

    monkeypatch.setattr(win, "_ai_assistant_intent", intent)
    monkeypatch.setattr(win, "_ai_answer_local", answer)
    win._ai_input.setPlainText("why did odin fail?")
    win._ai_send()
    assert _settle(until=lambda: not win._ai_busy)
    assert len(threads) == 2
    assert all(thread is not gui_thread for thread in threads)
    assert [m["role"] for m in win._ai_chat().messages] == ["user", "assistant"]


def test_worker_flow_list_crash_still_finishes_and_restores_controls(
    test_window, ready_advisor, monkeypatch
):
    mod = _ai_module()

    def crash():
        raise RuntimeError("flow registry exploded")

    monkeypatch.setattr(mod.bridge, "flow_list", crash)
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_input.setPlainText("why did odin fail?")
    win._ai_send()
    assert _settle(until=lambda: not win._ai_busy)
    assert win._ai_stop_btn.isEnabled() is False
    win._ai_input.setPlainText("next question")
    assert win._ai_send_btn.isEnabled() is True
    assert "flow registry exploded" in win._ai_view.toPlainText()


def test_provider_error_is_persisted_with_partial_answer(
    test_window, ready_advisor, monkeypatch
):
    mod = _ai_module()

    def broken_stream(config, messages, cancel=None, usage_out=None):
        yield "Partial provider answer."
        raise RuntimeError("provider connection exploded")

    monkeypatch.setattr(mod.ai_provider, "stream_chat", broken_stream)
    win = test_window()
    _configure(win)
    win._ai_chat().clear()
    win._ai_input.setPlainText("why did odin fail?")
    win._ai_send()
    assert _settle(until=lambda: not win._ai_busy)

    messages = win._ai_chat().messages
    assert [message["role"] for message in messages] == ["user", "assistant"]
    assert "Partial provider answer." in messages[-1]["content"]
    assert "provider connection exploded" in messages[-1]["content"]
    win._ai_render_history()
    assert win._ai_view.toPlainText().count("provider connection exploded") == 1


def test_config_is_cached_until_a_relevant_setting_changes(test_window, monkeypatch):
    mod = _ai_module()
    monkeypatch.setattr(mod.ai_keys, "available", lambda: (True, ""))
    calls = []
    monkeypatch.setattr(
        mod.ai_keys, "get_key", lambda preset: calls.append(preset) or "sk-test"
    )
    win = test_window()
    _configure(win)
    win._ai_config_cache = None
    calls.clear()  # Ignore keyring reads while constructing the real window.
    first = win._ai_config()
    assert win._ai_config() is first
    assert calls == ["openai"]
    win.settings.setValue("ai_language", "fr")
    assert win._ai_config() is not first
    assert calls == ["openai", "openai"]


def test_config_cache_invalidates_when_temperature_changes(test_window, monkeypatch):
    mod = _ai_module()
    monkeypatch.setattr(mod.ai_keys, "get_key", lambda _preset: "sk-test")
    win = test_window()
    _configure(win)
    win._ai_config_cache = None
    first = win._ai_config()
    assert first.temperature == 0.2

    win.settings.setValue("ai_temperature", 1.35)
    second = win._ai_config()
    assert second is not first
    assert second.temperature == 1.35

    win.settings.setValue("ai_temperature", 9.0)
    assert win._ai_config().temperature == 2.0

    win.settings.setValue("ai_temperature", 0.0)
    zero = win._ai_config()
    assert zero.temperature == 0.0
    win.settings.setValue("ai_temperature", "")
    assert win._ai_config() is not zero
    assert win._ai_config().temperature == 0.2


def test_suggestion_chip_preserves_transcript_and_suggestions(test_window):
    win = test_window()
    win._on_section("ai")
    win._ai_chat().clear()
    win._ai_chat().append("user", "keep this question")
    win._ai_chat().append("assistant", "keep this answer")
    suggestion = SimpleNamespace(
        section="ai", label="Remove FRP", key="odin_frp", mode="Download",
        reason="matches",
    )
    win._ai_render_suggestions([suggestion])
    win._ai_open_suggestion(suggestion)
    assert [m["content"] for m in win._ai_chat().messages] == [
        "keep this question", "keep this answer"
    ]
    assert win._ai_suggestions == [suggestion]


def test_stream_chunks_are_coalesced_and_finish_exactly_once(
    test_window, ready_advisor
):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    win._ai_begin_reply()
    win._ai_append_chunk("alpha")
    assert "alpha" not in win._ai_view.toPlainText()
    assert _settle(until=lambda: "alpha" in win._ai_view.toPlainText())
    win._ai_append_chunk("beta")
    win._ai_append_chunk("gamma")
    assert _settle(until=lambda: "alphabetagamma" in win._ai_view.toPlainText())
    win._ai_finish("alphabetagamma", {}, None, "question")
    answers = [m for m in win._ai_chat().messages if m["role"] == "assistant"]
    assert [m["content"] for m in answers] == ["alphabetagamma"]


def test_streaming_does_not_yank_a_scrolled_up_view_to_bottom(
    test_window, ready_advisor
):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    view = win._ai_view
    view.setFixedSize(320, 100)
    win.show()
    _settle(rounds=5)
    win._ai_begin_reply()
    streamed = "\n\n".join(f"line {i}" for i in range(80))
    win._ai_append_chunk(streamed)
    assert _settle(
        until=lambda: (
            "line 79" in view.toPlainText()
            and view.verticalScrollBar().maximum() > 1
        )
    )
    bar = view.verticalScrollBar()
    position = min(20, bar.maximum() - 1)
    bar.setValue(position)
    assert bar.value() == position

    extra = "\n\nmore text"
    win._ai_append_chunk(extra)
    assert _settle(rounds=10)
    assert bar.maximum() > position
    assert bar.value() == position

    # Finish with the text that actually streamed so the document retains its
    # scroll range; replacing it with a one-line answer would invalidate the test.
    win._ai_finish(streamed + extra, {}, None, "question")
    QApplication.processEvents()
    assert bar.maximum() > position
    assert bar.value() == position
    win.close()


def test_finish_surfaces_truncation_and_dropped_context_once(
    test_window, ready_advisor
):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    win._ai_finish(
        "partial answer",
        {"truncated": True},
        None,
        "question",
        dropped=["documents", "oldest history"],
    )
    contents = [m["content"] for m in win._ai_chat().messages]
    assert contents == [
        "partial answer",
        "Answer was cut off by the token limit.",
        "Context trimmed: documents, oldest history",
    ]


def test_local_answer_honours_disabled_device_and_log_context(
    test_window, monkeypatch
):
    mod = _ai_module()
    monkeypatch.setattr(mod.bridge, "flow_list", lambda: FLOWS)
    seen = {}

    class _StubAssistant:
        def intent(self, question, log_tail=""):
            return "knowledge"

        def ask(self, question, **kwargs):
            seen.update(kwargs)
            return SimpleNamespace(
                complete=True, answer="answer", sources=[], corrections=[]
            )

    monkeypatch.setattr(
        mod.ai_assistant.FlashPilotAssistant,
        "from_default",
        classmethod(lambda cls, **kwargs: _StubAssistant()),
    )
    win = test_window()
    win._on_section("ai")
    win._ai_chat().clear()
    monkeypatch.setattr(
        win, "ai_device_state", lambda: (_ for _ in ()).throw(AssertionError("device read"))
    )
    monkeypatch.setattr(
        win, "ai_log_tail", lambda *args: (_ for _ in ()).throw(AssertionError("log read"))
    )
    assert win._ai_answer_local(
        "question",
        device={"model": "must not be used"},
        log_tail="must not be used",
        include_device=False,
        include_log=False,
    )
    assert seen["device"] is None
    assert seen["log_tail"] == ""


def test_module_cancel_hook_cancels_and_clears_active_request(
    test_window, ready_advisor, monkeypatch
):
    mod = _ai_module()

    def slow_stream(config, messages, cancel=None, usage_out=None):
        while not cancel():
            time.sleep(0.005)
        if False:
            yield ""

    monkeypatch.setattr(mod.ai_provider, "stream_chat", slow_stream)
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_input.setPlainText("why did odin fail?")
    win._ai_send()
    assert mod.cancel_active_ai() is True
    assert win._ai_cancel.is_set()
    assert _settle(until=lambda: not win._ai_busy)
    assert mod._ACTIVE_AI_CANCEL is None
    assert mod.cancel_active_ai() is False


def test_log_tail_returns_the_newest_lines(test_window):
    win = test_window()
    win._log_buffer = [("info", f"line {i}") for i in range(300)]
    tail = win.ai_log_tail(5).splitlines()
    assert tail == [f"line {i}" for i in range(295, 300)]


def test_device_state_and_log_tail_stay_on_the_selected_device(
    test_window, monkeypatch
):
    mod = _ai_module()
    rows = [
        {
            "key": "adb:other",
            "model": "Other phone",
            "serial": "OTHER123",
            "transports": ["adb"],
        },
        {
            "key": "adb:selected",
            "model": "Selected phone",
            "brand": "Selected brand",
            "chip": "Selected chip",
            "engine": "Selected engine",
            "device_type": "phone",
            "transport": "ADB",
            "mode": "android-adb",
            "adb_state": "device",
            "android": "15",
            "build": "SELECTED-BUILD",
            "serial": "SELECTED123",
            "transports": ["adb"],
        },
    ]
    monkeypatch.setattr(mod.device_registry, "list_devices", lambda: rows)
    scoped = {}

    def logs_for_device(device_key, limit):
        scoped.update(device_key=device_key, limit=limit)
        return ["selected one", "selected two"]

    monkeypatch.setattr(mod.jobs, "logs_for_device", logs_for_device)
    win = test_window()
    win._display_key = "adb:selected"
    win._log_buffer = [("info", "global one"), ("info", "global two")]

    state = win.ai_device_state()
    assert state["device_key"] == "adb:selected"
    assert isinstance(state["captured_at"], float)
    assert state["model"] == "Selected phone"
    assert state["brand"] == "Selected brand"
    assert state["chip"] == "Selected chip"
    assert state["engine"] == "Selected engine"
    assert state["device_type"] == "phone"
    assert state["transport"] == "ADB"
    assert state["mode"] == "android-adb"
    assert state["adb"] == "device"
    assert state["android"] == "15"
    assert state["build"] == "SELECTED-BUILD"
    assert state["serial"] == "SELECTED123"
    assert "Other phone" not in state.values()

    assert win.ai_log_tail(2, device_key="adb:selected") == (
        "selected one\nselected two"
    )
    assert scoped == {"device_key": "adb:selected", "limit": 2}

    # Older/test job layers have no scoped API: only then use the global tail.
    monkeypatch.setattr(mod, "jobs", None)
    assert win.ai_log_tail(1, device_key="adb:selected") == "global two"


# --------------------------------------------------------------------------
# ChatGPT-style input (compact pill + inline round send)
# --------------------------------------------------------------------------

def test_chatgpt_send_button_is_round_and_lights_on_typing(test_window, ready_advisor):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    assert win._ai_send_btn.glyph == _ai_module().SEND
    assert win._ai_send_btn.isEnabled() is False  # nothing typed yet
    win._ai_input.setPlainText("why did odin fail?")
    assert win._ai_send_btn.isEnabled() is True
    win._ai_input.setPlainText("")
    assert win._ai_send_btn.isEnabled() is False


def test_mic_buttons_switch_glyphs_with_recording_state(test_window):
    mod = _ai_module()
    win = test_window()
    win._on_section("ai")
    win.show()
    _settle(rounds=5)
    win._ai_toggle_panel()

    for button in (win._ai_mic_btn, win._ai_panel_mic_btn):
        assert button.glyph == mod.MIC
        assert button.accessibleName() == "Record voice"
    win._ai_set_recording_ui(True)
    for button in (win._ai_mic_btn, win._ai_panel_mic_btn):
        assert button.glyph == mod.STOP
        assert button.is_active() is True
        assert button.accessibleName() == "Stop recording"
        assert button.toolTip() == "Stop recording"
    win._ai_set_recording_ui(False)
    for button in (win._ai_mic_btn, win._ai_panel_mic_btn):
        assert button.glyph == mod.MIC
        assert button.is_active() is False
        assert button.accessibleName() == "Record voice"
    win.close()


def test_send_retry_and_copy_buttons_have_accessible_names(test_window):
    mod = _ai_module()
    win = test_window()
    win._on_section("ai")
    win._ai_chat().clear()
    win._ai_render_history()
    win.show()
    _settle(rounds=5)
    win._ai_toggle_panel()

    for prefix in ("_ai", "_ai_panel"):
        for suffix, glyph, label in (
            ("send_btn", mod.SEND, "Send"),
            ("retry_btn", mod.RETRY, "Retry answer"),
            ("copy_btn", mod.COPY, "Copy answer"),
        ):
            button = getattr(win, f"{prefix}_{suffix}")
            assert button.glyph == glyph
            assert button.accessibleName() == label
            assert button.toolTip() == label
        assert getattr(win, f"{prefix}_retry_btn").isEnabled() is False
        assert getattr(win, f"{prefix}_copy_btn").isEnabled() is False
    assert isinstance(win._ai_mark, mod.AdvisorMark)
    assert isinstance(win._ai_panel_mark, mod.AdvisorMark)
    win.close()


def test_panel_send_button_follows_panel_input(test_window, ready_advisor):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    win.show()
    _settle(rounds=10)
    win._ai_toggle_panel()
    panel = win._ai_panel
    assert panel is not None
    assert win._ai_panel_send_btn.glyph == _ai_module().SEND
    assert win._ai_panel_send_btn.isEnabled() is False
    win._ai_panel_input.setPlainText("what does BROM mean?")
    assert win._ai_panel_send_btn.isEnabled() is True
    win._ai_toggle_panel()
    win.close()


def test_new_session_opener_opens_the_conversation(test_window, ready_advisor):
    """A fresh advisor session opens with the conversational question, so the
    ChatGPT-style voice flow has an AI turn to answer before the user speaks."""
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    win._ai_session_new()
    assert win._ai_chat().messages[-1]["role"] == "assistant"
    assert "What on your mind" in win._ai_chat().messages[-1]["content"]


# --------------------------------------------------------------------------
# Floating panel
# --------------------------------------------------------------------------

def test_panel_builds_on_first_toggle_and_shares_history(test_window, ready_advisor):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    win.show()
    _settle(rounds=10)

    assert getattr(win, "_ai_panel", None) is None
    win._ai_toggle_panel()
    panel = win._ai_panel
    assert panel is not None
    assert panel.isVisible() is True
    assert panel.parent() is win._root

    win._ai_panel_input.setPlainText("what does BROM mean?")
    win._ai_panel_send()
    assert _settle(until=lambda: not win._ai_busy)
    assert "download mode" in win._ai_panel_view.toPlainText()
    # The page was rebuilt from the same transcript.
    assert "download mode" in win._ai_view.toPlainText()

    win._ai_toggle_panel()
    assert panel.isVisible() is False
    win.close()


def test_panel_geometry_is_persisted(test_window):
    win = test_window()
    win._on_section("ai")
    win.show()
    _settle(rounds=5)
    win._ai_toggle_panel()
    win._ai_panel.move(40, 50)
    win._ai_panel_moved()
    saved = win.settings.value("ai_panel_geometry", "")
    assert str(saved).startswith("40,50,")
    win._ai_toggle_panel()
    win.close()


# --------------------------------------------------------------------------
# History
# --------------------------------------------------------------------------

def test_delete_history_clears_file_and_every_view(test_window, ready_advisor):
    win = test_window()
    _configure(win)
    win._on_section("ai")
    win._ai_chat().clear()
    win._ai_chat().append("user", "old question")
    win._ai_chat().append("assistant", "old answer")
    win._ai_render_history()
    assert "old question" in win._ai_view.toPlainText()

    path = win._ai_chat().path
    assert os.path.exists(path)
    win._ai_clear_history()
    assert not os.path.exists(path)
    assert win._ai_view.toPlainText().strip() == ""
    assert win._ai_chat().messages == []


def test_audit_viewer_shows_counts_and_reports_clear_results(
    test_window, monkeypatch
):
    from PyQt6.QtWidgets import QMessageBox

    mod = _ai_module()
    state = {"counts": {"local": 2, "refusal": 1}, "fail": False}
    clear_calls = []
    monkeypatch.setattr(mod.ai_audit, "summary", lambda: dict(state["counts"]))

    def clear():
        clear_calls.append(True)
        if state["fail"]:
            return 1
        removed = sum(state["counts"].values())
        state["counts"] = {}
        return removed

    monkeypatch.setattr(mod.ai_audit, "clear", clear)
    monkeypatch.setattr(
        QMessageBox,
        "question",
        lambda *args, **kwargs: QMessageBox.StandardButton.Yes,
    )
    win = test_window()
    toasts = []
    monkeypatch.setattr(win, "show_toast", lambda *args: toasts.append(args))

    win._ai_audit_btn.click()
    dialog = win._ai_audit_dialog
    assert dialog.isVisible()
    summary = win._ai_audit_summary.toPlainText()
    assert "local: 2" in summary
    assert "refusal: 1" in summary

    win._ai_audit_clear_btn.click()
    assert clear_calls == [True]
    assert toasts[-1] == (
        "Audit trail cleared", "Audit events removed: 3", "success"
    )
    assert win._ai_audit_summary.toPlainText() == "No audit events recorded."

    # clear() can report a count even when events remain. Never claim success.
    state["counts"] = {"error": 1}
    state["fail"] = True
    win._ai_show_audit()
    win._ai_audit_clear_btn.click()
    assert clear_calls == [True, True]
    assert toasts[-1] == (
        "Audit trail not cleared", "Audit events are still recorded.", "error"
    )
    dialog.close()
    win._ai_audit_dialog.close()


# --------------------------------------------------------------------------
# Settings section
# --------------------------------------------------------------------------

def test_settings_ai_section_lists_every_preset_and_the_keyring_state(test_window):
    win = test_window()
    win._on_section("settings")
    win._switch_settings("ai")
    assert win._settings_pages.currentIndex() == 4
    listed = {
        win._ai_preset.itemData(i) for i in range(win._ai_preset.count())
    }
    assert listed == set(_ai_module().ai_provider.PRESETS)
    assert win._ai_base_url.text()
    assert win._ai_model.text()
    assert win._ai_key_state.text()


def test_settings_preset_switch_updates_url_and_model(test_window):
    win = test_window()
    win._on_section("settings")
    win._switch_settings("ai")
    win._ai_on_preset_changed("gemini")
    assert win.settings.value("ai_preset") == "gemini"
    assert "generativelanguage" in win._ai_base_url.text()
    assert win._ai_model.text().startswith("gemini")


def test_saving_a_key_goes_through_the_keyring_only(test_window, monkeypatch):
    mod = _ai_module()
    stored = {}
    monkeypatch.setattr(mod.ai_keys, "available", lambda: (True, ""))
    monkeypatch.setattr(mod.ai_keys, "get_key", lambda p: stored.get(p))
    monkeypatch.setattr(
        mod.ai_keys, "set_key", lambda p, k: stored.__setitem__(p, k)
    )
    monkeypatch.setattr(mod.ai_keys, "delete_key", lambda p: stored.pop(p, None))
    monkeypatch.setattr(mod.ai_keys, "mask_key", lambda k: "sk-…" + k[-4:])

    win = test_window()
    win._on_section("settings")
    win._switch_settings("ai")
    win.settings.setValue("ai_preset", "openai")
    win._ai_key.setText("sk-secret-1234")
    win._ai_save_key()

    assert stored == {"openai": "sk-secret-1234"}
    assert win._ai_key.text() == ""
    assert "1234" in win._ai_key_state.text()

    win._ai_clear_key()
    assert stored == {}


def test_attach_file_loads_its_contents_into_the_input(test_window, tmp_path, monkeypatch):
    from PyQt6.QtWidgets import QFileDialog

    sample = tmp_path / "crash.log"
    sample.write_text("IMEI 356938035643809 failed\n", encoding="utf-8")
    monkeypatch.setattr(
        QFileDialog, "getOpenFileName", lambda *a, **k: (str(sample), "")
    )

    win = test_window()
    win._on_section("ai")
    win._ai_input.setPlainText("what happened?")
    win._ai_attach()
    text = win._ai_input.toPlainText()
    assert "what happened?" in text
    assert "attached: crash.log" in text
    assert "356938035643809" not in text
