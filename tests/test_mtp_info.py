"""Tests for the MTP info probe + browser-launch helpers (python/core/mtp.py).

Covers the Samsung locked-device gap fixes:
- read_mtp_info must DISTINGUISH an OpenSession refusal (0x2002 — locked/
  FRP/setup screen) from an ordinary probe failure: the refusal raises a
  typed MtpSessionRefused carrying reason="mtp-session-refused", everything
  else still returns None.
- mtp_bypass_try_browser_via_adb must try the native bridge `mtp-browser`
  command FIRST, keep the gio/mtp-tools push fallback second, and surface
  the unlock-screen hint (never pretend a push can work through a refusal).
"""
import json

import pytest

from python.core import bridge
from python.core import mtp

_TARGET = "04e8:6860@1:2"

# The marker string the Rust bridge embeds in OpenSession-refusal errors
# (src/mtp.rs SESSION_REFUSED_MARKER).
_REFUSAL_MSG = (
    "Handshake failed: mtp-session-refused (OpenSession response 0x2002 "
    "GeneralError) — MTP session refused: the phone is on a locked/FRP screen "
    "[device 04e8:6860@1:2]"
)


def _refusal_error():
    return bridge.ProtocolError(_REFUSAL_MSG)


# --------------------------------------------------------------------------
# read_mtp_info: refusal is distinguishable, ordinary failures still None
# --------------------------------------------------------------------------

def test_read_mtp_info_returns_parsed_dict(monkeypatch):
    info = {"model": "SM-A065F", "session_response": 0x2001}

    def stub_mtp_info(target, timeout_ms=8000):
        assert target == _TARGET
        return info

    monkeypatch.setattr(bridge, "mtp_info", stub_mtp_info)
    assert mtp.read_mtp_info(_TARGET) == info


def test_read_mtp_info_refusal_raises_typed_error(monkeypatch):
    """A refused OpenSession must raise MtpSessionRefused with the structured
    reason and the parsed response code — not a bare None."""

    def stub_mtp_info(target, timeout_ms=8000):
        raise _refusal_error()

    monkeypatch.setattr(bridge, "mtp_info", stub_mtp_info)
    with pytest.raises(mtp.MtpSessionRefused) as exc:
        mtp.read_mtp_info(_TARGET)
    assert exc.value.reason == "mtp-session-refused"
    assert exc.value.response_code == 0x2002
    assert "locked/FRP screen" in str(exc.value)
    assert "Unlock the screen" in str(exc.value)


def test_read_mtp_info_other_failures_still_return_none(monkeypatch):
    """Not-in-MTP-mode / USB errors keep the old None contract."""

    def stub_mtp_info(target, timeout_ms=8000):
        raise bridge.BridgeError(
            "error: no MTP DeviceInfo data received - is the phone connected in MTP mode?"
        )

    monkeypatch.setattr(bridge, "mtp_info", stub_mtp_info)
    assert mtp.read_mtp_info(_TARGET) is None

    def stub_usb(target, timeout_ms=8000):
        raise bridge.USBError("error: USB error: Transfer failed: Pipe")

    monkeypatch.setattr(bridge, "mtp_info", stub_usb)
    assert mtp.read_mtp_info(_TARGET) is None


# --------------------------------------------------------------------------
# mtp_browser_launch (native bridge command)
# --------------------------------------------------------------------------

def test_mtp_browser_launch_calls_bridge_and_parses_report(monkeypatch):
    captured = {}

    def stub_run(args, timeout=15, env=None):
        captured["args"] = list(args)
        captured["timeout"] = timeout
        return json.dumps({
            "launched": True,
            "path": "vendor-op",
            "attempts": [{"name": "vendor-op", "response": "0x2001 OK", "accepted": True}],
            "log": ["[mtp-browser] OpenSession OK — MTP session is open"],
        })

    monkeypatch.setattr(bridge, "_run", stub_run)
    report = mtp.mtp_browser_launch(_TARGET, timeout_ms=6000)
    assert report["launched"] is True
    assert report["path"] == "vendor-op"
    assert captured["args"] == ["mtp-browser", _TARGET, "6000"]
    # The subprocess timeout must cover the bridge's own read pacing.
    assert captured["timeout"] >= 20


