"""Safety and wiring contract for standalone Odin protocol operations.

Covers the four protocol-level Download-mode operations wired into the Rust
CLI/flows and the Python bridge/GUI:

* ``odin-erase-userdata`` (destructive; typed ERASE gate in the GUI)
* ``odin-t-flash`` (confirmation before enabling)
* ``odin-set-sales-code`` (3 ASCII alphanumerics, validated before USB)
* ``odin-reboot-download`` (confirmation before rebooting)

The existing ADB ``odin_sales_code`` and ``reboot_download`` flows must stay
distinct and untouched.
"""
import json
import os
import subprocess

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest
from PyQt6.QtWidgets import QPushButton, QVBoxLayout, QWidget

from python.core import bridge, core
from python.gui.common import _DESTRUCTIVE_CONFIRM

needs_bridge = pytest.mark.skipif(
    not bridge.BRIDGE.exists(), reason="bridge not built"
)

PROTOCOL_KEYS = (
    "odin_erase_userdata",
    "odin_t_flash",
    "odin_set_sales_code",
    "odin_reboot_download",
)


# --- bridge wrappers -------------------------------------------------------
def test_bridge_protocol_wrappers_forward_flags(monkeypatch):
    calls = []

    def stub_run(args, timeout=None, **kwargs):
        calls.append((args, timeout, kwargs))
        return "{}"

    monkeypatch.setattr(bridge, "_run", stub_run)

    bridge.odin_erase_userdata("vid:pid@1:2")
    assert calls[-1][0] == ["odin-erase-userdata", "vid:pid@1:2"]

    bridge.odin_erase_userdata(
        "vid:pid@1:2", i_understand=True, dry_run=True)
    args = calls[-1][0]
    assert "--dry-run" in args and "--i-understand" in args

    bridge.odin_t_flash("vid:pid@1:2", dry_run=True)
    assert calls[-1][0] == ["odin-t-flash", "vid:pid@1:2", "--dry-run"]

    bridge.odin_set_sales_code(
        "vid:pid@1:2", "XAA", i_understand=True, dry_run=True)
    args = calls[-1][0]
    assert args[:3] == ["odin-set-sales-code", "vid:pid@1:2", "XAA"]
    assert "--dry-run" in args and "--i-understand" in args

    bridge.odin_reboot_download("vid:pid@1:2")
    assert calls[-1][0] == ["odin-reboot-download", "vid:pid@1:2"]
    bridge.odin_reboot_download("vid:pid@1:2", dry_run=True)
    assert calls[-1][0] == [
        "odin-reboot-download", "vid:pid@1:2", "--dry-run"]


# --- Rust CLI gates (validation before USB) -------------------------------
def _cli(*args):
    return subprocess.run(
        [str(bridge.BRIDGE), *args],
        capture_output=True, text=True, timeout=30,
    )


@needs_bridge
def test_cli_refuses_unconfirmed_erase_and_sales_code():
    proc = _cli("odin-erase-userdata", "bogus-target")
    assert proc.returncode != 0
    out = f"{proc.stdout}\n{proc.stderr}"
    assert "--i-understand" in out, out

    proc = _cli("odin-set-sales-code", "bogus-target", "XAA")
    assert proc.returncode != 0
    out = f"{proc.stdout}\n{proc.stderr}"
    assert "--i-understand" in out, out


@needs_bridge
def test_cli_validates_sales_code_before_usb():
    for bad in ("XA", "XAA1", "X-A"):
        proc = _cli(
            "odin-set-sales-code", "bogus-target", bad, "--i-understand")
        assert proc.returncode != 0, bad
        out = f"{proc.stdout}\n{proc.stderr}"
        assert "3 ASCII alphanumeric" in out, out

    proc = _cli("odin-set-sales-code", "bogus-target", "xaa", "--dry-run")
    assert proc.returncode == 0, proc.stderr
    payload = json.loads(proc.stdout)
    assert payload["dry_run"] is True
    assert payload["sales_code"] == "XAA"
    assert payload["written"] is False


