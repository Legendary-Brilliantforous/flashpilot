"""Tests for the USB access preflight ("no access" must not read as "no device").

Covers the pieces that close the usb_detection_gap recommendation: the
bridge's ``setup_check`` wrapper, the descriptor dump's access annotation for
devices that detection lists with ``open_error``, and the no-device coach
surfacing the udev/group fixes from the Rust ``setup-check`` report.
"""
import json

from python.core import bridge
from python.gui.qt_app import _fmt_usb_full


# --- bridge.setup_check -----------------------------------------------------

def test_setup_check_runs_setup_check_without_apple(monkeypatch):
    calls = []

    def fake_run(args, *a, **kw):
        calls.append(list(args))
        return json.dumps({"ok": True, "problems": []})

    monkeypatch.setattr(bridge, "_run", fake_run)
    report = bridge.setup_check()
    assert calls == [["setup-check"]]
    assert report == {"ok": True, "problems": []}


def test_setup_check_apple_flag(monkeypatch):
    calls = []

    def fake_run(args, *a, **kw):
        calls.append(list(args))
        return json.dumps({"ok": False, "problems": [{"issue": "usbmuxd-absent"}]})

    monkeypatch.setattr(bridge, "_run", fake_run)
    report = bridge.setup_check(with_apple=True)
    assert calls == [["setup-check", "--apple"]]
    assert report["problems"][0]["issue"] == "usbmuxd-absent"


# --- _fmt_usb_full access annotation ----------------------------------------

def _usb_row(**extra):
    row = {"vid": 0x0E8D, "pid": 0x0003, "bus": 1, "address": 4}
    row.update(extra)
    return row


def test_fmt_usb_full_annotates_permission_denied():
    lines = "\n".join(_fmt_usb_full(_usb_row(open_error="permission-denied")))
    assert "Access" in lines
    assert "permission denied" in lines
    assert "udev" in lines


def test_fmt_usb_full_annotates_busy():
    lines = "\n".join(_fmt_usb_full(_usb_row(open_error="busy")))
    assert "Access" in lines
    assert "ModemManager" in lines


def test_fmt_usb_full_has_no_access_line_when_open_ok():
    lines = "\n".join(_fmt_usb_full(_usb_row()))
    assert "Access" not in lines
    # Unknown open errors stay silent rather than guessing a fix.
    lines = "\n".join(_fmt_usb_full(_usb_row(open_error="something-else")))
    assert "Access" not in lines


# --- _coach_no_device setup section -----------------------------------------

class _FakeLine:
    """Records lines the coach emits, exactly like the real UI signal."""

    def __init__(self):
        self.lines = []

    def emit(self, text):
        self.lines.append(text)


class _FakeUi:
    def __init__(self):
        self.line = _FakeLine()


class _Coach:
    """Enough window state for _coach_no_device: only the line emitter."""

    def __init__(self):
        self._ui = _FakeUi()

    _coach_no_device = __import__(
        "python.gui.qt_app", fromlist=["_"]
    ).FlashPilotWindow._coach_no_device


def test_coach_no_device_surfaces_setup_problems(monkeypatch):
    report = {
        "ok": False,
        "problems": [
            {"issue": "udev-mtk-missing", "detail": "no rule for 0e8d",
             "fix": "install the .deb"},
            {"issue": "modemmanager-holds-port", "detail": "MM running",
             "fix": "stop MM"},
        ],
    }
    monkeypatch.setattr(bridge, "setup_check", lambda with_apple=False: report)
    coach = _Coach()
    coach._coach_no_device("mtk")
    text = "\n".join(coach._ui.line.lines)
    assert "[setup]" in text
    assert "no rule for 0e8d" in text
    assert "fix: install the .deb" in text
    # Non-access problems stay out of the coach output.
    assert "modemmanager-holds-port" not in text


def test_coach_no_device_survives_bridge_failure(monkeypatch):
    def boom(with_apple=False):
        raise RuntimeError("bridge gone")

    monkeypatch.setattr(bridge, "setup_check", boom)
    coach = _Coach()
    coach._coach_no_device("download")  # must not raise
    text = "\n".join(coach._ui.line.lines)
    assert "preflight skipped" in text
    assert "[setup] a device may be connected" not in text


# --- bridge.detect_retry -----------------------------------------------------

def test_detect_retry_builds_detect_retry_args(monkeypatch):
    calls = []

    def fake_run(args, *a, **kw):
        calls.append(list(args))
        return json.dumps({"reset": False, "recovered": True, "reason": "present", "devices": []})

    monkeypatch.setattr(bridge, "_run", fake_run)
    report = bridge.detect_retry("1-2")
    assert calls == [["detect-retry", "1-2", "8"]]
    assert report["reason"] == "present"

    bridge.detect_retry("2-1.4", timeout=15)
    assert calls[-1] == ["detect-retry", "2-1.4", "15"]
