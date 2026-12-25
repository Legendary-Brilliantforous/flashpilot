"""PIT repartition safety contract.

Repartitioning is the most brick-prone Odin operation: a PIT that does not
match the device is usually unrecoverable on the unit itself. These tests pin
the three gates that must survive refactors:

1. the Rust CLI refuses an unconfirmed write before it touches USB,
2. the Python bridge forwards the confirmation / dry-run flags, and
3. the GUI asks the user to type REPARTITION and passes that ack to the flow.
"""
import os
import subprocess

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest

from python.core import bridge

needs_bridge = pytest.mark.skipif(
    not bridge.BRIDGE.exists(), reason="bridge not built"
)


def test_bridge_forwards_confirmation_flags(monkeypatch):
    calls = []

    def stub_run(args, timeout=None, **kwargs):
        calls.append((args, timeout, kwargs))
        return "{}"

    monkeypatch.setattr(bridge, "_run", stub_run)

    # Bare call: no ack, no dry-run — the Rust side rejects it.
    bridge.odin_send_pit("vid:pid@1:2", "/tmp/x.pit")
    assert calls[-1][0] == ["odin-send-pit", "vid:pid@1:2", "/tmp/x.pit"]

    bridge.odin_send_pit(
        "vid:pid@1:2", "/tmp/x.pit", i_understand=True,
        dry_run=True, backup_dir="/tmp/pit-backups",
    )
    args = calls[-1][0]
    assert "--i-understand" in args
    assert "--dry-run" in args
    assert args[args.index("--backup") + 1] == "/tmp/pit-backups"


@needs_bridge
def test_cli_refuses_unconfirmed_repartition():
    # Validation happens before USB is opened, so no device is needed: an
    # unconfirmed call must fail and explain the missing flag.
    proc = subprocess.run(
        [str(bridge.BRIDGE), "odin-send-pit", "bogus-target", "/nonexistent.pit"],
        capture_output=True, text=True, timeout=30,
    )
    assert proc.returncode != 0
    out = f"{proc.stdout}\n{proc.stderr}"
    assert "--i-understand" in out, out
    assert "repartition" in out.lower(), out


def test_gui_pit_send_requires_typed_phrase(test_window, monkeypatch):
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
        win, "_run_ops_flow",
        lambda *a, **kw: runs.append((a, kw)),
    )

    win._confirm_flash_action("Send", "odin_send_pit", "repartition")

    assert seen["require_phrase"] == "REPARTITION"
    assert seen["chip"] == "odin"
    assert "PIT" in seen["title"] or "PIT" in seen["text"]

    # Confirming must carry the typed ack into the flow context.
    seen["on_confirm"]()
    assert runs, "confirmation did not dispatch the flow"
    assert runs[-1][1].get("extra_ctx") == {"i_understand": True}


def test_gui_other_flash_actions_need_no_phrase(test_window, monkeypatch):
    win = test_window()
    seen = {}
    monkeypatch.setattr(
        win, "_confirm_overlay",
        lambda title, text, confirm_label, on_confirm, chip=None,
         require_phrase=None: seen.update(require_phrase=require_phrase),
    )
    monkeypatch.setattr(win, "_run_ops_flow", lambda *a, **kw: None)

    win._confirm_flash_action("Flash", "odin_flash_partition", "write")
    assert seen["require_phrase"] is None


def test_generic_runner_gates_pit_without_ack(test_window, monkeypatch):
    """A generic flow-browser click must hit the same typed gate, not run."""
    win = test_window()
    gated = []
    monkeypatch.setattr(
        win, "_confirm_flash_action", lambda *a: gated.append(a))
    monkeypatch.setattr(win, "_pick_device", lambda *a: "__cancelled__")

    win._run_ops_flow("Flash Firmware", "Download mode", "odin_send_pit", "Send")
    assert gated and gated[0][1] == "odin_send_pit"

    # With the typed ack already in the context it proceeds past the gate.
    gated.clear()
    win._run_ops_flow(
        "Flash Firmware", "Download mode", "odin_send_pit", "Send",
        extra_ctx={"i_understand": True},
    )
    assert gated == []