def test_mtp_browser_launch_refusal_raises_typed_error(monkeypatch):
    def stub_run(args, timeout=15, env=None):
        raise _refusal_error()

    monkeypatch.setattr(bridge, "_run", stub_run)
    with pytest.raises(mtp.MtpSessionRefused) as exc:
        mtp.mtp_browser_launch(_TARGET)
    assert exc.value.reason == "mtp-session-refused"
    assert "locked/FRP screen" in str(exc.value)


def test_mtp_browser_launch_other_bridge_errors_raise_mtp_error(monkeypatch):
    def stub_run(args, timeout=15, env=None):
        raise bridge.USBError("error: USB error: no device")

    monkeypatch.setattr(bridge, "_run", stub_run)
    with pytest.raises(mtp.MtpError):
        mtp.mtp_browser_launch(_TARGET)


# --------------------------------------------------------------------------
# mtp_bypass_try_browser_via_adb: native first, gio fallback second
# --------------------------------------------------------------------------

def test_bypass_uses_native_bridge_first(monkeypatch):
    """The native mtp-browser command runs FIRST; on success the gio
    fallback is not touched."""
    calls = []

    def stub_run(args, timeout=15, env=None):
        calls.append(list(args))
        assert args[0] == "mtp-browser"
        return json.dumps({
            "launched": True,
            "path": "vendor-op",
            "log": ["[mtp-browser] attempt 1: Samsung vendor-op browser launch, op 0x101B"],
        })

    monkeypatch.setattr(bridge, "_run", stub_run)
    lines = mtp.mtp_bypass_try_browser_via_adb(_TARGET)
    assert calls and calls[0][0] == "mtp-browser"
    # The bridge transcript is surfaced.
    assert any("0x101B" in line for line in lines)
    assert any("native MTP launch accepted via vendor-op" in line for line in lines)
    # No gio fallback attempt on success.
    assert not any("gio=" in line for line in lines)


def test_bypass_refusal_shows_unlock_hint_and_stops(monkeypatch):
    """A refusal must map to the honest locked/FRP-screen hint — and must
    not fall through to a file push that cannot work either."""

    def stub_run(args, timeout=15, env=None):
        assert args[0] == "mtp-browser"
        raise _refusal_error()

    monkeypatch.setattr(bridge, "_run", stub_run)
    lines = mtp.mtp_bypass_try_browser_via_adb(_TARGET)
    hint_lines = [line for line in lines if "locked/FRP screen" in line]
    assert hint_lines, f"refusal hint missing from transcript: {lines}"
    assert any("Unlock the screen" in line for line in lines)
    assert not any("gio=" in line for line in lines), "must not push files through a refusal"


def test_bypass_native_unavailable_falls_back_to_gio(monkeypatch):
    """When the native command cannot run (old bridge binary, USB error),
    the legacy gio/mtp-tools push fallback still runs."""
    def stub_run(args, timeout=15, env=None):
        assert args[0] == "mtp-browser"
        raise bridge.BinaryNotFoundError(
            "rust bridge not built at /nonexistent. Run `cargo build --release` first."
        )

    monkeypatch.setattr(bridge, "_run", stub_run)
    lines = mtp.mtp_bypass_try_browser_via_adb(_TARGET)
    assert any("native bridge mtp-browser unavailable" in line for line in lines)
    # The fallback announces its tooling either way.
    assert any("gio=" in line and "mtp-tools=" in line for line in lines)


def test_bypass_native_not_accepted_falls_back_to_gio(monkeypatch):
    """A completed-but-unaccepted native attempt (e.g. both MTP paths
    refused post-session) also falls through to the legacy push."""
    def stub_run(args, timeout=15, env=None):
        return json.dumps({
            "launched": False,
            "path": "none",
            "log": ["[mtp-browser] no attempt path was accepted"],
        })

    monkeypatch.setattr(bridge, "_run", stub_run)
    lines = mtp.mtp_bypass_try_browser_via_adb(_TARGET)
    assert any("not accepted" in line for line in lines)
    assert any("gio=" in line and "mtp-tools=" in line for line in lines)


def test_bypass_without_target_reports_and_returns(monkeypatch):
    """No Samsung device at all: report honestly instead of raising."""
    monkeypatch.setattr(mtp, "target", lambda key=None: (_ for _ in ()).throw(
        mtp.MtpError("no Samsung device detected - plug the phone in")))
    lines = mtp.mtp_bypass_try_browser_via_adb(None)
    assert any("no target" in line for line in lines)
