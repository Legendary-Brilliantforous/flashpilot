"""Offline contract tests for the advisor's read-only live device probe."""

from __future__ import annotations

import pytest

from python.core import bridge, device_info, jobs
from python.core.ai.device_probe import probe_devices


@pytest.fixture(autouse=True)
def _no_real_hardware(monkeypatch):
    """Every hardware boundary is stubbed, including in failure-path tests."""
    monkeypatch.setattr(bridge, "list_merged", lambda *args, **kwargs: [])
    monkeypatch.setattr(device_info, "get_live_identity", lambda pinned_serial=None: {})
    monkeypatch.setattr(jobs, "active_jobs", lambda: [])

    def unexpected_info(*args, **kwargs):
        raise AssertionError("an unexpected mode-info command reached the bridge")

    monkeypatch.setattr(bridge, "qcom_info", unexpected_info)
    monkeypatch.setattr(bridge, "spd_info", unexpected_info)


def _row(**changes):
    row = {
        "key": "adb:R58M12ABCDE",
        "label": "Samsung Galaxy · R58M12ABCDE",
        "transports": ["ADB"],
        "vid": 0x04E8,
        "pid": 0x6868,
        "bus": 1,
        "address": 2,
        "serial": "R58M12ABCDE",
        "is_adb": True,
        "adb_state": "device",
        "usb_product": "SAMSUNG Android",
        "usb_manufacturer": "SAMSUNG",
        "model": "SM-A125F",
        "brand": "Samsung",
        "device_type": "phone",
        "mode": "samsung",
    }
    row.update(changes)
    return row


def _edl_row(**changes):
    values = {
        "key": "usb:1-2",
        "label": "Qualcomm EDL",
        "transports": ["EDL"],
        "vid": 0x05C6,
        "pid": 0x9008,
        "bus": 2,
        "address": 7,
        "serial": "",
        "is_adb": False,
        "adb_state": "",
        "usb_product": None,
        "usb_manufacturer": "Qualcomm",
        "model": None,
        "brand": "Qualcomm",
        "device_type": None,
        "mode": "qualcomm-edl",
    }
    values.update(changes)
    return values


def test_adb_row_reports_enumerated_identity(monkeypatch):
    seen = {}

    def rows(timeout):
        seen["timeout"] = timeout
        return [_row()]

    monkeypatch.setattr(bridge, "list_merged", rows)
    result = probe_devices(timeout=8.5)

    assert seen["timeout"] == 8.5
    assert len(result) == 1
    probe = result[0]
    assert probe.transport == "ADB"
    assert probe.engine == "samsung"
    assert probe.model == "SM-A125F"
    assert probe.model_known is True
    assert probe.identity_source == "adb"
    assert probe.serial == "R58M12ABCDE"  # redaction belongs to the caller


def test_row_without_model_or_usb_product_stays_unknown(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [
        _row(transports=["MTP"], mode="unknown", model=None, usb_product=None)
    ])

    probe = probe_devices()[0]
    assert probe.model == ""
    assert probe.model_known is False
    assert probe.identity_source == "none"


def test_adb_live_identity_enriches_and_prefers_live_model(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [_row()])
    seen = {}

    def live_identity(pinned_serial=None):
        seen["serial"] = pinned_serial
        return {
            "model": "SM-A125F/DS",
            "android_ver": "14 (API 34)",
            "build": "UP1A.231005.007",
            "brand": "samsung",
        }

    monkeypatch.setattr(device_info, "get_live_identity", live_identity)
    probe = probe_devices()[0]

    assert seen["serial"] == "R58M12ABCDE"
    assert probe.model == "SM-A125F/DS"
    assert probe.android == "14 (API 34)"
    assert probe.build == "UP1A.231005.007"
    assert probe.brand == "samsung"
    assert probe.identity_source == "adb"
    assert probe.model_known is True


def test_placeholder_serial_is_never_reported_as_a_model(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [
        _row(model=None, usb_product=None)
    ])
    monkeypatch.setattr(device_info, "get_live_identity", lambda pinned_serial=None: {
        "model": "0123456789abcdef",
        "android_ver": "13",
    })

    probe = probe_devices()[0]
    assert probe.model == ""
    assert probe.model_known is False
    assert probe.identity_source == "none"
    assert "0123456789abcdef" not in "\n".join(probe.detail)


def test_placeholder_adb_serial_cannot_probe_another_device(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [
        _row(serial="0123456789abcdef", model=None, usb_product=None)
    ])
    calls = []
    monkeypatch.setattr(
        device_info, "get_live_identity",
        lambda pinned_serial=None: calls.append(pinned_serial) or {"model": "Wrong phone"},
    )

    probe = probe_devices()[0]
    assert calls == []
    assert probe.model == ""
    assert any("placeholder serial" in line for line in probe.detail)


def test_edl_handshake_is_blocked_by_any_active_operation(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [_edl_row()])
    monkeypatch.setattr(jobs, "active_jobs", lambda: [object()])
    calls = []
    monkeypatch.setattr(
        bridge, "qcom_info",
        lambda target, timeout: calls.append((target, timeout)) or "product: Wrong",
    )

    probe = probe_devices()[0]
    assert calls == []
    explanation = ("\n".join(probe.detail) + "\n" + probe.error).lower()
    assert "operation is running" in explanation
    assert "not probed" in explanation
    assert probe.transport == "EDL"


