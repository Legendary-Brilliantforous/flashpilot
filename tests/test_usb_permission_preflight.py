"""Tests for the USB access preflight ("no access" must not read as "no device").

Covers the pieces that close the usb_detection_gap recommendation: the
bridge's ``setup_check`` wrapper, the descriptor dump's access annotation for
devices that detection lists with ``open_error``, and the no-device coach
surfacing the udev/group fixes from the Rust ``setup-check`` report.
"""
import json
from pathlib import Path

from python.core import bridge
from python.gui.qt_app import _fmt_usb_full

ROOT_DIR = Path(__file__).resolve().parent.parent / "root"


# --- bridge.setup_check -----------------------------------------------------

def test_setup_check_runs_setup_check_without_apple(monkeypatch):
    calls = []

    def stub_run(args, *a, **kw):
        calls.append(list(args))
        return json.dumps({"ok": True, "problems": []})

    monkeypatch.setattr(bridge, "_run", stub_run)
    report = bridge.setup_check()
    assert calls == [["setup-check"]]
    assert report == {"ok": True, "problems": []}


def test_setup_check_apple_flag(monkeypatch):
    calls = []

    def stub_run(args, *a, **kw):
        calls.append(list(args))
        return json.dumps({"ok": False, "problems": [{"issue": "usbmuxd-absent"}]})

    monkeypatch.setattr(bridge, "_run", stub_run)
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

class _StubLine:
    """Records lines the coach emits, exactly like the real UI signal."""

    def __init__(self):
        self.lines = []

    def emit(self, text):
        self.lines.append(text)


class _StubUi:
    def __init__(self):
        self.line = _StubLine()


class _Coach:
    """Enough window state for _coach_no_device: only the line emitter."""

    def __init__(self):
        self._ui = _StubUi()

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

    def stub_run(args, *a, **kw):
        calls.append(list(args))
        return json.dumps({"reset": False, "recovered": True, "reason": "present", "devices": []})

    monkeypatch.setattr(bridge, "_run", stub_run)
    report = bridge.detect_retry("1-2")
    assert calls == [["detect-retry", "1-2", "8"]]
    assert report["reason"] == "present"

    bridge.detect_retry("2-1.4", timeout=15)
    assert calls[-1] == ["detect-retry", "2-1.4", "15"]


# --- bundled udev rule content ------------------------------------------------
#
# The rules ARE the fix the preflight coach points at ("no rule for <vid>",
# ModemManager holding a port). These assertions keep the shipped rule
# content in sync with src/usb/filtering.rs classify_mode and with the MM
# guards the access annotations promise.

def test_mtk_rule_pid_comment_matches_classify_mode_and_mm_guards():
    text = (ROOT_DIR / "60-flashpilot-mtk.rules").read_text()
    # classify_mode: 0x0003 = BROM, 0x2000 = preloader. The comment used to
    # have the two swapped, pointing readers at the wrong mtkclient stage.
    assert "0e8d:0003 = BROM" in text
    assert "0e8d:2000 = preloader" in text
    # ModemManager guards (it steals the preloader CDC-ACM port).
    assert 'ENV{ID_MM_DEVICE_IGNORE}="1"' in text
    assert 'ENV{ID_MM_PORT_IGNORE}="1"' in text
    # plugdev access kept + stable tty alias for the preloader serial port.
    assert 'MODE="0660"' in text and 'GROUP="plugdev"' in text
    assert 'ATTR{idVendor}=="0e8d"' in text
    assert 'SYMLINK+="flashpilot-mtk0"' in text


def test_qcom_rule_exists_with_mm_guard_and_qdl_alias():
    path = ROOT_DIR / "60-flashpilot-qcom.rules"
    assert path.is_file(), "60-flashpilot-qcom.rules must ship with the repo"
    text = path.read_text()
    assert 'ATTR{idVendor}=="05c6"' in text
    assert 'ENV{ID_MM_DEVICE_IGNORE}="1"' in text
    assert 'MODE="0660"' in text and 'GROUP="plugdev"' in text
    # EDL (9008) gets the stable qdl alias even though EDL itself has no tty:
    # the rule serves qcserial ports that re-enumerate under the same family.
    assert 'ATTRS{idProduct}=="9008"' in text
    assert 'SYMLINK+="flashpilot-qdl"' in text


def test_spd_rule_tty_aliases_cover_both_option_ports():
    text = (ROOT_DIR / "60-flashpilot-spd.rules").read_text()
    assert 'ATTR{idVendor}=="1782"' in text  # USB access rule kept
    assert 'ATTRS{idVendor}=="1782"' in text and 'ATTRS{idProduct}=="4d00"' in text
    assert 'SYMLINK+="flashpilot-spd0"' in text
    assert 'ATTRS{bInterfaceNumber}=="00"' in text
    # Second option port (commonly ttyUSB1) gets its own alias.
    assert 'SYMLINK+="flashpilot-spd1"' in text
    assert 'ATTRS{bInterfaceNumber}=="01"' in text


def test_samsung_rule_keeps_mm_device_ignore():
    text = (ROOT_DIR / "60-odin4.rules").read_text()
    assert 'ENV{ID_MM_DEVICE_IGNORE}="1"' in text
    assert 'ATTR{idVendor}=="04e8"' in text


def test_deb_packaging_installs_every_bundled_udev_rule():
    """A new root/60-*.rules file must also be installed into the .deb.

    The qcom rule was added for EDL/diag but packaging/build-deb.sh kept its
    hardcoded four-rule list, so installed packages missed it until the user
    ran root/setup-usb.sh manually.
    """
    script = (ROOT_DIR.parent / "packaging" / "build-deb.sh").read_text()
    bundled = sorted(p.name for p in ROOT_DIR.glob("60-*.rules"))
    assert bundled, "no root/60-*.rules files found"
    missing = [
        name for name in bundled
        if f'install -m 0644 root/{name} "$STAGE/usr/lib/udev/rules.d/{name}"'
        not in script
    ]
    assert not missing, f"build-deb.sh does not install: {missing}"


def test_setup_usb_script_installs_all_rules_and_masks_mm_only_opt_in():
    script = (ROOT_DIR / "setup-usb.sh").read_text()
    # The glob installs every bundled rule, including the new qcom one.
    assert "60-*.rules" in script
    # Kernel serial drivers + ModemManager state are checked with advice.
    assert "qcserial" in script and "option" in script
    assert "systemctl is-active ModemManager" in script
    # Masking a system service is only allowed behind the explicit flag.
    first_flag = script.index("--allow-mm-mask")
    assert "systemctl mask ModemManager" in script
    assert script.index("systemctl mask ModemManager") > first_flag
