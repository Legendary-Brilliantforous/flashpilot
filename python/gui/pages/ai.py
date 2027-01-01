"""AI Advisor page + settings handlers.

The advisor is read-only: this module sends questions and renders answers.
It never calls a flow runner — the user still presses the buttons.

Everything the model sees is assembled in :mod:`python.core.ai.context`
(capability card, redacted device state, console tail, retrieved notes) and
the transcript is persisted by :mod:`python.core.ai.history`.
"""

from __future__ import annotations

import os
import tempfile
import threading
import time
from dataclasses import asdict
from html import escape

from PyQt6.QtCore import Qt, QTimer, QUrl
from PyQt6.QtGui import QTextCursor
from PyQt6.QtWidgets import (
    QApplication,
    QComboBox,
    QDialog,
    QFrame,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QMessageBox,
    QPlainTextEdit,
    QPushButton,
    QSizeGrip,
    QSpinBox,
    QTextBrowser,
    QVBoxLayout,
    QWidget,
)

from .. import i18n
from ..theme import C, _btn_danger, _btn_ghost, _card_qss
from ..widgets import BeautifulToggle, FlowLayout, SectionTitle
from ..widgets.ai_icons import (
    AdvisorMark, GlyphButton, MicButton, MIC, STOP, SEND, COPY, RETRY,
)
from ...core import bridge, devices as device_registry
try:  # Older/test job layers may not provide the per-device log API.
    from ...core import jobs
except ImportError:  # pragma: no cover - exercised by compatibility tests
    jobs = None
from ...core.ai import (
    assistant as ai_assistant,
    audit as ai_audit,
    classify as ai_classify,
    context as ai_context,
    device_probe as ai_device_probe,
    guard as ai_guard,
    history as ai_history,
    keys as ai_keys,
    provider as ai_provider,
    retrieval as ai_retrieval,
    sessions as ai_sessions,
)

_ASSISTANT_COLOR = "#22d3ee"
_USER_COLOR = "#8fa4bd"
_BODY_COLOR = "#dbe6f2"
_AI_RECORDING_PREFIX = "flashpilot-ai-"
_AI_RECORDING_STALE_SECONDS = 300.0
_AI_UNSET = object()

_ACTIVE_AI_CANCEL: threading.Event | None = None


def _ai_flows_running() -> int:
    """Number of in-flight device flows (used to block quitting mid-flash)."""
    try:
        from .. import qt_app

        return int(qt_app._flows_running())
    except Exception:  # noqa: BLE001
        return 0


def _ai_probe_snapshot(device_key):
    """Live identity probe for one device, as plain dicts ([] on failure).

    USB/ADB probing belongs on the caller's worker thread — the GUI thread
    never calls this.
    """
    try:
        return [
            asdict(probe)
            for probe in ai_device_probe.probe_devices(
                pinned_key=device_key, timeout=20
            )
        ]
    except Exception:  # noqa: BLE001 - identity is optional context
        return []


def _ai_merge_probe(device, probes, device_key):
    """Fold the probe matching *device_key* into the registry snapshot.

    Only gaps are filled: a value the window already knows is never replaced.
    An errored probe still contributes its ``detail``/``error`` evidence; a
    failed or empty probe leaves *device* unchanged.
    """
    if not isinstance(device, dict):
        return
    probe = next(
        (
            candidate
            for candidate in probes or []
            if isinstance(candidate, dict)
            and candidate.get("key") == device_key
        ),
        None,
    )
    if probe is None:
        return
    for field in ("model", "android", "build", "serial"):
        value = str(probe.get(field) or "").strip()
        if value and not str(device.get(field) or "").strip():
            device[field] = value
    for field in ("identity_source", "model_known", "detail", "error"):
        if field in probe:
            device[field] = probe[field]


def cancel_active_ai() -> bool:
    """Cancel an in-flight advisor request. Returns True when one was active."""
    event = _ACTIVE_AI_CANCEL
    if event is None:
        return False
    event.set()
    return True


class _AiPanelHeader(QFrame):
    """Drag handle for the floating advisor.

    The panel is a plain child widget (not a top-level window), so it needs
    an explicit grab-and-move instead of the window manager doing it.
    """

    def __init__(self, panel):
        super().__init__(panel)
        self._panel = panel
        self._offset = None
        self.setCursor(Qt.CursorShape.SizeAllCursor)
        self.setStyleSheet("background: transparent;")
        self.setFixedHeight(20)

    def mousePressEvent(self, event):  # noqa: N802 - Qt API
        if event.button() == Qt.MouseButton.LeftButton:
            self._offset = (
                event.globalPosition().toPoint()
                - self._panel.frameGeometry().topLeft()
            )
            event.accept()
            return
        super().mousePressEvent(event)

    def mouseMoveEvent(self, event):  # noqa: N802 - Qt API
        if self._offset is not None and event.buttons() & Qt.MouseButton.LeftButton:
            self._panel.move(event.globalPosition().toPoint() - self._offset)
            event.accept()
            return
        super().mouseMoveEvent(event)

    def mouseReleaseEvent(self, event):  # noqa: N802 - Qt API
        if self._offset is not None:
            self._offset = None
            callback = getattr(self._panel, "_on_moved", None)
            if callback is not None:
                callback()
            event.accept()
            return
        super().mouseReleaseEvent(event)