def test_failed_active_operation_check_also_blocks_handshake(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [_edl_row()])

    def failed_check():
        raise RuntimeError("registry unavailable")

    monkeypatch.setattr(jobs, "active_jobs", failed_check)
    calls = []
    monkeypatch.setattr(
        bridge, "qcom_info", lambda target, timeout: calls.append(target) or ""
    )

    probe = probe_devices()[0]
    assert calls == []
    assert "not probed" in probe.error
    assert "Active-operation check failed" in probe.error


def test_qualcomm_edl_product_comes_from_mode_info(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [_edl_row()])
    calls = []

    def qcom_info(target, timeout):
        calls.append((target, timeout))
        return "Qualcomm Sahara\nproduct: SM-A125F\n"

    monkeypatch.setattr(bridge, "qcom_info", qcom_info)
    probe = probe_devices(timeout=9.5)[0]

    assert calls == [("2:7", 9.5)]
    assert probe.model == "SM-A125F"
    assert probe.identity_source == "mode-info"
    assert probe.model_known is True


def test_spd_bsl_product_comes_from_mode_info(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [
        _edl_row(
            key="usb:3-1", transports=["SPD"], mode="spd", vid=0x1782,
            pid=0x0001, bus=3, address=4,
        )
    ])
    monkeypatch.setattr(bridge, "spd_info", lambda target, timeout: "Product:  iTel A56\n")

    probe = probe_devices()[0]
    assert probe.transport == "BSL"
    assert probe.engine == "spd"
    assert probe.model == "iTel A56"
    assert probe.identity_source == "mode-info"
    assert probe.model_known is True


def test_samsung_download_mode_does_not_guess_from_usb_string(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [
        _edl_row(
            key="usb:1-3", transports=["Download mode"], mode="samsung-odin",
            vid=0x04E8, pid=0x685D, usb_product="SAMSUNG Mobile USB",
            brand="Samsung",
        )
    ])

    probe = probe_devices()[0]
    assert probe.transport == "Download"
    assert probe.engine == "samsung"
    assert probe.model == ""
    assert probe.model_known is False
    assert probe.identity_source == "none"
    assert any("does not expose the model automatically" in line for line in probe.detail)


def test_samsung_mtk_rows_report_real_mtk_stage(monkeypatch):
    """Samsung MediaTek stages enumerate under MediaTek VIDs; the advisor
    names the actual MTK transport (BROM/preloader/DA/MTK), and 04e8:685c is
    normal MTP — never a fabricated Samsung BROM."""
    for pid, mode, transport in [
        (0x0003, "mediatek-brom", "BROM"),
        (0x2000, "mediatek-preloader", "Preloader"),
        (0xF200, "mediatek-preloader", "Preloader"),
        (0x0004, "mediatek-da", "DA"),
        (0x201C, "mediatek", "MTK"),
    ]:
        monkeypatch.setattr(bridge, "list_merged", lambda timeout, p=pid, m=mode: [
            _edl_row(
                key="usb:0e8d", transports=[], mode=m, vid=0x0E8D, pid=p,
                usb_product=None, usb_manufacturer="SAMSUNG",
            )
        ])
        probe = probe_devices()[0]
        assert probe.transport == transport, (hex(pid), probe.transport)
        assert probe.engine == "mediatek"
        assert probe.model == ""

    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [
        _edl_row(
            key="usb:04e8", transports=["MTP"], mode="android-mtp",
            vid=0x04E8, pid=0x685C, usb_product=None,
            usb_manufacturer="SAMSUNG",
        )
    ])
    probe = probe_devices()[0]
    assert probe.transport == "MTP"
    assert probe.engine == "unknown"
    assert probe.transport != "BROM"


def test_mode_info_failure_is_captured_without_raising(monkeypatch):
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [_edl_row()])

    def failed_info(target, timeout):
        raise RuntimeError("Sahara timed out")

    monkeypatch.setattr(bridge, "qcom_info", failed_info)
    probe = probe_devices()[0]
    assert "Qualcomm Sahara info failed" in probe.error
    assert "Sahara timed out" in probe.error
    assert probe.model == ""
    assert probe.model_known is False


def test_list_merged_failure_returns_empty_list(monkeypatch):
    def failed_rows(timeout):
        raise RuntimeError("bridge unavailable")

    monkeypatch.setattr(bridge, "list_merged", failed_rows)
    assert probe_devices() == []


def test_pinned_key_returns_only_that_device(monkeypatch):
    first = _row(key="adb:FIRST", serial="FIRST", model="First model")
    second = _row(key="adb:SECOND", serial="SECOND", model="Second model")
    monkeypatch.setattr(bridge, "list_merged", lambda timeout: [first, second])

    result = probe_devices(pinned_key="adb:SECOND")
    assert len(result) == 1
    assert result[0].key == "adb:SECOND"
    assert result[0].model == "Second model"
    assert result[0].serial == "SECOND"
