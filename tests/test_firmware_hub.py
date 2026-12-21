# SPDX-License-Identifier: MIT
"""
Tests for the Firmware Hub core module (Samsung official firmware downloader via Rust bridge wrapper).
"""

import hashlib
import json
import os
import threading
import time
from types import SimpleNamespace

import pytest

from python.core import bridge
from python.core import firmware_hub

FW_VER = "S918BXXU3BWCV/S918BOXM3BWCV/S918BXXU3BWCV"


def test_firmware_hub_module_imports():
    assert hasattr(firmware_hub, "check_latest_version")
    assert hasattr(firmware_hub, "download_and_decrypt_firmware")
    assert hasattr(firmware_hub, "get_firmware_details")


def test_get_firmware_details_parses_pda_csc_cp(monkeypatch):
    ver = "A145MUBS6CXG2/A145MOWO6CXG2/A145MUBS6CXG2/A145MUBS6CXG2"
    
    def mock_run(args, timeout=15, env=None):
        if "firmware-hub-history" in args:
            return json.dumps({"latest": ver, "previous": [], "beta": []})
        if "firmware-hub-info" in args:
            return json.dumps({"filename": "AP_A145MUBS6CXG2.enc4", "size_bytes": 6442450944})
        return "{}"

    monkeypatch.setattr(bridge, "_run", mock_run)

    d = firmware_hub.get_firmware_details("sm-a145m", "eux")
    assert d["model"] == "SM-A145M"
    assert d["region"] == "EUX"
    assert d["pda"] == "A145MUBS6CXG2"
    assert d["csc"] == "A145MOWO6CXG2"
    assert d["cp"] == "A145MUBS6CXG2"
    assert d["size_bytes"] == 6442450944
    assert d["filename"] == "AP_A145MUBS6CXG2.enc4"
    assert d["is_latest"] is True


def test_get_firmware_details_survives_binaryinfo_failure(monkeypatch):
    ver = "A145MUBS6CXG2/A145MOWO6CXG2/A145MUBS6CXG2"
    
    def mock_run(args, timeout=15, env=None):
        if "firmware-hub-history" in args:
            return json.dumps({"latest": ver, "previous": [], "beta": []})
        if "firmware-hub-info" in args:
            raise RuntimeError("no network")
        return "{}"

    monkeypatch.setattr(bridge, "_run", mock_run)
    d = firmware_hub.get_firmware_details("SM-A145M", "EUX")
    assert d["pda"] == "A145MUBS6CXG2"
    assert d["size_bytes"] is None
    assert d["filename"] is None


def test_verify_tar_md5_formats(tmp_path):
    payload = b"tar payload" * 20
    digest = hashlib.md5(payload).hexdigest()
    good = tmp_path / "good.tar.md5"
    good.write_bytes(payload + digest.encode())
    assert firmware_hub.verify_tar_md5(str(good)) == (True, digest)
    with_nl = tmp_path / "nl.tar.md5"
    with_nl.write_bytes(payload + digest.encode() + b"\n")
    assert firmware_hub.verify_tar_md5(str(with_nl)) == (True, digest)
    bad = tmp_path / "bad.tar.md5"
    bad.write_bytes(payload + ("0" * 32).encode())
    assert firmware_hub.verify_tar_md5(str(bad)) == (False, "0" * 32)
    plain = tmp_path / "plain.tar"
    plain.write_bytes(b"no hash here")
    assert firmware_hub.verify_tar_md5(str(plain)) == (None, None)


def test_firmware_hub_page_defaults_and_cancel_wiring(monkeypatch, test_window):
    from python.core import jobs

    w = test_window(("firmware_hub/model", "firmware_hub/region",
                     "firmware_hub/out_dir",
                     "fus/model", "fus/region", "fus/out_dir"))
    assert w.firmware_hub_model_input.text() == ""
    assert w.firmware_hub_region_input.text() == ""
    assert w.firmware_hub_model_input.placeholderText()
    assert w.firmware_hub_region_input.placeholderText()
    assert "brilliant" not in w.firmware_hub_out_input.text()
    assert w.firmware_hub_cancel_btn.isEnabled() is False
    assert w.firmware_hub_copy_hash_btn.isEnabled() is False
    assert hasattr(w, "firmware_hub_browse_btn")

    w._firmware_hub_show_checksum({"md5": "a" * 32, "sha256": "b" * 64,
                          "md5_verified": True})
    assert w.firmware_hub_detail_vals["md5"].text() == "a" * 32
    assert w.firmware_hub_detail_vals["sha256"].text() == "b" * 64
    assert w.firmware_hub_copy_hash_btn.isEnabled() is True

    seen_event = {}

    def stub_download(model, region, ver, out_dir, progress_callback=None,
                      log_callback=None, cancel_event=None,
                      decrypt_progress_callback=None, verify=True,
                      meta_out=None):
        seen_event["called"] = (model, region, ver, out_dir)
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline:
            if cancel_event and cancel_event():
                raise firmware_hub.FusCancelled("cancelled by user")
            time.sleep(0.01)
        raise RuntimeError("not cancelled")

    monkeypatch.setattr(firmware_hub, "download_and_decrypt_firmware", stub_download)
    w.firmware_hub_model_input.setText("SM-S918B")
    w.firmware_hub_region_input.setText("EUX")
    w.firmware_hub_version_input.setText(FW_VER)
    w._firmware_hub_download()

    deadline = time.monotonic() + 3.0
    job_id = None
    while time.monotonic() < deadline:
        active = jobs.active_jobs()
        if active:
            job_id = active[0].job_id
            break
        time.sleep(0.01)
    assert job_id is not None
    assert "called" in seen_event
    assert seen_event["called"][0:3] == ("SM-S918B", "EUX", FW_VER)
    assert w.firmware_hub_cancel_btn.isEnabled() is True

    w._firmware_hub_cancel()
    deadline = time.monotonic() + 3.0
    while time.monotonic() < deadline:
        w._ui.ui.emit(lambda: None)
        from PyQt6.QtWidgets import QApplication
        QApplication.processEvents()
        job = jobs.get_job(job_id)
        if job and job.state == "CANCELLED":
            break
        time.sleep(0.01)
    for _ in range(5):
        from PyQt6.QtWidgets import QApplication
        QApplication.processEvents()
        time.sleep(0.01)
    job = jobs.get_job(job_id)
    assert job is not None and job.state == "CANCELLED"
    assert w.firmware_hub_cancel_btn.isEnabled() is False
    assert w.firmware_hub_download_btn.isEnabled() is True
    # Flow lock released: the same scope can start another operation.
    from python.gui.qt_app import _flow_start, _flow_end
    key = w._firmware_hub_scope_key()
    assert _flow_start("Firmware Downloader", destructive=False, key=key)
    _flow_end(key=key)