class AiPageMixin:
    """The Advisor page and every settings action it shares."""

    # ------------------------------------------------------------------
    # Chat state
    # ------------------------------------------------------------------
    def _ai_chat(self):
        """The active persisted transcript (named session)."""
        if not hasattr(self, "_ai_sessions"):
            active = self.settings.value("ai_active_session", None)
            self._ai_sessions = ai_sessions.SessionManager(active)
        return self._ai_sessions.active

    def _ai_session_manager(self):
        self._ai_chat()  # ensure initialised
        return self._ai_sessions

    def _ai_config(self):
        """Build and cache a provider config from QSettings + the keyring."""
        defaults = {
            "ai_preset": "openai",
            "ai_base_url": "",
            "ai_model": "",
            "ai_max_tokens": 1200,
            "ai_timeout": 60,
            "ai_temperature": 0.2,
            "ai_language": "",
        }
        fingerprint_values = []
        for key, default in defaults.items():
            value = self.settings.value(key, default)
            fingerprint_values.append("" if value is None else str(value))
        fingerprint = tuple(fingerprint_values)
        cached = getattr(self, "_ai_config_cache", None)
        if cached is not None and cached[0] == fingerprint:
            return cached[1]

        preset_id = self.settings.value("ai_preset", "openai") or "openai"
        chosen = ai_provider.preset(str(preset_id))
        base_url = self.settings.value("ai_base_url", "") or chosen.base_url
        model = self.settings.value("ai_model", "") or chosen.model
        try:
            max_tokens = int(self.settings.value("ai_max_tokens", 1200))
        except (TypeError, ValueError):
            max_tokens = 1200
        try:
            timeout = float(self.settings.value("ai_timeout", 60))
        except (TypeError, ValueError):
            timeout = 60.0
        try:
            temperature = float(self.settings.value("ai_temperature", 0.2))
        except (TypeError, ValueError):
            temperature = 0.2
        if temperature != temperature:  # NaN is not a usable provider setting.
            temperature = 0.2
        config = ai_provider.ProviderConfig(
            preset_id=chosen.id,
            kind=chosen.kind,
            base_url=str(base_url),
            model=str(model),
            api_key=ai_keys.get_key(chosen.id) or "",
            temperature=min(2.0, max(0.0, temperature)),
            max_tokens=max(64, max_tokens),
            timeout=max(5.0, timeout),
        )
        self._ai_config_cache = (fingerprint, config)
        return config

    def _ai_ready(self):
        """``(ready, reason)`` — keyring first (when a key is needed), then config."""
        cfg = self._ai_config()
        if cfg.needs_key:
            usable, reason = ai_keys.available()
            if not usable:
                return False, reason
        problems = ai_provider.validate(cfg)
        if problems:
            return False, problems[0]
        return True, ""

    def _ai_status_text(self):
        ready, reason = self._ai_ready()
        cfg = self._ai_config()
        chosen = ai_provider.preset(cfg.preset_id)
        if not ready:
            return f"AI disabled (beta) — {reason}", False
        return f"Ready (beta) · {chosen.label} · {cfg.model}", True

    def _ai_assistant_intent(self, question: str, log_tail: str = "") -> str:
        """Intent classification for the local FlashPilot Assistant."""
        try:
            assistant = ai_assistant.FlashPilotAssistant.from_default(
                flows=bridge.flow_list() or [],
                translate=lambda text: self.tr(text),
            )
        except Exception:  # noqa: BLE001
            assistant = ai_assistant.FlashPilotAssistant.from_default(
                translate=lambda text: self.tr(text)
            )
        return assistant.intent(question, log_tail=log_tail)

    # ------------------------------------------------------------------
    # Page
    # ------------------------------------------------------------------
    def _build_ai_page(self):
        self._ai_sweep_temp_recordings()
        panel = QFrame()
        panel.setObjectName("card")
        panel.setStyleSheet(_card_qss())
        lay = QVBoxLayout(panel)
        lay.setContentsMargins(16, 14, 16, 14)
        lay.setSpacing(10)

        # Wrapping rows keep translated / larger-font labels from widening the
        # page past the middle panel (and pushing controls under the console).
        head = FlowLayout(spacing=8)
        self._ai_mark = AdvisorMark(size=26)
        head.addWidget(self._ai_mark)
        head.addWidget(SectionTitle(self.tr("ADVISOR (BETA)")))
        self._ai_status = QLabel("")
        self._ai_status.setStyleSheet(f"color:{C['dim']}; font-size:11px;")
        self._ai_status.setWordWrap(True)
        head.addWidget(self._ai_status)
        settings_btn = QPushButton(self.tr("AI Settings"))
        settings_btn.setStyleSheet(_btn_ghost())
        settings_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        settings_btn.clicked.connect(self._ai_open_settings)
        head.addWidget(settings_btn)
        float_btn = QPushButton(self.tr("Float panel"))
        float_btn.setStyleSheet(_btn_ghost())
        float_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        float_btn.setToolTip(
            self.tr("Open the compact advisor over any page (Ctrl+Shift+A)")
        )
        float_btn.clicked.connect(self._ai_toggle_panel)
        head.addWidget(float_btn)
        lay.addLayout(head)

        sess_row = FlowLayout(margin=2, spacing=8)
        sess_label = QLabel(self.tr("Session:"))
        sess_label.setStyleSheet(f"color:{C['dim']}; font-size:10px; font-weight:700;")
        sess_row.addWidget(sess_label)
        self._ai_session_combo = QComboBox()
        self._ai_session_combo.setMinimumWidth(160)
        sess_row.addWidget(self._ai_session_combo)
        for label, handler in (
            (self.tr("New"), self._ai_session_new),
            (self.tr("Rename"), self._ai_session_rename),
            (self.tr("Delete"), self._ai_session_delete),
            (self.tr("Export"), self._ai_session_export),
        ):
            btn = QPushButton(label)
            btn.setStyleSheet(_btn_ghost())
            btn.setCursor(Qt.CursorShape.PointingHandCursor)
            btn.clicked.connect(handler)
            sess_row.addWidget(btn)
        lay.addLayout(sess_row)

        self._ai_refresh_sessions()

        blurb = QLabel(
            self.tr(
                "Beta feature: ask why a flash, FRP or lock-removal step failed. "
                "The advisor reads the selected device, the console tail and "
                "FlashPilot's operation notes — and never runs anything itself. "
                "Answers are generated by your chosen provider; verify before acting."
            )
        )
        blurb.setWordWrap(True)
        blurb.setStyleSheet(f"color:{C['dim']}; font-size:11px;")
        lay.addWidget(blurb)

        self._ai_view = QTextBrowser()
        self._ai_view.setOpenExternalLinks(False)
        self._ai_view.setStyleSheet(
            f"QTextBrowser {{ background:{C['inset']}; color:{C['text']};"
            f" border:1px solid {C['border']}; border-radius:10px;"
            f" padding:8px; font-size:12px; }}"
        )
        lay.addWidget(self._ai_view, 1)

        suggest_row = FlowLayout()
        suggest_row.setSpacing(6)
        self._ai_suggest_label = QLabel(self.tr("Suggested flows:"))
        self._ai_suggest_label.setStyleSheet(
            f"color:{C['dim']}; font-size:10px; font-weight:700;"
        )
        suggest_row.addWidget(self._ai_suggest_label)
        self._ai_suggest_box = suggest_row
        self._ai_suggest_container = QWidget()
        self._ai_suggest_container.setLayout(suggest_row)
        lay.addWidget(self._ai_suggest_container)
        self._ai_suggestions: list = []
        self._ai_render_suggestions([])

        ctx_row = QHBoxLayout()
        ctx_row.setSpacing(14)
        self._ai_use_device = self._ai_toggle("ai_include_device", True)
        self._ai_use_log = self._ai_toggle("ai_include_log", True)
        self._ai_use_docs = self._ai_toggle("ai_include_docs", True)
        for toggle, label in (
            (self._ai_use_device, self.tr("Device")),
            (self._ai_use_log, self.tr("Console")),
            (self._ai_use_docs, self.tr("Notes")),
        ):
            box = QHBoxLayout()
            box.setSpacing(6)
            box.addWidget(toggle)
            tag = QLabel(label)
            tag.setStyleSheet(f"color:{C['dim']}; font-size:10px;")
            box.addWidget(tag)
            ctx_row.addLayout(box)
        ctx_row.addStretch(1)
        lay.addLayout(ctx_row)

        input_row = QHBoxLayout()
        input_row.setSpacing(8)
        self._ai_input = QPlainTextEdit()
        self._ai_input.setPlaceholderText(
            self.tr("Ask about a failure, a mode, or a lock-removal method\u2026")
        )
        self._ai_input.setFixedHeight(38)
        self._ai_input.setStyleSheet(
            f"QPlainTextEdit {{ background:{C['inset']}; color:{C['text']};"
            f" border:1px solid {C['border']}; border-radius:19px;"
            f" padding:4px 10px; font-size:12px; }}"
        )
        self._ai_input.textChanged.connect(self._ai_input_changed)
        input_row.addWidget(self._ai_input, 1)

        self._ai_mic_btn = MicButton(
            size=30,
            tooltip=self.tr("Record voice (Ctrl+Shift+M)"),
            accessible_name=self.tr("Record voice"),
        )
        self._ai_mic_btn.clicked.connect(self._ai_toggle_recording)
        input_row.addWidget(self._ai_mic_btn)

        self._ai_send_btn = GlyphButton(
            SEND,
            size=30,
            primary=True,
            tooltip=self.tr("Send"),
            accessible_name=self.tr("Send"),
        )
        self._ai_send_btn.clicked.connect(self._ai_send)
        self._ai_send_btn.setEnabled(False)
        input_row.addWidget(self._ai_send_btn)
        lay.addLayout(input_row)

        actions_row = FlowLayout(spacing=6)
        self._ai_stop_btn = QPushButton(self.tr("Stop"))
        self._ai_stop_btn.setStyleSheet(_btn_ghost())
        self._ai_stop_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._ai_stop_btn.setEnabled(False)
        self._ai_stop_btn.clicked.connect(self._ai_stop)
        actions_row.addWidget(self._ai_stop_btn)

        self._ai_retry_btn = GlyphButton(
            RETRY,
            size=30,
            tooltip=self.tr("Retry answer"),
            accessible_name=self.tr("Retry answer"),
        )
        self._ai_retry_btn.setEnabled(False)
        self._ai_retry_btn.clicked.connect(self._ai_retry)
        actions_row.addWidget(self._ai_retry_btn)

        self._ai_copy_btn = GlyphButton(
            COPY,
            size=30,
            tooltip=self.tr("Copy answer"),
            accessible_name=self.tr("Copy answer"),
        )
        self._ai_copy_btn.setEnabled(False)
        self._ai_copy_btn.clicked.connect(self._ai_copy)
        actions_row.addWidget(self._ai_copy_btn)

        attach_btn = QPushButton(self.tr("Attach"))
        attach_btn.setStyleSheet(_btn_ghost())
        attach_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        attach_btn.setToolTip(
            self.tr("Attach a text file (log, crash report) to the question")
        )
        attach_btn.clicked.connect(self._ai_attach)
        actions_row.addWidget(attach_btn)

        ask_btn = QPushButton(self.tr("Ask Assistant"))
        ask_btn.setStyleSheet(_btn_ghost())
        ask_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        ask_btn.setToolTip(
            self.tr("Answer from FlashPilot's knowledge base (local, text-based)")
        )
        ask_btn.clicked.connect(self._ai_ask_local)
        actions_row.addWidget(ask_btn)
        lay.addLayout(actions_row)

        foot = FlowLayout(spacing=8)
        diag = QPushButton(self.tr("Diagnose last failure"))
        diag.setStyleSheet(_btn_ghost())
        diag.setCursor(Qt.CursorShape.PointingHandCursor)
        diag.setToolTip(
            self.tr("Loads the console tail and the selected device into the question")
        )
        diag.clicked.connect(self._ai_diagnose)
        foot.addWidget(diag)

        clear = QPushButton(self.tr("Delete chat history"))
        clear.setStyleSheet(_btn_ghost())
        clear.setCursor(Qt.CursorShape.PointingHandCursor)
        clear.clicked.connect(self._ai_clear_history)
        foot.addWidget(clear)

        self._ai_audit_btn = QPushButton(self.tr("Audit trail"))
        self._ai_audit_btn.setStyleSheet(_btn_ghost())
        self._ai_audit_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._ai_audit_btn.clicked.connect(self._ai_show_audit)
        foot.addWidget(self._ai_audit_btn)
        note = QLabel(self.tr("Read-only advisor — it cannot flash or unlock anything."))
        note.setWordWrap(True)
        note.setStyleSheet(f"color:{C['mute']}; font-size:10px;")
        foot.addWidget(note)
        lay.addLayout(foot)

        self._ai_busy = False
        self._ai_cancel = threading.Event()
        self._ai_refresh_sessions()
        self._ai_render_history()
        self._ai_refresh_status()
        threading.Thread(target=ai_retrieval.prewarm, daemon=True).start()
        return panel

    def _ai_toggle(self, key, default):
        toggle = BeautifulToggle()
        toggle.setChecked(self.settings.value(key, default, type=bool))
        toggle.toggled.connect(lambda on, k=key: self.settings.setValue(k, on))
        return toggle

    # ------------------------------------------------------------------
    # Floating panel (same transcript, compact surface)
    # ------------------------------------------------------------------
    def _ai_panel_toggle_minimize(self):
        """Collapse/expand the floating advisor to just its header."""
        panel = getattr(self, "_ai_panel", None)
        if panel is None:
            return
        collapsed = getattr(panel, "_collapsed", False)
        # Hide/show all children except the header
        for child in panel.findChildren(QWidget):
            if child is not panel and not isinstance(child, _AiPanelHeader):
                child.setVisible(collapsed)
        panel._collapsed = not collapsed
        # Resize panel
        if collapsed:
            panel.setMinimumHeight(0)
            panel.setMaximumHeight(16777215)
        else:
            panel.setMinimumHeight(36)
            panel.setMaximumHeight(36)

    def _ai_toggle_panel(self):
        """Show/hide the floating advisor; builds it on first use."""
        panel = getattr(self, "_ai_panel", None)
        if panel is None:
            panel = self._build_ai_panel()
        if panel.isVisible():
            self._ai_panel_save_geometry()
            panel.hide()
            self.settings.setValue("ai_panel_open", False)
            return
        self._ai_render_history(getattr(self, "_ai_panel_view", None))
        self._ai_refresh_status()
        self._ai_place_panel()
        panel.show()
        panel.raise_()
        self.settings.setValue("ai_panel_open", True)
        try:
            self._ai_panel_input.setFocus()
        except Exception:  # noqa: BLE001
            pass

    def _build_ai_panel(self):
        """Compact, draggable advisor that floats over the current page."""
        panel = QFrame(getattr(self, "_root", None) or self)
        panel.setObjectName("aifloat")
        panel.setStyleSheet(
            f"QFrame#aifloat {{ background: qlineargradient(x1:0,y1:0,x2:0,y2:1,"
            f" stop:0 {C['card']}, stop:1 {C['inset']});"
            f" border: 1px solid {C['border_hi']}; border-radius: 12px; }}"
        )
        lay = QVBoxLayout(panel)
        lay.setContentsMargins(10, 8, 10, 10)
        lay.setSpacing(6)

        header = _AiPanelHeader(panel)
        header.setFixedHeight(28)
        head = QHBoxLayout(header)
        head.setContentsMargins(4, 2, 4, 2)
        head.setSpacing(6)
        self._ai_panel_mark = AdvisorMark(size=22)
        head.addWidget(self._ai_panel_mark, 0)
        title = QLabel(self.tr("ADVISOR (BETA)"))
        title.setStyleSheet(
            f"color:{C['text']}; font-size:11px; font-weight:800;"
            f" letter-spacing:0.6px;"
        )
        head.addWidget(title)
        head.addStretch(1)
        page_btn = QPushButton("⤢")
        page_btn.setToolTip(self.tr("Open the full advisor page"))
        page_btn.setFixedSize(24, 24)
        page_btn.setStyleSheet(
            f"QPushButton {{ background:{C['inset']}; border:1px solid {C['border']};"
            f" border-radius:4px; color:{C['text']}; font-size:14px; font-weight:700; }}"
            f"QPushButton:hover {{ background:{C['card_hover']}; border-color:{C['border_hi']};"
            f" color:{C['accent']}; }}"
        )
        page_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        page_btn.clicked.connect(self._ai_panel_open_page)
        head.addWidget(page_btn)

        minimize_btn = QPushButton("—")
        minimize_btn.setToolTip(self.tr("Minimize"))
        minimize_btn.setFixedSize(24, 24)
        minimize_btn.setStyleSheet(
            f"QPushButton {{ background:{C['inset']}; border:1px solid {C['border']};"
            f" border-radius:4px; color:{C['text']}; font-size:14px; font-weight:700; }}"
            f"QPushButton:hover {{ background:{C['card_hover']}; border-color:{C['border_hi']};"
            f" color:{C['accent']}; }}"
        )
        minimize_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        minimize_btn.clicked.connect(self._ai_panel_toggle_minimize)
        head.addWidget(minimize_btn)

        close_btn = QPushButton("✕")
        close_btn.setToolTip(self.tr("Close"))
        close_btn.setFixedSize(24, 24)
        close_btn.setStyleSheet(
            f"QPushButton {{ background:{C['inset']}; border:1px solid {C['border']};"
            f" border-radius:4px; color:{C['text']}; font-size:14px; font-weight:700; }}"
            f"QPushButton:hover {{ background:{C['err_dim']}; border-color:{C['err']};"
            f" color:{C['err_hi']}; }}"
        )
        close_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        close_btn.clicked.connect(self._ai_toggle_panel)
        head.addWidget(close_btn)
        lay.addWidget(header)

        self._ai_panel_status = QLabel("")
        self._ai_panel_status.setWordWrap(True)
        self._ai_panel_status.setStyleSheet(f"color:{C['dim']}; font-size:10px;")
        lay.addWidget(self._ai_panel_status)

        self._ai_panel_view = QTextBrowser()
        self._ai_panel_view.setOpenExternalLinks(False)
        self._ai_panel_view.setStyleSheet(
            f"QTextBrowser {{ background:{C['inset']}; color:{C['text']};"
            f" border:1px solid {C['border']}; border-radius:8px;"
            f" padding:6px; font-size:11px; }}"
        )
        lay.addWidget(self._ai_panel_view, 1)

        self._ai_panel_input = QPlainTextEdit()
        self._ai_panel_input.setPlaceholderText(
            self.tr("Ask about a failure or a lock-removal method\u2026")
        )
        self._ai_panel_input.setFixedHeight(36)
        self._ai_panel_input.setStyleSheet(
            f"QPlainTextEdit {{ background:{C['inset']}; color:{C['text']};"
            f" border:1px solid {C['border']}; border-radius:18px;"
            f" padding:3px 8px; font-size:11px; }}"
        )
        self._ai_panel_input.textChanged.connect(self._ai_panel_input_changed)
        panel_input_row = QHBoxLayout()
        panel_input_row.setSpacing(6)
        panel_input_row.addWidget(self._ai_panel_input, 1)

        self._ai_panel_mic_btn = MicButton(
            size=26,
            tooltip=self.tr("Record voice"),
            accessible_name=self.tr("Record voice"),
        )
        self._ai_panel_mic_btn.clicked.connect(self._ai_toggle_recording)
        panel_input_row.addWidget(self._ai_panel_mic_btn)

        self._ai_panel_send_btn = GlyphButton(
            SEND,
            size=26,
            primary=True,
            tooltip=self.tr("Send"),
            accessible_name=self.tr("Send"),
        )
        self._ai_panel_send_btn.clicked.connect(self._ai_panel_send)
        self._ai_panel_send_btn.setEnabled(False)
        panel_input_row.addWidget(self._ai_panel_send_btn)
        lay.addLayout(panel_input_row)

        controls_row = QHBoxLayout()
        controls_row.setSpacing(6)
        self._ai_panel_stop_btn = QPushButton(self.tr("Stop"))
        self._ai_panel_stop_btn.setStyleSheet(_btn_ghost())
        self._ai_panel_stop_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._ai_panel_stop_btn.setEnabled(False)
        self._ai_panel_stop_btn.clicked.connect(self._ai_stop)
        controls_row.addWidget(self._ai_panel_stop_btn)

        self._ai_panel_retry_btn = GlyphButton(
            RETRY,
            size=26,
            tooltip=self.tr("Retry answer"),
            accessible_name=self.tr("Retry answer"),
        )
        self._ai_panel_retry_btn.setEnabled(False)
        self._ai_panel_retry_btn.clicked.connect(self._ai_panel_retry)
        controls_row.addWidget(self._ai_panel_retry_btn)

        self._ai_panel_copy_btn = GlyphButton(
            COPY,
            size=26,
            tooltip=self.tr("Copy answer"),
            accessible_name=self.tr("Copy answer"),
        )
        self._ai_panel_copy_btn.setEnabled(False)
        self._ai_panel_copy_btn.clicked.connect(self._ai_copy)
        controls_row.addWidget(self._ai_panel_copy_btn)
        controls_row.addStretch(1)
        grip = QSizeGrip(panel)
        grip.setFixedSize(14, 14)
        controls_row.addWidget(grip, 0, Qt.AlignmentFlag.AlignBottom)
        lay.addLayout(controls_row)

        panel.setMinimumSize(320, 300)
        panel.resize(400, 460)
        panel._on_moved = self._ai_panel_moved
        self._ai_panel = panel
        self._ai_panel_header = header
        self._ai_panel_grip = grip
        self._ai_render_history(self._ai_panel_view)
        self._ai_refresh_status()
        return panel

    def _ai_panel_open_page(self):
        self._ai_toggle_panel()
        self._on_section("ai")

    def _ai_place_panel(self):
        """Keep the floating panel inside the window, honouring a saved spot."""
        panel = getattr(self, "_ai_panel", None)
        root = getattr(self, "_root", None)
        if panel is None or root is None:
            return
        margin = 18
        saved = str(self.settings.value("ai_panel_geometry", "") or "")
        if saved and not getattr(self, "_ai_panel_user_moved", False):
            try:
                x, y, w, h = (int(v) for v in saved.split(","))
                if w >= panel.minimumWidth() and h >= panel.minimumHeight():
                    panel.resize(w, h)
                panel.move(
                    min(max(0, x), max(0, root.width() - panel.width())),
                    min(max(0, y), max(0, root.height() - panel.height())),
                )
                return
            except (TypeError, ValueError):
                pass
        if getattr(self, "_ai_panel_user_moved", False):
            panel.move(
                min(max(0, panel.x()), max(0, root.width() - panel.width())),
                min(max(0, panel.y()), max(0, root.height() - panel.height())),
            )
            return
        panel.move(
            max(margin, root.width() - panel.width() - margin),
            max(margin, root.height() - panel.height() - margin),
        )

    def _ai_panel_keep_on_screen(self):
        """Called from resizeEvent so the panel never ends up off-window."""
        panel = getattr(self, "_ai_panel", None)
        root = getattr(self, "_root", None)
        if panel is None or root is None or not panel.isVisible():
            return
        panel.move(
            min(max(0, panel.x()), max(0, root.width() - panel.width())),
            min(max(0, panel.y()), max(0, root.height() - panel.height())),
        )

    def _ai_panel_moved(self):
        panel = getattr(self, "_ai_panel", None)
        if panel is None:
            return
        self._ai_panel_user_moved = True
        self._ai_panel_save_geometry()

    def _ai_panel_save_geometry(self):
        panel = getattr(self, "_ai_panel", None)
        if panel is None:
            return
        self.settings.setValue(
            "ai_panel_geometry",
            f"{panel.x()},{panel.y()},{panel.width()},{panel.height()}",
        )

    # ------------------------------------------------------------------
    # Rendering — the page and the floating panel share every helper
    # ------------------------------------------------------------------
    def _ai_views(self):
        """Every transcript surface that currently exists."""
        out = []
        for name in ("_ai_view", "_ai_panel_view"):
            view = getattr(self, name, None)
            if view is not None:
                out.append(view)
        return out

    def _ai_refresh_action_state(self):
        """Keep Retry/Copy availability in sync with the shared transcript."""
        messages = self._ai_chat().messages
        has_user = any(
            message.get("role") == "user"
            and str(message.get("content") or "").strip()
            for message in messages
        )
        has_assistant = any(
            message.get("role") == "assistant"
            and str(message.get("content") or "").strip()
            for message in messages
        )
        retry_enabled = has_user and not getattr(self, "_ai_busy", False)
        for name in ("_ai_retry_btn", "_ai_panel_retry_btn"):
            button = getattr(self, name, None)
            if button is not None:
                button.setEnabled(retry_enabled)
        for name in ("_ai_copy_btn", "_ai_panel_copy_btn"):
            button = getattr(self, name, None)
            if button is not None:
                button.setEnabled(has_assistant)

    def _ai_render_history(self, view=None):
        targets = [view] if view is not None else self._ai_views()
        md = self._ai_build_markdown(self._ai_chat().messages)
        for target in targets:
            if target is None:
                continue
            target.setMarkdown(md)
            self._ai_scroll_bottom(target)
        self._ai_refresh_action_state()

    def _ai_build_markdown(self, messages, streaming=""):
        parts: list[str] = []
        for message in messages:
            content = (message.get("content") or "").strip()
            if not content:
                continue
            if message.get("role") == "user":
                parts.append(f"**You**\n\n{content}")
            else:
                parts.append(f"**Advisor**\n\n{content}")
        if streaming and streaming.strip():
            parts.append(f"**Advisor**\n\n{streaming}")
        return "\n\n---\n\n".join(parts)

    def _ai_streaming_text(self):
        if not hasattr(self, "_ai_streaming"):
            self._ai_streaming = ""
        return self._ai_streaming

    def _ai_chunk_flush_timer(self):
        timer = getattr(self, "_ai_chunk_timer", None)
        if timer is None:
            timer = QTimer(self)
            timer.setSingleShot(True)
            timer.setInterval(50)
            timer.timeout.connect(self._ai_flush_chunks)
            self._ai_chunk_timer = timer
        return timer

    def _ai_begin_reply(self, view=None):
        timer = self._ai_chunk_flush_timer()
        timer.stop()
        self._ai_chunk_buffer = []
        self._ai_stream_view = view
        self._ai_stream_follow = {}
        self._ai_streaming = ""
        targets = [view] if view is not None else self._ai_views()
        for target in targets:
            if target is None:
                continue
            self._ai_stream_follow[target] = True
            target.setMarkdown(
                self._ai_build_markdown(self._ai_chat().messages, streaming="")
            )
            self._ai_scroll_bottom(target)

    def _ai_append_chunk(self, chunk, view=None):
        if not chunk:
            return
        self._ai_streaming = getattr(self, "_ai_streaming", "") + chunk
        buffer = getattr(self, "_ai_chunk_buffer", None)
        if buffer is None:
            buffer = self._ai_chunk_buffer = []
            self._ai_stream_view = view
        buffer.append(chunk)
        timer = self._ai_chunk_flush_timer()
        if not timer.isActive():
            timer.start()

    def _ai_flush_chunks(self):
        """Coalesce provider chunks into one transcript render per 50 ms."""
        buffer = getattr(self, "_ai_chunk_buffer", None)
        if not buffer:
            return
        self._ai_chunk_buffer = []
        view = getattr(self, "_ai_stream_view", None)
        targets = [view] if view is not None else self._ai_views()
        follow = getattr(self, "_ai_stream_follow", None)
        if follow is None:
            follow = self._ai_stream_follow = {}
        md = self._ai_build_markdown(
            self._ai_chat().messages, streaming=self._ai_streaming
        )
        for target in targets:
            if target is None:
                continue
            bar = target.verticalScrollBar()
            previous = bar.value()
            # Recompute from the actual scrollbar so a user who scrolled back
            # to the bottom resumes following, while an upward scroll sticks.
            following = previous >= bar.maximum() - 4
            follow[target] = following
            target.setMarkdown(md)
            if following:
                self._ai_scroll_bottom(target)
            else:
                bar.setValue(min(previous, bar.maximum()))

    def _ai_scroll_bottom(self, view):
        bar = view.verticalScrollBar()
        bar.setValue(bar.maximum())

    def _ai_refresh_status(self):
        text, ready = self._ai_status_text()
        status = getattr(self, "_ai_status", None)
        if status is not None:
            status.setText(text)
            status.setStyleSheet(
                f"color:{C['ok'] if ready else C['warn']}; font-size:11px;"
            )
        panel_status = getattr(self, "_ai_panel_status", None)
        if panel_status is not None:
            panel_status.setText(text)
            panel_status.setStyleSheet(
                f"color:{C['ok'] if ready else C['warn']}; font-size:10px;"
            )
        if not getattr(self, "_ai_busy", False):
            page_send = getattr(self, "_ai_send_btn", None)
            panel_send = getattr(self, "_ai_panel_send_btn", None)
            if page_send is not None:
                page_send.setEnabled(self._ai_send_ready())
            if panel_send is not None:
                panel_send.setEnabled(self._ai_panel_send_ready())
        self._ai_refresh_action_state()

    # ------------------------------------------------------------------
    # ChatGPT-style input affordances (compact pill + inline round send)
    # ------------------------------------------------------------------
    def _ai_input_changed(self):
        """ChatGPT-style: the send button lights up only when there is text."""
        if getattr(self, "_ai_busy", False):
            return
        btn = getattr(self, "_ai_send_btn", None)
        if btn is not None:
            btn.setEnabled(self._ai_send_ready())

    def _ai_panel_input_changed(self):
        if getattr(self, "_ai_busy", False):
            return
        btn = getattr(self, "_ai_panel_send_btn", None)
        if btn is not None:
            btn.setEnabled(self._ai_panel_send_ready())

    def _ai_send_ready(self) -> bool:
        widget = getattr(self, "_ai_input", None)
        if widget is None:
            return False
        has_text = bool(widget.toPlainText().strip())
        ready, _reason = self._ai_ready()
        return has_text and ready and not getattr(self, "_ai_busy", False)

    def _ai_panel_send_ready(self) -> bool:
        widget = getattr(self, "_ai_panel_input", None)
        if widget is None:
            return False
        has_text = bool(widget.toPlainText().strip())
        ready, _reason = self._ai_ready()
        return has_text and ready and not getattr(self, "_ai_busy", False)

    # ------------------------------------------------------------------
    # Context from the live window
    # ------------------------------------------------------------------
    @staticmethod
    def _ai_first_value(*values):
        """First non-placeholder device value, normalised to display text."""
        for value in values:
            if value is None:
                continue
            text = str(value).strip()
            if text and text != "--":
                return text
        return None

    def _ai_device_state_for_key(self, device_key):
        """Build an identity snapshot from one selected ``list_devices`` row.

        Window-wide tiles and live-identity caches deliberately are not used:
        with two phones attached they can belong to a different selection.
        """
        state = {
            "model": None,
            "brand": None,
            "chip": None,
            "engine": None,
            "device_type": None,
            "transport": None,
            "mode": None,
            "adb": None,
            "android": None,
            "build": None,
            "serial": None,
            "device_key": device_key,
            "captured_at": time.time(),
        }
        if not device_key:
            return state
        try:
            rows = device_registry.list_devices()
        except Exception:  # noqa: BLE001 - context is optional, never fatal
            rows = []
        row = next(
            (
                candidate for candidate in rows
                if isinstance(candidate, dict)
                and candidate.get("key") == device_key
            ),
            None,
        )
        if row is None:
            return state

        usb = row.get("usb") if isinstance(row.get("usb"), dict) else {}
        adb = row.get("adb") if isinstance(row.get("adb"), dict) else {}
        transports = row.get("transports") or []
        if isinstance(transports, str):
            transports = [transports]
        transport = self._ai_first_value(
            row.get("transport"),
            ", ".join(str(item) for item in transports if str(item).strip()),
        )
        state.update({
            "model": self._ai_first_value(
                row.get("model"), usb.get("model"), usb.get("product")
            ),
            "brand": self._ai_first_value(
                row.get("brand"), usb.get("brand"), usb.get("manufacturer")
            ),
            "chip": self._ai_first_value(row.get("chip"), usb.get("chip")),
            "engine": self._ai_first_value(row.get("engine"), usb.get("engine")),
            "device_type": self._ai_first_value(
                row.get("device_type"), usb.get("device_type")
            ),
            "transport": transport,
            "mode": self._ai_first_value(
                row.get("mode"), row.get("usb_mode"), transport
            ),
            "adb": self._ai_first_value(row.get("adb_state"), adb.get("state")),
            "android": self._ai_first_value(
                row.get("android"), row.get("android_ver"),
                adb.get("android"), adb.get("android_ver"),
                usb.get("android"), usb.get("android_ver"),
            ),
            "build": self._ai_first_value(
                row.get("build"), adb.get("build"), usb.get("build")
            ),
            "serial": self._ai_first_value(
                row.get("serial"), usb.get("serial"), adb.get("serial")
            ),
        })
        return state

    def ai_device_state(self):
        """The selected device as a redaction-ready dict for the advisor."""
        return self._ai_device_state_for_key(getattr(self, "_display_key", None))

    def ai_log_tail(self, lines=120, device_key=None):
        """The newest ANSI-free console lines for the selected device.

        Per-device job logs are authoritative when the job layer provides them.
        The global buffer remains only as a compatibility fallback for older job
        layers (and for the existing single-device/unscoped behaviour).
        """
        limit = max(1, int(lines))
        if device_key:
            logs_for_device = getattr(jobs, "logs_for_device", None)
            if callable(logs_for_device):
                try:
                    scoped = logs_for_device(device_key, limit)
                except Exception:  # noqa: BLE001 - never substitute another phone's logs
                    return ""
                return "\n".join(str(line) for line in (scoped or [])[-limit:])
        buffer = getattr(self, "_log_buffer", []) or []
        tail = buffer[-limit:]
        return "\n".join(plain for _level, plain in tail)

    def _ai_context_snapshot(self, log_lines=120, include_device=True, include_log=True):
        """Capture identity and logs against one immutable device selection."""
        device_key = getattr(self, "_display_key", None)
        device = (
            self._ai_device_state_for_key(device_key) if include_device else None
        )
        log_tail = (
            self.ai_log_tail(log_lines, device_key=device_key) if include_log else ""
        )
        return device_key, device, log_tail

    # ------------------------------------------------------------------
    # Actions
    # ------------------------------------------------------------------
    def _ai_retry(self):
        self._ai_retry_from(
            getattr(self, "_ai_input", None), self._ai_send
        )

    def _ai_panel_retry(self):
        self._ai_retry_from(
            getattr(self, "_ai_panel_input", None), self._ai_panel_send
        )

    def _ai_retry_from(self, input_widget, submit):
        """Regenerate the last answer without duplicating its user turn."""
        if getattr(self, "_ai_busy", False) or input_widget is None:
            return
        chat = self._ai_chat()
        messages = chat.messages
        for index in range(len(messages) - 1, -1, -1):
            message = messages[index]
            if message.get("role") != "user":
                continue
            question = str(message.get("content") or "").strip()
            if question:
                break
        else:
            return

        # Drop the old question and every trailing assistant turn; _ai_submit
        # appends the question again exactly once. Use ChatHistory's atomic
        # save rather than clear/re-append, which would rewrite old timestamps.
        del chat._messages[index:]
        chat.save()
        self._ai_render_history()
        input_widget.setPlainText(question)
        input_widget.setFocus()
        submit()

    def _ai_copy(self):
        """Copy the newest assistant turn, reporting clipboard failures."""
        answer = next(
            (
                str(message.get("content") or "")
                for message in reversed(self._ai_chat().messages)
                if message.get("role") == "assistant"
                and str(message.get("content") or "").strip()
            ),
            "",
        )
        if not answer:
            return
        try:
            clipboard = QApplication.clipboard()
            if clipboard is None:
                raise RuntimeError(self.tr("Clipboard is unavailable."))
            clipboard.setText(answer)
        except Exception as exc:  # noqa: BLE001
            self.show_toast(self.tr("Copy failed"), str(exc), "error")
            return
        self.show_toast(self.tr("Answer copied"), "", "success")

    def _ai_open_settings(self):
        self._on_section("settings")
        try:
            self._switch_settings("ai")
        except Exception:  # noqa: BLE001
            pass

    def _ai_local_history(self):
        """Prior user questions, for local-assistant follow-up context."""
        try:
            return [
                str(m.get("content") or "")
                for m in self._ai_chat().messages
                if m.get("role") == "user"
            ]
        except Exception:  # noqa: BLE001
            return []

    def _ai_answer_local(
        self,
        question,
        device=None,
        log_tail=None,
        history=None,
        include_device=True,
        include_log=True,
        include_docs=True,
        defer_ui=False,
        device_key=_AI_UNSET,
        action_sink=None,
        probes=None,
    ):
        """Append only the assistant turn for a local knowledge-base answer.

        ``include_device`` and ``include_log`` are explicit so disabling a
        context toggle can never fall back to reading that context here.
        ``include_docs`` does the same for the operation-notes index: off
        builds the assistant with no corpus at all.
        ``probes`` is an optional, already-collected live device snapshot
        (gathered on the caller's worker thread) used only for a
        ``device_status`` turn; when it is not supplied the probe runs here.
        ``defer_ui`` is used by the submission worker: transcript persistence
        happens here, while widgets and toasts are handled back on the GUI
        thread by ``_ai_finish``.
        """
        if not question:
            return False
        try:
            flows = bridge.flow_list() or []
        except Exception:  # noqa: BLE001
            flows = []
        if include_docs:
            assistant = ai_assistant.FlashPilotAssistant.from_default(
                flows=flows,
                translate=lambda text: self.tr(text),
            )
        else:
            # Notes toggle off: no index at all, so a disabled toggle can
            # never fall back to reading the notes.
            assistant = ai_assistant.FlashPilotAssistant(
                flows=flows,
                translate=lambda text: self.tr(text),
            )
        if device_key is _AI_UNSET:
            device_key = (
                device.get("device_key") if isinstance(device, dict) else None
            ) or getattr(self, "_display_key", None)
        if include_device and device is None:
            device = self._ai_device_state_for_key(device_key)
        elif not include_device:
            device = None
        if include_log and log_tail is None:
            try:
                log_lines = int(self.settings.value("ai_log_lines", 120))
            except (TypeError, ValueError):
                log_lines = 120
            log_tail = self.ai_log_tail(log_lines, device_key=device_key)
        elif not include_log:
            log_tail = ""

        intent = assistant.intent(question, log_tail=log_tail)
        if intent == "device_status" and probes is None:
            # USB/ADB probing belongs to the caller's worker thread. Only the
            # composed, serial-masked answer reaches the persisted transcript.
            probes = _ai_probe_snapshot(device_key)
        result = assistant.ask(
            question,
            log_tail=log_tail,
            device=device,
            flows=flows,
            history=history,
            probes=probes,
        )
        if not result.complete:
            ai_audit.log_event(
                "refusal", question=question, provider="local", intent=intent
            )
            if not defer_ui:
                self.show_toast(
                    self.tr("Assistant has no answer"),
                    self.tr("No matching FlashPilot knowledge yet."),
                    "warning",
                )
            return False
        action = getattr(result, "action", None)
        if isinstance(action, dict) and action.get("type") == "quit":
            if _ai_flows_running() > 0:
                result.answer = assistant._tr(ai_assistant._QUIT_BLOCKED_SOURCE)
                action = None
        elif isinstance(action, dict) and action.get("type") == "set_language":
            target_code = i18n.language_code(action.get("language"))
            if target_code:
                # The confirmation is already in the newly selected language.
                template = i18n.translate_for(
                    target_code, ai_assistant._LANGUAGE_CHANGED_SOURCE
                )
                result.answer = template.format(
                    language=action.get("language_name")
                    or ai_assistant.languages.language_for(target_code).name
                )
        result.action = action
        text = result.answer
        if result.corrections:
            text = "\n\n".join(result.corrections) + "\n\n" + text
        if result.sources:
            text = (
                text
                + "\n\n"
                + self.tr("Sources: {sources}").format(
                    sources=", ".join(result.sources)
                )
            )
        self._ai_chat().append("assistant", text)
        ai_audit.log_event(
            "local", question=question, provider="local", intent=intent
        )
        if action_sink is not None and action:
            action_sink.append(action)
        if not defer_ui:
            self._ai_render_history()
            if action:
                self._ai_apply_action(action)
        return True

    def _ai_ask_local(self):
        """Record and answer a question with the local text knowledge base."""
        if getattr(self, "_ai_busy", False):
            return
        question = self._ai_input.toPlainText().strip()
        if not question:
            return
        if self._ai_assistant_intent(question) in (
            "device_status", "language", "quit",
        ):
            # Match the send path: probing, control-command answers and their
            # UI action stay on the worker/`_ai_finish` lifecycle so the GUI
            # thread is never touched from a worker.
            self._ai_submit(
                self._ai_input,
                getattr(self, "_ai_view", None),
                getattr(self, "_ai_send_btn", None),
                getattr(self, "_ai_stop_btn", None),
                force_local=True,
            )
            return
        include_device = self.settings.value("ai_include_device", True, type=bool)
        include_log = self.settings.value("ai_include_log", True, type=bool)
        include_docs = self.settings.value("ai_include_docs", True, type=bool)
        try:
            log_lines = int(self.settings.value("ai_log_lines", 120))
        except (TypeError, ValueError):
            log_lines = 120
        device_key, device, log_tail = self._ai_context_snapshot(
            log_lines, include_device=include_device, include_log=include_log
        )
        history = self._ai_local_history()
        self._ai_chat().append("user", question)
        self._ai_render_history()
        self._ai_answer_local(
            question,
            device=device,
            log_tail=log_tail,
            history=history,
            include_device=include_device,
            include_log=include_log,
            include_docs=include_docs,
            device_key=device_key,
        )

    def _ai_diagnose(self):
        if getattr(self, "_ai_busy", False):
            return
        prompt = self.tr(
            "Explain exactly why the last operation failed, using the console "
            "tail and the selected device."
        )
        self._ai_input.setPlainText(prompt)
        self._ai_input.setFocus()
        self._ai_send()

    def _ai_attach(self):
        from PyQt6.QtWidgets import QFileDialog

        path, _ = QFileDialog.getOpenFileName(
            self,
            self.tr("Attach a file"),
            "",
            self.tr("Text files (*.txt *.log *.md *.json);;All files (*)"),
        )
        if not path:
            return
        try:
            with open(path, encoding="utf-8", errors="replace") as fh:
                content = fh.read(8000)
        except OSError as exc:
            self.show_toast(self.tr("Attach failed"), str(exc), "error")
            return
        content = ai_guard.redact(content)
        name = os.path.basename(path)
        existing = self._ai_input.toPlainText()
        suffix = f"\n\n--- attached: {name} ---\n{content}\n--- end ---\n"
        self._ai_input.setPlainText((existing + suffix).strip())
        self._ai_input.setFocus()

    # ------------------------------------------------------------------
    # Voice recording (ChatGPT-style mic button)
    # ------------------------------------------------------------------
    def _ai_sweep_temp_recordings(self):
        """Remove only abandoned advisor WAVs, never other temp files."""
        directory = tempfile.gettempdir()
        cutoff = time.time() - _AI_RECORDING_STALE_SECONDS
        active = os.path.abspath(getattr(self, "_ai_recording_path", "") or "")
        try:
            entries = os.scandir(directory)
        except OSError:
            return
        with entries:
            for entry in entries:
                if (
                    not entry.name.startswith(_AI_RECORDING_PREFIX)
                    or not entry.name.endswith(".wav")
                ):
                    continue
                try:
                    if not entry.is_file(follow_symlinks=False):
                        continue
                    if active and os.path.abspath(entry.path) == active:
                        continue
                    if entry.stat(follow_symlinks=False).st_mtime >= cutoff:
                        continue
                    os.remove(entry.path)
                except OSError:
                    # Another process may have removed it, or it may still be
                    # owned by a running recorder. Cleanup is best-effort only.
                    continue

    def _ai_toggle_recording(self):
        """Start or stop voice recording. On stop, transcribe and fill input."""
        # QMediaRecorder.record() is asynchronous: recorderState() still reports
        # StoppedState for a moment after the call, so the state enum cannot be
        # used to decide between start and stop. Track it ourselves.
        if getattr(self, "_ai_recording", False):
            self._ai_stop_recording()
        else:
            self._ai_start_recording()

    def _ai_start_recording(self):
        """Start recording audio from the default microphone."""
        if getattr(self, "_ai_recording", False):
            return
        self._ai_recording = True
        try:
            # Optional dependency: importing QtMultimedia loads libpulse and
            # friends, so keep it out of module import time / non-audio paths.
            from PyQt6.QtMultimedia import (
                QAudioInput,
                QMediaCaptureSession,
                QMediaFormat,
                QMediaRecorder,
            )

            # Tear down any previous session so we never stack recorders.
            self._ai_teardown_recorder()

            self._ai_audio_input = QAudioInput()
            self._ai_capture_session = QMediaCaptureSession()
            self._ai_capture_session.setAudioInput(self._ai_audio_input)

            self._ai_recorder = QMediaRecorder()
            self._ai_capture_session.setRecorder(self._ai_recorder)
            self._ai_recorder.errorOccurred.connect(
                lambda _err, msg: self._ai_recorder_failed(msg)
            )

            # Configure WAV format.
            fmt = QMediaFormat()
            fmt.setFileFormat(QMediaFormat.FileFormat.Wave)
            fmt.setAudioCodec(QMediaFormat.AudioCodec.Wave)
            self._ai_recorder.setMediaFormat(fmt)
            self._ai_recorder.setAudioSampleRate(16000)
            self._ai_recorder.setAudioChannelCount(1)

            # Temp file for recording.
            fd, path = tempfile.mkstemp(
                prefix=_AI_RECORDING_PREFIX, suffix=".wav"
            )
            os.close(fd)
            os.remove(path)  # recorder will create it
            self._ai_recording_path = path
            self._ai_recorder.setOutputLocation(QUrl.fromLocalFile(path))

            self._ai_set_recording_ui(True)
            self._ai_recorder.record()
        except Exception as exc:  # noqa: BLE001
            self._ai_recording = False
            self._ai_teardown_recorder()
            self._ai_set_recording_ui(False)
            self.show_toast(self.tr("Recording failed"), str(exc), "error")

    def _ai_stop_recording(self):
        """Stop recording and transcribe the result."""
        self._ai_recording = False
        recorder = getattr(self, "_ai_recorder", None)
        path = getattr(self, "_ai_recording_path", None)
        self._ai_set_recording_ui(False)
        if recorder is None:
            return
        try:
            recorder.stop()
        except Exception:  # noqa: BLE001
            pass
        # Transcription runs off the UI thread and waits for the muxer to
        # flush the file, so no arbitrary delay is needed here.
        if path:
            self._ai_transcribe(path)

    def _ai_recorder_failed(self, message=""):
        """Stop cleanly when the recorder backend reports an error."""
        if not getattr(self, "_ai_recording", False):
            return
        self._ai_recording = False
        self._ai_set_recording_ui(False)
        self._ai_teardown_recorder()
        self.show_toast(
            self.tr("Recording failed"), str(message or "").strip(), "error"
        )

    def _ai_teardown_recorder(self):
        """Release the previous capture objects and drop any stale temp file."""
        recorder = getattr(self, "_ai_recorder", None)
        if recorder is not None:
            try:
                recorder.stop()
            except Exception:  # noqa: BLE001
                pass
        self._ai_recorder = None
        session = getattr(self, "_ai_capture_session", None)
        if session is not None:
            try:
                session.setRecorder(None)
                session.setAudioInput(None)
            except Exception:  # noqa: BLE001
                pass
        self._ai_capture_session = None
        self._ai_audio_input = None
        stale = getattr(self, "_ai_recording_path", None)
        if stale and not getattr(self, "_ai_recording", False):
            try:
                os.remove(stale)
            except OSError:
                pass
            self._ai_recording_path = None

    def _ai_set_recording_ui(self, recording):
        """Swap the mic buttons between record and stop states."""
        for btn, idle_tooltip in (
            (getattr(self, "_ai_mic_btn", None),
             self.tr("Record voice (Ctrl+Shift+M)")),
            (getattr(self, "_ai_panel_mic_btn", None), self.tr("Record voice")),
        ):
            if btn is None:
                continue
            btn.set_recording(recording)
            btn.setAccessibleName(
                self.tr("Stop recording") if recording else self.tr("Record voice")
            )
            btn.setToolTip(
                self.tr("Stop recording") if recording else idle_tooltip
            )
        if getattr(self, "_ai_status", None) is not None:
            self._ai_status.setText(
                self.tr("Recording\u2026 speak now") if recording
                else self.tr("Ready")
            )
        if getattr(self, "_ai_panel_status", None) is not None:
            self._ai_panel_status.setText(
                self.tr("Recording\u2026") if recording else self.tr("Ready")
            )

    def _ai_transcribe(self, audio_path):
        """Transcribe the recorded audio and fill the input field."""
        cfg = self._ai_config()
        language = str(self.settings.value("ai_language", "") or "")
        if getattr(self, "_ai_status", None) is not None:
            self._ai_status.setText(self.tr("Transcribing\u2026"))
        if getattr(self, "_ai_panel_status", None) is not None:
            self._ai_panel_status.setText(self.tr("Transcribing\u2026"))

        def wait_for_file(path, timeout=5.0):
            """Wait until the muxer finished writing a non-empty file."""
            import time as _time
            deadline = _time.monotonic() + timeout
            last = -1
            while _time.monotonic() < deadline:
                try:
                    size = os.path.getsize(path)
                except OSError:
                    size = 0
                if size > 44 and size == last:  # > WAV header, size stable
                    return size
                last = size
                _time.sleep(0.2)
            return last

        def work():
            error = None
            text = ""
            try:
                size = wait_for_file(audio_path)
                if size <= 44:
                    error = self.tr("Nothing was recorded \u2014 check the microphone.")
                else:
                    text = bridge.ai_transcribe(
                        audio_path,
                        base_url=cfg.base_url,
                        api_key=cfg.api_key,
                        model=cfg.model,
                        language=language,
                        timeout=cfg.timeout,
                    )
            except Exception as exc:  # noqa: BLE001
                status = getattr(exc, "status", None)
                error = str(exc)
                if status in (404, 405):
                    error = self.tr(
                        "This provider has no audio transcription endpoint. "
                        "Use an OpenAI key (or a compatible server) for voice input."
                    )
                elif status == 402:
                    error = self.tr(
                        "Voice input needs provider credit \u2014 OpenRouter requires "
                        "a $0.50 audio balance. Top up or use an OpenAI key."
                    )
            finally:
                try:
                    os.remove(audio_path)
                except OSError:
                    pass
                if getattr(self, "_ai_recording_path", None) == audio_path:
                    self._ai_recording_path = None

            def finish():
                self._ai_teardown_recorder()
                if error:
                    self._ai_set_recording_ui(False)
                    self.show_toast(self.tr("Transcription failed"), error, "error")
                else:
                    self._ai_append_transcription(text)
                    self._ai_set_recording_ui(False)

            self._ui.ui.emit(finish)

        threading.Thread(target=work, daemon=True).start()

    def _ai_append_transcription(self, text):
        existing = self._ai_input.toPlainText().strip()
        was_empty = not existing
        if existing:
            self._ai_input.setPlainText(existing + " " + text)
        else:
            self._ai_input.setPlainText(text)
        self._ai_input.setFocus()
        if was_empty and not getattr(self, "_ai_busy", False):
            # ChatGPT-style voice: a lone spoken question goes straight to the
            # advisor instead of sitting unsubmitted in the box.
            self._ai_send()

    def _ai_stop(self):
        self._ai_cancel.set()
        for btn in (getattr(self, "_ai_stop_btn", None),
                    getattr(self, "_ai_panel_stop_btn", None)):
            if btn is not None:
                btn.setEnabled(False)

    def _ai_refresh_sessions(self):
        combo = getattr(self, "_ai_session_combo", None)
        if combo is None:
            return
        manager = self._ai_session_manager()
        combo.blockSignals(True)
        combo.clear()
        for name in manager.list_names():
            combo.addItem(name)
        idx = combo.findText(manager.active_name)
        if idx >= 0:
            combo.setCurrentIndex(idx)
        combo.blockSignals(False)
        try:
            combo.currentTextChanged.disconnect(self._ai_session_switched)
        except TypeError:
            pass
        combo.currentTextChanged.connect(self._ai_session_switched)

    def _ai_session_switched(self, name):
        if not name:
            return
        manager = self._ai_session_manager()
        if name == manager.active_name:
            return
        manager.switch(name)
        self.settings.setValue("ai_active_session", manager.active_name)
        self._ai_render_history()
        self._ai_render_suggestions([])

    def _ai_session_new(self):
        manager = self._ai_session_manager()
        name = manager.create(self.tr("New chat"))
        self.settings.setValue("ai_active_session", name)
        self._ai_refresh_sessions()
        opener = self.tr(
            "What on your mind today? Tell me what you are chasing \u2014 a "
            "flashing bootloader, a failed FRP, a stuck download mode \u2014 and "
            "I will walk it through in plain terms."
        )
        self._ai_chat().append("assistant", opener)
        self._ai_render_history()
        self._ai_render_suggestions([])

    def _ai_session_rename(self):
        from PyQt6.QtWidgets import QInputDialog

        manager = self._ai_session_manager()
        new_name, ok = QInputDialog.getText(
            self, self.tr("Rename session"), self.tr("New name:"),
            text=manager.active_name,
        )
        if not ok or not new_name.strip():
            return
        manager.rename(manager.active_name, new_name.strip())
        self.settings.setValue("ai_active_session", manager.active_name)
        self._ai_refresh_sessions()

    def _ai_session_delete(self):
        manager = self._ai_session_manager()
        manager.delete(manager.active_name)
        self.settings.setValue("ai_active_session", manager.active_name)
        self._ai_refresh_sessions()
        self._ai_render_history()
        self._ai_render_suggestions([])

    def _ai_session_export(self):
        from PyQt6.QtWidgets import QFileDialog

        manager = self._ai_session_manager()
        path, _ = QFileDialog.getSaveFileName(
            self, self.tr("Export session"), f"{manager.active_name}.md",
            self.tr("Markdown (*.md)"),
        )
        if not path:
            return
        try:
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(manager.export_markdown())
        except OSError as exc:
            self.show_toast(self.tr("Export failed"), str(exc), "error")
            return
        self.show_toast(
            self.tr("Session exported"), path, "success"
        )

    def _ai_clear_history(self):
        self._ai_chat().clear()
        self._ai_render_history()
        self._ai_render_suggestions([])
        self._ai_refresh_history_note()
        self.show_toast(
            self.tr("Chat history deleted"),
            self.tr("The advisor transcript was removed from this machine."),
            "success",
        )

    def _ai_audit_summary_text(self, counts=None):
        """Human-readable event counts, with no question text or identifiers."""
        counts = ai_audit.summary() if counts is None else counts
        if not counts:
            return self.tr("No audit events recorded.")
        return "\n".join(
            f"{event}: {counts[event]}" for event in sorted(counts)
        )

    def _ai_show_audit(self):
        """Show the local advisor audit summary and its explicit clear action."""
        dialog = QDialog(self)
        dialog.setWindowTitle(self.tr("AI audit trail"))
        dialog.setModal(False)
        layout = QVBoxLayout(dialog)
        layout.setContentsMargins(16, 16, 16, 16)
        layout.setSpacing(12)

        summary = QPlainTextEdit()
        summary.setReadOnly(True)
        summary.setPlainText(self._ai_audit_summary_text())
        summary.setStyleSheet(
            f"QPlainTextEdit {{ background:{C['inset']}; color:{C['text']};"
            f" border:1px solid {C['border']}; border-radius:10px;"
            f" padding:8px; font-size:12px; }}"
        )
        layout.addWidget(summary)

        buttons = QHBoxLayout()
        buttons.setSpacing(8)
        clear_btn = QPushButton(self.tr("Clear audit trail"))
        clear_btn.setStyleSheet(_btn_danger())
        clear_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        clear_btn.clicked.connect(lambda: self._ai_clear_audit(dialog))
        buttons.addWidget(clear_btn)
        buttons.addStretch(1)
        close_btn = QPushButton(self.tr("Close"))
        close_btn.setStyleSheet(_btn_ghost())
        close_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        close_btn.clicked.connect(dialog.close)
        buttons.addWidget(close_btn)
        layout.addLayout(buttons)

        self._ai_audit_dialog = dialog
        self._ai_audit_summary = summary
        self._ai_audit_clear_btn = clear_btn
        dialog.resize(380, 220)
        dialog.show()
        dialog.raise_()
        dialog.activateWindow()

    def _ai_clear_audit(self, dialog=None):
        """Clear audit events after confirmation; never overstate the result."""
        counts = ai_audit.summary()
        if not counts:
            self.show_toast(
                self.tr("Audit trail"),
                self.tr("No audit events to clear."),
                "info",
            )
            return
        parent = dialog if dialog is not None else self
        answer = QMessageBox.question(
            parent,
            self.tr("Clear audit trail?"),
            self.tr("Delete all advisor audit events from this machine?"),
            QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.Cancel,
            QMessageBox.StandardButton.Cancel,
        )
        if answer != QMessageBox.StandardButton.Yes:
            return
        try:
            removed = ai_audit.clear()
            remaining = ai_audit.summary()
        except Exception as exc:  # noqa: BLE001 - honest UI even for test/custom stores
            self.show_toast(
                self.tr("Audit trail not cleared"), str(exc), "error"
            )
            return
        if remaining:
            if dialog is not None and hasattr(self, "_ai_audit_summary"):
                self._ai_audit_summary.setPlainText(
                    self._ai_audit_summary_text(remaining)
                )
            self.show_toast(
                self.tr("Audit trail not cleared"),
                self.tr("Audit events are still recorded."),
                "error",
            )
            return
        if dialog is not None and hasattr(self, "_ai_audit_summary"):
            self._ai_audit_summary.setPlainText(
                self._ai_audit_summary_text({})
            )
        self.show_toast(
            self.tr("Audit trail cleared"),
            self.tr("Audit events removed: {count}").format(count=removed),
            "success",
        )

    def _ai_render_suggestions(self, suggestions=None):
        box = getattr(self, "_ai_suggest_box", None)
        if box is None:
            return
        if suggestions is not None:
            self._ai_suggestions = list(suggestions or [])
        suggestions = self._ai_suggestions
        # Remove everything except the label (index 0).
        while box.count() > 1:
            item = box.takeAt(1)
            if item.widget() is not None:
                item.widget().deleteLater()
        if not suggestions:
            self._ai_suggest_label.setText(self.tr("Suggested flows: (none)"))
            self._ai_suggest_label.setStyleSheet(
                f"color:{C['mute']}; font-size:10px;"
            )
            return
        self._ai_suggest_label.setText(self.tr("Suggested flows:"))
        self._ai_suggest_label.setStyleSheet(
            f"color:{C['dim']}; font-size:10px; font-weight:700;"
        )
        for suggestion in suggestions[:6]:
            btn = QPushButton(suggestion.label)
            btn.setStyleSheet(_btn_ghost())
            btn.setCursor(Qt.CursorShape.PointingHandCursor)
            btn.setToolTip(
                f"{suggestion.reason}\n\n"
                f"Flow: {suggestion.key}  ·  {suggestion.mode}\n"
                f"Read-only: opens the page, does not run anything."
            )
            btn.clicked.connect(
                lambda _checked=False, s=suggestion: self._ai_open_suggestion(s)
            )
            box.addWidget(btn)

    def _ai_open_suggestion(self, suggestion):
        section = getattr(suggestion, "section", "") or "general"
        if section not in getattr(self, "_section_index", {}):
            section = "general"
        self._on_section(section)
        self.show_toast(
            self.tr("Suggested flow"),
            self.tr("Look for '{label}' ({key}) on this page.").format(
                label=suggestion.label, key=suggestion.key
            ),
            "info",
        )

    def _ai_send(self):
        self._ai_submit(
            self._ai_input,
            getattr(self, "_ai_view", None),
            getattr(self, "_ai_send_btn", None),
            getattr(self, "_ai_stop_btn", None),
        )

    def _ai_panel_send(self):
        self._ai_submit(
            getattr(self, "_ai_panel_input", None),
            getattr(self, "_ai_panel_view", None),
            getattr(self, "_ai_panel_send_btn", None),
            getattr(self, "_ai_panel_stop_btn", None),
        )

    def _ai_submit(self, input_widget, view, send_btn, stop_btn, force_local=False):
        """Send whatever is in *input_widget*, streaming into *view*.

        Shared by the page and the floating panel so both surfaces use one
        transcript, one provider config and one cancel event. All provider and
        local-assistant work happens on the worker, never on the GUI thread.
        """
        global _ACTIVE_AI_CANCEL
        if getattr(self, "_ai_busy", False) or input_widget is None:
            return
        question = input_widget.toPlainText().strip()
        if not question:
            return
        ready, reason = self._ai_ready()
        cfg = self._ai_config()
        include_device = self.settings.value("ai_include_device", True, type=bool)
        include_log = self.settings.value("ai_include_log", True, type=bool)
        include_docs = self.settings.value("ai_include_docs", True, type=bool)
        try:
            log_lines = int(self.settings.value("ai_log_lines", 120))
        except (TypeError, ValueError):
            log_lines = 120
        device_key, device, log_tail = self._ai_context_snapshot(
            log_lines,
            include_device=include_device,
            include_log=include_log,
        )
        history = self._ai_chat().messages
        local_history = self._ai_local_history()
        language = i18n.current_language()

        # Every path records the question exactly once. The local helper only
        # appends its assistant turn; the cloud turn is appended by _ai_finish.
        self._ai_chat().append("user", question)
        input_widget.clear()
        self._ai_begin_reply(view)

        self._ai_busy = True
        self._ai_cancel = threading.Event()
        _ACTIVE_AI_CANCEL = self._ai_cancel
        cancel = self._ai_cancel
        for button in (getattr(self, "_ai_send_btn", None),
                       getattr(self, "_ai_panel_send_btn", None)):
            if button is not None:
                button.setEnabled(False)
        self._ai_refresh_action_state()
        if stop_btn is not None:
            stop_btn.setEnabled(True)
        if getattr(self, "_ai_status", None) is not None:
            self._ai_status.setText(self.tr("Thinking…"))
        if getattr(self, "_ai_panel_status", None) is not None:
            self._ai_panel_status.setText(self.tr("Thinking…"))

        def work():
            pieces: list[str] = []
            usage: dict = {}
            suggestions: list = []
            dropped: list[str] = []
            error = None
            local = False
            answered = None
            action = None
            actions: list = []
            probes: list[dict] = []
            try:
                intent = self._ai_assistant_intent(question, log_tail)
                # The live identity probe runs here, on the worker, exactly
                # once per submission: the GUI thread never probes, and the
                # device-status branch reuses this snapshot instead of
                # probing a second time.
                if include_device and device_key:
                    probes = _ai_probe_snapshot(device_key)
                    _ai_merge_probe(device, probes, device_key)
                if force_local or not ready or intent in (
                    "greeting", "farewell", "capability", "off_topic",
                    "language", "quit",
                ):
                    local = True
                    answered = self._ai_answer_local(
                        question,
                        device=device,
                        log_tail=log_tail,
                        history=local_history,
                        include_device=include_device,
                        include_log=include_log,
                        include_docs=include_docs,
                        defer_ui=True,
                        device_key=device_key,
                        action_sink=actions,
                        probes=probes,
                    )
                    if actions:
                        action = actions[-1]
                else:
                    flows = bridge.flow_list() or []
                    index = ai_retrieval.default_index() if include_docs else None
                    built = ai_context.build_messages(
                        question,
                        flows=flows,
                        device=device,
                        log_tail=log_tail,
                        history=history,
                        index=index,
                        include_docs=include_docs,
                        log_lines=log_lines,
                        language=language,
                    )
                    dropped = list(built.dropped)
                    suggestions = ai_classify.classify(
                        log_tail, flows if isinstance(flows, list) else [], question
                    )
                    ai_audit.log_event(
                        "request",
                        question=question,
                        provider=cfg.preset_id,
                        model=cfg.model,
                        input_tokens=built.input_tokens,
                        docs=built.used_docs,
                        causes=built.matched_causes,
                    )
                    for chunk in ai_provider.stream_chat(
                        cfg, built.messages, cancel=cancel.is_set,
                        usage_out=usage,
                    ):
                        pieces.append(chunk)
                        self._ui.ui.emit(
                            lambda c=chunk: self._ai_append_chunk(c, view)
                        )
            except Exception as exc:  # noqa: BLE001
                error = str(exc)
            finally:
                # One completion emission for success, a broken stream, and
                # setup errors alike. In particular, suggestions is always
                # bound and _ai_finish always restores the busy/buttons state.
                text = "".join(pieces).strip()
                self._ui.ui.emit(
                    lambda: self._ai_finish(
                        text,
                        usage,
                        error,
                        question,
                        view,
                        suggestions,
                        dropped=dropped,
                        local=local,
                        answered=answered,
                        reason=reason,
                        action=action,
                    )
                )

        threading.Thread(target=work, daemon=True).start()

    def _ai_finish(
        self,
        text,
        usage,
        error,
        question,
        view=None,
        suggestions=None,
        dropped=None,
        local=False,
        answered=None,
        reason="",
        action=None,
    ):
        global _ACTIVE_AI_CANCEL
        self._ai_busy = False
        timer = getattr(self, "_ai_chunk_timer", None)
        if timer is not None:
            timer.stop()
        self._ai_flush_chunks()
        self._ai_chunk_buffer = []
        self._ai_streaming = ""
        if _ACTIVE_AI_CANCEL is getattr(self, "_ai_cancel", None):
            _ACTIVE_AI_CANCEL = None
        for btn in (getattr(self, "_ai_stop_btn", None),
                    getattr(self, "_ai_panel_stop_btn", None)):
            if btn is not None:
                btn.setEnabled(False)
        if error:
            # A broken provider stream is part of the conversation, not a
            # transient overlay: keep partial output and the failure together
            # so rebuilding either transcript view cannot lose the error.
            error_text = self.tr("Error: {error}").format(
                error=str(error).replace("\n", " ")
            )
            text = f"{text}\n\n{error_text}" if text else error_text
        if text:
            self._ai_chat().append("assistant", text)
        if usage.get("truncated"):
            self._ai_chat().append(
                "assistant", self.tr("Answer was cut off by the token limit.")
            )
        if dropped:
            self._ai_chat().append(
                "assistant",
                self.tr("Context trimmed: {labels}").format(
                    labels=", ".join(self.tr(str(label)) for label in dropped)
                ),
            )
        if local:
            if answered is False:
                self.show_toast(
                    self.tr("Assistant has no answer"),
                    self.tr("No matching FlashPilot knowledge yet."),
                    "warning",
                )
                self.show_toast(self.tr("Advisor unavailable"), reason, "warning")
                self._ai_open_settings()
        elif error:
            ai_audit.log_event(
                "error", question=question, provider=self._ai_config().preset_id,
                detail=error,
            )
            self.show_toast(self.tr("Advisor error"), error, "error")
        else:
            ai_audit.log_event(
                "reply", question=question,
                provider=self._ai_config().preset_id,
                tokens_in=usage.get("in"),
                tokens_out=usage.get("out"),
                chars=len(text),
            )
        md = self._ai_build_markdown(self._ai_chat().messages)
        follow = getattr(self, "_ai_stream_follow", {})
        for target in self._ai_views():
            bar = target.verticalScrollBar()
            previous = bar.value()
            following = previous >= bar.maximum() - 4
            follow[target] = following
            target.setMarkdown(md)
            if following:
                self._ai_scroll_bottom(target)
            else:
                bar.setValue(min(previous, bar.maximum()))
        self._ai_render_suggestions(suggestions)
        self._ai_refresh_status()
        if action:
            self._ai_apply_action(action)

    def _ai_apply_action(self, action):
        """Apply a deterministic assistant/advisor housekeeping action.

        Only UI housekeeping is allowed here: switching the selected interface
        language (persisted like the Settings picker) or quitting FlashPilot.
        Device operations are never possible through this path.
        """
        if not isinstance(action, dict):
            return False
        kind = action.get("type")
        if kind == "set_language":
            code = i18n.language_code(action.get("language"))
            try:
                supported = {
                    str(row.get("code"))
                    for row in i18n.available_languages()
                    if isinstance(row, dict)
                }
            except Exception:  # noqa: BLE001
                supported = set()
            if not supported:
                supported = {
                    lang.code for lang in ai_assistant.languages.LANGUAGES
                }
            if not code or code not in supported:
                return False
            try:
                self.settings.setValue("ui_language", code)
            except Exception:  # noqa: BLE001
                pass
            if code != i18n.current_language():
                self._switch_ui_language(code)
            return True
        if kind == "quit":
            if _ai_flows_running() > 0:
                return False
            QTimer.singleShot(0, self.close)
            return True
        return False

    # ------------------------------------------------------------------
    # Settings handlers (AI section)
    # ------------------------------------------------------------------
    def _ai_on_preset_changed(self, preset_id):
        self.settings.setValue("ai_preset", preset_id)
        chosen = ai_provider.preset(preset_id)
        if hasattr(self, "_ai_base_url"):
            self._ai_base_url.setText(chosen.base_url)
        if hasattr(self, "_ai_model"):
            self._ai_model.setText(chosen.model)
        self.settings.setValue("ai_base_url", chosen.base_url)
        self.settings.setValue("ai_model", chosen.model)
        self._ai_refresh_key_state()
        self._ai_refresh_status()

    def _ai_save_key(self):
        preset_id = self.settings.value("ai_preset", "openai") or "openai"
        key = self._ai_key.text().strip()
        if not key:
            return
        try:
            ai_keys.set_key(str(preset_id), key)
        except RuntimeError as exc:
            self.show_toast(self.tr("Key not saved"), str(exc), "error")
            return
        self._ai_key.clear()
        self._ai_config_cache = None
        self._ai_refresh_key_state()
        self._ai_refresh_status()
        self.show_toast(
            self.tr("API key saved"),
            self.tr("Stored in the system keyring — never in a config file."),
            "success",
        )

    def _ai_clear_key(self):
        preset_id = self.settings.value("ai_preset", "openai") or "openai"
        ai_keys.delete_key(str(preset_id))
        self._ai_config_cache = None
        self._ai_refresh_key_state()
        self._ai_refresh_status()
        self.show_toast(self.tr("API key removed"), "", "success")

    def _ai_refresh_key_state(self):
        label = getattr(self, "_ai_key_state", None)
        if label is None:
            return
        preset_id = str(self.settings.value("ai_preset", "openai") or "openai")
        usable, reason = ai_keys.available()
        if not usable:
            label.setText(f"✕ {reason}")
            label.setStyleSheet(f"color:{C['err']}; font-size:11px;")
            return
        key = ai_keys.get_key(preset_id)
        if key:
            label.setText(self.tr("Stored: {masked}").format(masked=ai_keys.mask_key(key)))
            label.setStyleSheet(f"color:{C['ok']}; font-size:11px;")
        else:
            label.setText(self.tr("No key stored for this provider."))
            label.setStyleSheet(f"color:{C['warn']}; font-size:11px;")

    def _ai_test_connection(self):
        ready, reason = self._ai_ready()
        if not ready:
            self.show_toast(self.tr("Advisor unavailable"), reason, "warning")
            return
        cfg = self._ai_config()
        self.show_toast(
            self.tr("Testing connection"),
            self.tr("Sending a short request to {provider}…").format(
                provider=ai_provider.preset(cfg.preset_id).label
            ),
            "info",
        )

        def work():
            try:
                reply = ai_provider.complete(
                    cfg, [{"role": "user", "content": "Reply with OK."}]
                )
                text = reply.strip()[:120] or "OK"
                self._ui.ui.emit(
                    lambda: self.show_toast(
                        self.tr("Connection OK"), text, "success"
                    )
                )
                ai_audit.log_event(
                    "test", provider=cfg.preset_id, model=cfg.model, chars=len(reply)
                )
            except Exception as exc:  # noqa: BLE001
                message = str(exc)
                self._ui.ui.emit(
                    lambda: self.show_toast(
                        self.tr("Connection failed"), message, "error"
                    )
                )
                ai_audit.log_event(
                    "test_error", provider=cfg.preset_id, detail=message
                )

        threading.Thread(target=work, daemon=True).start()