@needs_bridge
def test_cli_protocol_dry_runs_do_not_touch_usb():
    cases = [
        (["odin-erase-userdata", "bogus-target", "--dry-run"],
         "erase-userdata"),
        (["odin-t-flash", "bogus-target", "--dry-run"], "t-flash"),
        (["odin-reboot-download", "bogus-target", "--dry-run"],
         "reboot-download"),
    ]
    for args, command in cases:
        proc = _cli(*args)
        assert proc.returncode == 0, (args, proc.stderr)
        payload = json.loads(proc.stdout)
        assert payload["dry_run"] is True
        assert payload["command"] == command

    # T-Flash does not accept the destructive ack flag.
    proc = _cli("odin-t-flash", "bogus-target", "--i-understand")
    assert proc.returncode != 0
    assert "--i-understand is not valid" in proc.stderr


# --- flow registry wiring --------------------------------------------------
@needs_bridge
def test_protocol_flows_are_registered_and_distinct():
    rows = bridge.flow_list() or []
    by_key = {row["key"]: row for row in rows}
    for key in PROTOCOL_KEYS:
        assert key in by_key, key
        assert by_key[key]["job"] == "Flash Firmware"
        assert by_key[key]["mode"] == "Download mode"
        assert key in core.FLOWS
        assert key in core.JOBS["Flash Firmware"]["Download mode"]
        assert key in _DESTRUCTIVE_CONFIRM

    # Existing ADB/global-settings sales code and ADB reboot-to-download flows
    # remain distinct entries.
    assert "odin_sales_code" in by_key
    assert "odin_sales_code" != "odin_set_sales_code"
    assert "reboot_download" in by_key
    assert "reboot_download" != "odin_reboot_download"


# --- GUI confirmation gates ------------------------------------------------
def test_gui_erase_requires_typed_phrase(test_window, monkeypatch):
    win = test_window()
    seen = {}

    def stub_overlay(title, text, confirm_label, on_confirm, chip=None,
                     require_phrase=None):
        seen.update(
            title=title, text=text, confirm_label=confirm_label,
            on_confirm=on_confirm, chip=chip, require_phrase=require_phrase,
        )

    runs = []
    monkeypatch.setattr(win, "_confirm_overlay", stub_overlay)
    monkeypatch.setattr(
        win, "_run_ops_flow", lambda *a, **kw: runs.append((a, kw)))

    win._confirm_flash_action("Erase", "odin_erase_userdata", "wipe")
    assert seen["require_phrase"] == "ERASE"
    assert seen["chip"] == "wipe"
    assert seen["title"] == _DESTRUCTIVE_CONFIRM["odin_erase_userdata"][0]
    assert seen["text"] == _DESTRUCTIVE_CONFIRM["odin_erase_userdata"][1]

    assert runs == []
    seen["on_confirm"]()
    assert runs[-1][1].get("extra_ctx") == {"i_understand": True}


def test_gui_sales_code_validates_and_forwards_code(
        test_window, monkeypatch):
    win = test_window()
    seen = {}
    runs = []
    toasts = []

    def stub_overlay(title, text, confirm_label, on_confirm, chip=None,
                     require_phrase=None):
        seen.update(
            title=title, text=text, confirm_label=confirm_label,
            on_confirm=on_confirm, chip=chip, require_phrase=require_phrase,
        )

    class _Sig:
        def emit(self, *a):
            toasts.append(a)

    monkeypatch.setattr(win, "_confirm_overlay", stub_overlay)
    monkeypatch.setattr(
        win, "_run_ops_flow", lambda *a, **kw: runs.append((a, kw)))
    from types import SimpleNamespace
    monkeypatch.setattr(
        win, "_ui", SimpleNamespace(line=_Sig(), toast=_Sig()))

    edit = win.sales_code_edit
    old = edit.text()
    try:
        edit.setText("xaa")
        win._confirm_flash_action("Apply", "odin_set_sales_code", "write")
        assert seen["title"] == _DESTRUCTIVE_CONFIRM["odin_set_sales_code"][0]
        assert "XAA" in seen["text"]
        assert seen["confirm_label"] == "Set Sales Code"
        assert seen["chip"] == "odin"
        seen["on_confirm"]()
        assert runs[-1][1].get("extra_ctx") == {
            "i_understand": True, "code": "XAA"}

        # Malformed code is refused before the confirmation overlay / USB.
        seen.clear()
        runs.clear()
        for bad in ("", "XA", "XAA1", "X-A"):
            edit.setText(bad)
            win._confirm_flash_action("Apply", "odin_set_sales_code", "write")
            assert seen == {}, bad
            assert runs == [], bad
        assert toasts
    finally:
        edit.setText(old)


