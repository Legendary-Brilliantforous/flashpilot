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


# ---------------------------------------------------------------------------
# Brand-aware Firmware Hub (multi-provider layer)
# ---------------------------------------------------------------------------

def test_provider_brand_aliases_and_errors():
    assert firmware_hub.provider_brand("tecno") == "transsion"
    assert firmware_hub.provider_brand("Infinix") == "transsion"
    assert firmware_hub.provider_brand("itel") == "transsion"
    assert firmware_hub.provider_brand("oppo") == "oplus"
    assert firmware_hub.provider_brand("Realme") == "oplus"
    assert firmware_hub.provider_brand("OnePlus") == "oplus"
    assert firmware_hub.provider_brand("redmi") == "xiaomi"
    assert firmware_hub.provider_brand("poco") == "xiaomi"
    assert firmware_hub.provider_brand("samsung") == "samsung"
    assert firmware_hub.provider_brand("Motorola") == "motorola"
    assert firmware_hub.provider_brand("APPLE") == "apple"
    with pytest.raises(firmware_hub.FusError):
        firmware_hub.provider_brand("vivo")


def test_brand_args_build_cli_flags():
    args = firmware_hub.brand_args(
        "tecno", oem="TECNO", product_base="KL7", model="TECNO SPARK 30 Pro",
        android="14", region="OP", incremental="260701V1096", bogus="x")
    assert args == ["--oem", "TECNO", "--product-base", "KL7",
                    "--model", "TECNO SPARK 30 Pro", "--android", "14",
                    "--region", "OP", "--incremental", "260701V1096"]
    # Empty/None values are skipped so optional fields just disappear.
    assert firmware_hub.brand_args("apple", identifier="iPhone15,2") == \
        ["--identifier", "iPhone15,2"]
    assert firmware_hub.brand_args("apple", identifier="iPhone15,2",
                                   signed_only=True) == \
        ["--identifier", "iPhone15,2", "--signed-only"]
    assert firmware_hub.brand_args("motorola", model="XT2435-1",
                                   imei="351234567890123", carrier="retla",
                                   serial=None) == \
        ["--model", "XT2435-1", "--imei", "351234567890123",
         "--carrier", "retla"]
    # Whitespace-only strings count as empty.
    assert firmware_hub.brand_args("xiaomi", codename="   ", kind="recovery") == \
        ["--kind", "recovery"]


def test_parse_progress_line():
    assert firmware_hub.parse_progress_line("PROGRESS 1234/9000") == (1234, 9000)
    assert firmware_hub.parse_progress_line("  PROGRESS 0/0  ") == (0, 0)
    assert firmware_hub.parse_progress_line("downloading...") is None
    assert firmware_hub.parse_progress_line("PROGRESS 1/2/3") is None
    assert firmware_hub.parse_progress_line("") is None
    assert firmware_hub.parse_progress_line(None) is None


def test_fw_check_samsung_delegates_without_generic_command(monkeypatch):
    calls = []

    def mock_run(args, timeout=15, env=None):
        calls.append(list(args))
        return json.dumps({"latest": FW_VER, "previous": [], "beta": []})

    monkeypatch.setattr(bridge, "_run", mock_run)
    out = firmware_hub.fw_check("samsung", model="SM-A145M", region="EUX")
    assert out["brand"] == "samsung"
    assert out["version"] == firmware_hub.normalize_version(FW_VER)
    assert calls and all("firmware-hub-check" not in c for c in calls)


def test_fw_check_generic_builds_bridge_command(monkeypatch):
    seen = {}

    def mock_run(args, timeout=15, env=None):
        seen["args"] = list(args)
        seen["timeout"] = timeout
        return json.dumps({"brand": "transsion", "version": "V1096",
                           "found": True})

    monkeypatch.setattr(bridge, "_run", mock_run)
    out = firmware_hub.fw_check("tecno", oem="TECNO", product_base="KL7",
                                region="OP", incremental="260701V1096")
    assert out["version"] == "V1096"
    assert seen["args"][0] == "firmware-hub-check"
    assert seen["args"][1] == "transsion"
    assert "--incremental" in seen["args"]
    assert "260701V1096" in seen["args"]
    assert seen["timeout"] == firmware_hub.DEFAULT_CHECK_TIMEOUT


def test_fw_details_malformed_json_raises_fuserror(monkeypatch):
    def mock_run(args, timeout=15, env=None):
        return "not json"

    monkeypatch.setattr(bridge, "_run", mock_run)
    with pytest.raises(firmware_hub.FusError):
        firmware_hub.fw_details("apple", identifier="iPhone15,2")


class _FakeBackend:
    """Benign keyring backend stub (no 'fail'/'null' in the name)."""


class _FakeKeyring:
    def __init__(self):
        self.store = {}

    def get_keyring(self):
        return _FakeBackend()

    def set_password(self, service, account, value):
        self.store[(service, account)] = value

    def get_password(self, service, account):
        return self.store.get((service, account))

    def delete_password(self, service, account):
        self.store.pop((service, account), None)


