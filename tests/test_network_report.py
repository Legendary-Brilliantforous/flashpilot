"""Network report helpers + Device Model log-dedup regression tests.

Covers the two fixes that landed after the console spam + transient
``Network type: Unknown`` diagnosis:

1. ``_format_signal`` / ``_data_state_name`` / ``_reg_state`` — pure parsers
   over the raw ``dumpsys`` / telephony strings the network report reads.
2. ``FlashPilotWindow._publish_model`` — logs ``Device Model:`` once per
   (serial, model) instead of re-logging on every 3 s ADB poll.
"""
import types

from python.gui.qt_app import (
    _data_state_name,
    _format_signal,
    _reg_state,
)


# Real captured from the attached MediaTek CM8700Plus (UMTS/HSPA, RSRP -113 dBm).
LIVE_SIGNAL = (
    "mSignalStrength=SignalStrength: 99 99 -120 -160 -120 -160 -1 99 -113 -14 115 0 0 "
    "2147483647 99 255 2147483647 gsm|lte use_rsrp_and_rssnr_for_lte_level  "
    "[-128, -118, -108, -98] [-115, -105, -95, -85]"
)
UNKNOWN_SIGNAL = (
    "mSignalStrength=SignalStrength: 99 99 -120 -160 -120 -160 -1 99 99 -1 "
    "2147483647 0 0 0 99 255 2147483647 gsm|lte"
)
GSM_SIGNAL = "mSignalStrength=SignalStrength: 18 99 -40"


def test_format_signal_parses_live_lte_rsrp():
    assert _format_signal(LIVE_SIGNAL) == "RSRP -113 dBm (level 2/4)"


def test_format_signal_returns_empty_on_unknown_sentinels():
    # 99/-1/INT_MAX mean "unknown" in Android's SignalStrength fields.
    assert _format_signal(UNKNOWN_SIGNAL) == ""


def test_format_signal_parses_gsm_rssi():
    assert _format_signal(GSM_SIGNAL) == "RSSI 18/31 (level 4/4)"


def test_format_signal_returns_empty_without_signal_strength():
    assert _format_signal("") == ""
    assert _format_signal("radio nothing here") == ""


def test_data_state_name_mapping():
    assert _data_state_name(0) == "disconnected"
    assert _data_state_name(1) == "connecting"
    assert _data_state_name(2) == "connected"
    assert _data_state_name(3) == "suspended"
    # Values outside the telephony enum (and unparsable input) degrade safely.
    assert _data_state_name(99) == "unknown"
    assert _data_state_name(None) == ""
    assert _data_state_name("bogus") == ""


def test_reg_state_parses_voice_and_data():
    assert _reg_state("mVoiceRegState=0(IN_SERVICE)", "voice") == "IN_SERVICE"
    assert _reg_state("mDataRegState=0(IN_SERVICE)", "data") == "IN_SERVICE"
    # Missing / unparsable registry lines report empty, never a guess.
    assert _reg_state("", "voice") == ""
    assert _reg_state("mNothingHere=7(0)", "voice") == ""


def test_publish_model_logs_once_per_serial_and_model(test_window, monkeypatch):
    """The 3 s ADB poll used to compare raw vs decorated cache and re-log forever."""
    win = test_window()
    win._cached_model = None
    win._cached_model_display = None
    win._last_logged_model = None
    win._detailed_logged = False

    captured = []

    class _StubLine:
        @staticmethod
        def emit(msg):
            captured.append(str(msg))

    monkeypatch.setattr(
        win, "_ui", types.SimpleNamespace(line=_StubLine()), raising=False
    )

    # Same (serial, model) polled repeatedly -> exactly one console line.
    win._publish_model("CM8700Plus", "202509250002410")
    win._publish_model("CM8700Plus", "202509250002410")
    win._publish_model("CM8700Plus", "202509250002410", suffix=" (via MTP)")
    assert captured == ["Device Model: CM8700Plus"]

    # A genuinely different model on the same device logs again.
    win._publish_model("SM-G991B", "202509250002410")
    assert captured == ["Device Model: CM8700Plus", "Device Model: SM-G991B"]

    # The cached model must stay the RAW value (decoration lives in display).
    assert win._cached_model == "SM-G991B"
    assert win._cached_model_display is None or isinstance(win._cached_model_display, str)