@pytest.mark.parametrize("method", ["odin_t_flash", "odin_reboot_download"])
def test_gui_other_protocol_ops_confirm_without_typed_phrase(
        test_window, monkeypatch, method):
    win = test_window()
    seen = {}
    runs = []
    monkeypatch.setattr(
        win, "_confirm_overlay",
        lambda title, text, confirm_label, on_confirm, chip=None,
         require_phrase=None: seen.update(
             title=title, text=text, confirm_label=confirm_label,
             on_confirm=on_confirm, chip=chip, require_phrase=require_phrase,
         ))
    monkeypatch.setattr(
        win, "_run_ops_flow", lambda *a, **kw: runs.append((a, kw)))

    win._confirm_flash_action("Run", method, "write")
    assert seen["title"] == _DESTRUCTIVE_CONFIRM[method][0]
    assert seen["text"] == _DESTRUCTIVE_CONFIRM[method][1]
    assert seen["confirm_label"] == "Continue"
    assert seen["require_phrase"] is None
    assert runs == []
    seen["on_confirm"]()
    assert len(runs) == 1
    assert runs[0][0][:4] == (
        "Flash Firmware", "Download mode", method, "Run")


def test_generic_runner_gates_protocol_writes_without_ack(
        test_window, monkeypatch):
    win = test_window()
    gated = []
    monkeypatch.setattr(
        win, "_confirm_flash_action", lambda *a: gated.append(a))
    monkeypatch.setattr(win, "_pick_device", lambda *a: "__cancelled__")

    for method in ("odin_erase_userdata", "odin_set_sales_code"):
        gated.clear()
        win._run_ops_flow("Flash Firmware", "Download mode", method, "Run")
        assert gated and gated[0][1] == method, method

        gated.clear()
        win._run_ops_flow(
            "Flash Firmware", "Download mode", method, "Run",
            extra_ctx={"i_understand": True},
        )
        assert gated == [], method


def test_flow_browser_erase_click_requires_typed_phrase(
        test_window, monkeypatch):
    win = test_window()
    seen = []

    def stub_overlay(title, text, confirm_label, on_confirm, chip=None,
                     require_phrase=None):
        seen.append((title, text, confirm_label, on_confirm, chip,
                     require_phrase))

    monkeypatch.setattr(win, "_confirm_overlay", stub_overlay)
    monkeypatch.setattr(win, "_run_ops_flow", lambda *a, **kw: None)

    host = QWidget()
    lay = QVBoxLayout(host)
    win._add_job_flows(
        lay, ["Flash Firmware"], modes={"Download mode"})
    btn = None
    for b in host.findChildren(QPushButton):
        if " / Download mode / odin_erase_userdata" in b.toolTip():
            btn = b
            break
    assert btn is not None
    btn.setEnabled(True)
    btn.click()

    assert len(seen) == 1
    title, text, confirm_label, _on_confirm, _chip, phrase = seen[0]
    assert (title, text) == _DESTRUCTIVE_CONFIRM["odin_erase_userdata"]
    assert confirm_label == "Continue"
    assert phrase == "ERASE"