def test_moto_token_keyring_roundtrip(monkeypatch):
    fake = _FakeKeyring()
    monkeypatch.setattr(firmware_hub, "_keyring_module", lambda: fake)
    assert firmware_hub.get_moto_token() is None
    firmware_hub.store_moto_token("  tok-123  ")
    assert firmware_hub.get_moto_token() == "tok-123"
    # The token reaches the bridge via env only — never argv.
    env = firmware_hub._bridge_env_for("motorola")
    assert env["FLASHPILOT_MOTO_TOKEN"] == "tok-123"
    firmware_hub.remove_moto_token()
    assert firmware_hub.get_moto_token() is None
    with pytest.raises(firmware_hub.FusError):
        firmware_hub.store_moto_token("   ")


def test_moto_token_unavailable_keyring_raises(monkeypatch):
    monkeypatch.setattr(firmware_hub, "_keyring_module", lambda: None)
    with pytest.raises(firmware_hub.FusError):
        firmware_hub.store_moto_token("tok")
    assert firmware_hub.get_moto_token() is None
    env = firmware_hub._bridge_env_for("motorola")
    assert env is not None and "FLASHPILOT_MOTO_TOKEN" not in env


def test_brand_chip_switch_fields_and_missing(test_window, monkeypatch):
    w = test_window(settings_clear=("firmware_hub/brand",))
    w.firmware_hub_brand_chips["tecno"].setChecked(True)
    assert w.firmware_hub_brand == "tecno"
    assert w._firmware_hub_provider() == "transsion"
    # Chip exclusivity: the previous selection is unchecked.
    assert w.firmware_hub_brand_chips["samsung"].isChecked() is False
    w.firmware_hub_oem_combo.setCurrentText("TECNO")
    w.firmware_hub_product_base_input.setText("KL7")
    fields = w._firmware_hub_brand_fields()
    assert fields["oem"] == "TECNO"
    assert fields["product_base"] == "KL7"
    assert w._firmware_hub_missing_fields(fields) == ""

    w.firmware_hub_brand_chips["apple"].setChecked(True)
    assert w._firmware_hub_provider() == "apple"
    assert w._firmware_hub_missing_fields({}) == "Device Identifier"
    w.firmware_hub_identifier_input.setText("iPhone15,2")
    assert w._firmware_hub_missing_fields(
        w._firmware_hub_brand_fields()) == ""

    w.firmware_hub_brand_chips["motorola"].setChecked(True)
    assert w._firmware_hub_provider() == "motorola"
    w.firmware_hub_moto_model_input.setText("XT2435-1")
    w.firmware_hub_moto_id_input.setText("351234567890123")
    assert w._firmware_hub_missing_fields(
        w._firmware_hub_brand_fields()) == "Account Token"
    monkeypatch.setattr(firmware_hub, "get_moto_token", lambda: "tok")
    assert w._firmware_hub_missing_fields(
        w._firmware_hub_brand_fields()) == ""


def test_firmware_hub_generic_download_routes_to_fw_download(
        monkeypatch, test_window, tmp_path):
    from PyQt6.QtWidgets import QApplication

    from python.core import jobs

    w = test_window(settings_clear=("firmware_hub/brand",
                                    "firmware_hub/apple_identifier"))
    w.firmware_hub_brand_chips["apple"].setChecked(True)
    w.firmware_hub_identifier_input.setText("iPhone15,2")
    w.firmware_hub_out_input.setText(str(tmp_path))

    seen = {}

    def stub_fw_download(brand, out_path, *, progress_cb=None,
                         log_callback=None, cancel_event=None,
                         device_key=None, meta_out=None, **kw):
        seen["brand"] = brand
        seen["out"] = out_path
        seen["kw"] = dict(kw)
        seen["device_key"] = device_key
        if meta_out is not None:
            meta_out.update({"md5": "a" * 32, "sha256": "b" * 64,
                             "sha256_verified": True})
        return out_path

    monkeypatch.setattr(firmware_hub, "fw_download", stub_fw_download)
    w._firmware_hub_download()

    deadline = time.monotonic() + 3.0
    job_id = None
    while time.monotonic() < deadline:
        active = jobs.active_jobs()
        if active:
            job_id = active[0].job_id
            break
        QApplication.processEvents()
        time.sleep(0.01)
    assert job_id is not None
    deadline = time.monotonic() + 3.0
    while time.monotonic() < deadline and "brand" not in seen:
        QApplication.processEvents()
        time.sleep(0.01)
    assert seen["brand"] == "apple"
    assert seen["kw"].get("identifier") == "iPhone15,2"
    assert seen["out"].startswith(str(tmp_path))
    assert seen["out"].endswith(".zip")
    assert seen["device_key"] == w._firmware_hub_scope_key()
    assert w.firmware_hub_cancel_btn.isEnabled() is True

    # Completion path: verified checksums land in the details card and the
    # flow lock is released.
    deadline = time.monotonic() + 3.0
    while time.monotonic() < deadline:
        QApplication.processEvents()
        job = jobs.get_job(job_id)
        if job and job.state == "COMPLETED":
            break
        time.sleep(0.01)
    assert jobs.get_job(job_id).state == "COMPLETED"
    assert w.firmware_hub_download_btn.isEnabled() is True
    assert w.firmware_hub_cancel_btn.isEnabled() is False
    assert w.firmware_hub_detail_vals["sha256"].text() == "b" * 64
