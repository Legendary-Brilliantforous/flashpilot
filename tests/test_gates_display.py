"""Display gating: buttons enable/disable from backend actions-for.

Runs the real window headless (QT_QPA_PLATFORM=offscreen): registers are
populated at construction, then `bridge.actions_for` is stubbed per test
and `_refresh_gates()` applied. Asserts the enforcement direction —
unsupported actions hidden/disabled, fail-open on backend errors.
"""
import os

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest


@pytest.fixture(scope="module")
def win(test_window):
    # Shared harness: builds the real window, joins the monitor poll thread
    # (its next poll would otherwise emit over the corner mid-assertion and
    # repopulate the live-identity cache from a later module), stops the
    # periodic timers and fully tears everything down at module end.
    w = test_window()
    assert len(w._gated_buttons) > 100, "gated registry unexpectedly small"
    return w


def _button(win, job=None, mode=None, command=None):
    for ref, j, m, c, _base in win._gated_buttons:
        if job is not None and j != job:
            continue
        if mode is not None and m != mode:
            continue
        if command is not None and c != command:
            continue
        btn = ref()
        if btn is not None:
            return btn
    raise AssertionError(f"no live button job={job} mode={mode} command={command}")


def _drive(win, monkeypatch, key, action_ids=None, error=None):
    from python.core import bridge as _bridge

    def stub_actions_for(k, timeout=30):
        assert k == key
        if error is not None:
            raise error
        return {"key": k, "actions": [{"id": a} for a in (action_ids or [])]}

    monkeypatch.setattr(_bridge, "actions_for", stub_actions_for)
    win._display_key = key
    win._last_device_list_sig = ("test-sig",)
    win._gate_cache = {}
    win._refresh_gates()


def test_frp_hidden_for_edl_without_workflow(win, monkeypatch):
    _drive(win, monkeypatch, "usb:9-9",
           ["qualcomm_edl_flash", "read_device_info", "reboot_device"])
    btn = _button(win, job="Remove FRP", mode="ADB")
    assert btn.isEnabled() is False
    assert "BACKEND" in btn.toolTip()


def test_frp_shown_for_download_with_workflow(win, monkeypatch):
    _drive(win, monkeypatch, "usb:9-9",
           ["samsung_odin_flash", "frp_workflow", "read_device_info"])
    assert _button(win, job="Remove FRP", mode="ADB").isEnabled() is True
    # MDM needs the ADB mechanism: absent here, so hidden.
    assert _button(win, job="Remove MDM", mode="ADB").isEnabled() is False


def test_direct_buttons_follow_protocol(win, monkeypatch):
    _drive(win, monkeypatch, "usb:9-9",
           ["qualcomm_edl_flash", "frp_workflow", "read_device_info"])
    assert _button(win, command="qcom-flash").isEnabled() is True
    assert _button(win, command="mtk-flash").isEnabled() is False
    assert _button(win, command="spd-flash").isEnabled() is False
    assert _button(win, command="qcom-frp-reset").isEnabled() is True


def test_fail_open_on_backend_error(win, monkeypatch):
    from python.core.bridge import BridgeError

    _drive(win, monkeypatch, "usb:9-9", error=BridgeError("no bridge"))
    assert _button(win, job="Remove FRP", mode="ADB").isEnabled() is True
    assert _button(win, command="mtk-flash").isEnabled() is True


def test_fail_open_without_selection(win, monkeypatch):
    from python.core import bridge as _bridge

    called = []

    def stub_actions_for(k, timeout=30):  # pragma: no cover
        called.append(k)
        return {"key": k, "actions": []}

    monkeypatch.setattr(_bridge, "actions_for", stub_actions_for)
    win._display_key = None
    win._gate_cache = {}
    win._refresh_gates()
    assert called == []
    assert _button(win, job="Remove FRP", mode="ADB").isEnabled() is True


def _dongle_state():
    """Synthetic DeviceMonitor state for a Qualcomm Android modem/dongle
    (05c6:90b4, RNDIS + ADB 255/66/1), ADB authorized via the server."""
    usb_dev = {
        "vid": 0x05C6, "pid": 0x90B4, "bus": 1, "address": 57,
        "product": "Android", "manufacturer": "Android",
        "serial": "3588b020", "is_samsung": False,
        "interfaces": [
            {"class": 224, "subclass": 1, "protocol": 3, "endpoints": []},
            {"class": 10, "subclass": 0, "protocol": 0, "endpoints": []},
            {"class": 255, "subclass": 0, "protocol": 0, "endpoints": []},
            {"class": 255, "subclass": 66, "protocol": 1, "endpoints": []},
        ],
    }
    adb_dev = {"serial": "3588b020", "state": "device", "extra": "transport:usb"}
    return {
        "samsung": [], "mtk": [], "hid": [], "adb": [adb_dev],
        "fastboot": [], "edl": [], "qcom": [usb_dev], "spd": [],
        "apple": [], "other_android": [],
        "mode": "QUALCOMM DEVICE (modem / normal mode)",
    }


def test_qcom_corner_shows_adb_overlay(win, monkeypatch):
    """Regression: the top-right corner for a non-EDL Qualcomm device with
    authorized ADB must name the ADB transport (it previously showed only
    the VID:PID line, and stale builds showed MTP)."""
    from python.core import devices as _dev
    from python.core import bridge as _bridge

    # Hermetic: the rebuild's live scan must see exactly this device set
    # (the real bus may hold other hardware whose rows overwrite the
    # synthetic corner).
    _LAST_TEST_STATE["state"] = _dongle_state()
    monkeypatch.setattr(_dev, "list_devices", _stub_list_for_state)
    monkeypatch.setattr(_bridge, "list_merged", _stub_list_for_state)
    win._on_device_state(_dongle_state())
    text = win.conn_state.text()
    assert "05c6:90b4" in text
    assert "ADB" in text and "3588b020" in text, f"corner missing ADB line: {text!r}"
    assert "MTP" not in text


def test_adb_begin_retries_transient_validation_once(win, monkeypatch):
    """_adb_begin: a transient backend refusal (device mid re-enumeration)
    retries once after settling instead of telling the user 'no adb'
    while the monitor shows the device connected."""
    from python.core import bridge as _bridge
    from python.core import devices as _dev
    from python.core import jobs as _jobs
    from python.gui.qt_app import _flow_end

    row = {"key": "adb:STUB1234", "label": "Stub", "transports": ["ADB"],
           "serial": "STUB1234",
           "usb": {"vid": 0x18D1, "serial": "STUB1234"},
           "adb": {"serial": "STUB1234", "state": "device", "extra": ""}}
    monkeypatch.setattr(_dev, "candidates_for_modes", lambda modes: [row])
    calls = {"n": 0}

    def stub_validate(key, aid):
        calls["n"] += 1
        assert (key, aid) == ("adb:STUB1234", "adb_shell")
        if calls["n"] == 1:
            raise _bridge.BridgeError("USB error: Device not found")
        return {"allowed": True}

    monkeypatch.setattr(_bridge, "validate_action", stub_validate)
    try:
        serial, key, flux = win._adb_begin("Battery report", "battery_report")
        assert (serial, key) == ("STUB1234", "adb:STUB1234")
        assert flux is not None and flux.state == "VALIDATED"
        assert calls["n"] == 2
        _jobs.finish_job(flux.job_id, "CANCELLED", "test", "TEST")
    finally:
        _flow_end(key="adb:STUB1234")


def test_adb_begin_no_retry_on_settled_refusal(win, monkeypatch):
    """Unsupported-action refusals fail fast (no pointless settle wait)."""
    from python.core import bridge as _bridge
    from python.core import devices as _dev
    from python.gui.qt_app import _flow_end

    row = {"key": "adb:STUB1234", "label": "Stub", "transports": ["ADB"],
           "serial": "STUB1234",
           "usb": {"vid": 0x18D1, "serial": "STUB1234"},
           "adb": {"serial": "STUB1234", "state": "device", "extra": ""}}
    monkeypatch.setattr(_dev, "candidates_for_modes", lambda modes: [row])
    calls = {"n": 0}

    def stub_validate(key, aid):
        calls["n"] += 1
        raise _bridge.BridgeError("action not supported",
                                  code="ACTION_NOT_SUPPORTED")

    monkeypatch.setattr(_bridge, "validate_action", stub_validate)
    import time as _t

    start = _t.monotonic()
    try:
        assert win._adb_begin("Battery report", "battery_report") == (None, None, None)
    finally:
        _flow_end(key="adb:STUB1234")
    assert calls["n"] == 1
    assert _t.monotonic() - start < 2.0, "settled refusal must not sleep"


def test_pick_device_retries_empty_once(win, monkeypatch):
    """A scan that misses a re-enumerating device retries once and picks
    it up — tools stop refusing with 'no device' mid-flap."""
    calls = {"n": 0}

    def stub_choose(label, modes):
        calls["n"] += 1
        return None if calls["n"] == 1 else "adb:X"

    monkeypatch.setattr(win, "_choose_device", stub_choose)
    assert win._pick_device("Battery report", "ADB") == "adb:X"
    assert calls["n"] == 2


def test_pick_device_empty_twice_gives_up(win, monkeypatch):
    calls = {"n": 0}

    def stub_choose(label, modes):
        calls["n"] += 1
        return None

    monkeypatch.setattr(win, "_choose_device", stub_choose)
    import time as _t

    start = _t.monotonic()
    assert win._pick_device("Battery report", "ADB") is None
    assert calls["n"] == 2
    assert _t.monotonic() - start >= 2.4


def test_pick_device_falls_back_to_monitor_rows_when_scans_empty(win, monkeypatch):
    """Multi-phone detection: when both scans come up empty, the
    DeviceMonitor's cached row is used before giving up."""
    monkeypatch.setattr(win, "_choose_device", lambda label, modes: None)
    monitor = getattr(win, "_monitor", None)
    monkeypatch.setattr(monitor, "_last_state", {"ADB": [{"key": "adb:STUB1234", "label": "Stub"}]})
    assert win._pick_device("Battery report", "ADB") == "adb:STUB1234"


def test_pick_device_cancel_never_retried(win, monkeypatch):
    calls = {"n": 0}

    def stub_choose(label, modes):
        calls["n"] += 1
        return "__cancelled__"

    monkeypatch.setattr(win, "_choose_device", stub_choose)
    assert win._pick_device("Battery report", "ADB") == "__cancelled__"
    assert calls["n"] == 1


def test_mtk_brom_pick_uses_longer_wait_budget():
    """MTK / BROM-targeted picks wait well past the short settle window —
    a phone entering BROM via Vol-key + USB plug can take 10-30 s to
    enumerate before the scan sees it."""
    from python.gui.qt_app import _device_pick_wait_seconds

    assert _device_pick_wait_seconds({"MTK BROM"}) == 25.0
    assert _device_pick_wait_seconds({"MTK"}) == 25.0
    assert _device_pick_wait_seconds("MTK BROM") == 25.0
    assert _device_pick_wait_seconds({"ADB"}) == 2.5
    assert _device_pick_wait_seconds({"SPD"}) == 25.0


def test_pick_device_mtk_brom_waits_then_gives_up(win, monkeypatch):
    """An MTK/BROM pick waits the mode-aware budget before giving up."""
    monkeypatch.setattr("python.gui.qt_app._device_pick_wait_seconds", lambda modes: 0.2)
    monkeypatch.setattr(win, "_choose_device", lambda label, modes: None)
    monkeypatch.setattr(win, "_monitor_fallback", lambda modes: None)
    import time as _t

    start = _t.monotonic()
    assert win._pick_device("Flash Firmware", {"MTK BROM"}) is None
    assert _t.monotonic() - start < 2.0


def _mtk_composite_state():
    """MediaTek 0e8d:201c with an ADB interface, server-authorized — the
    user's exact device shape."""
    usb_dev = {
        "vid": 0x0E8D, "pid": 0x201C, "bus": 2, "address": 50,
        "product": "TECNO SPARK 8", "manufacturer": "TECNO MOBILE LIMITED",
        "serial": "06977371AD102074", "is_samsung": False,
        "interfaces": [{"class": 255, "subclass": 66, "protocol": 1,
                        "endpoints": []}],
    }
    adb_dev = {"serial": "06977371AD102074", "state": "device", "extra": "transport:usb"}
    return {
        "samsung": [], "mtk": [usb_dev], "hid": [], "adb": [adb_dev],
        "fastboot": [], "edl": [], "qcom": [], "spd": [],
        "apple": [], "other_android": [],
        "mode": "ADB ENABLED (debug composite) - normal boot",
    }


def test_mtk_corner_shows_adb_overlay(win, monkeypatch):
    """Regression: the mtk_devs corner branch never called _adb_overlay —
    a Tecno with authorized ADB showed only 'MediaTek low-level' in the
    top-right corner while ADB Status showed connected."""
    from python.core import devices as _dev
    from python.core import bridge as _bridge

    _LAST_TEST_STATE["state"] = _mtk_composite_state()
    monkeypatch.setattr(_dev, "list_devices", _stub_list_for_state)
    monkeypatch.setattr(_bridge, "list_merged", _stub_list_for_state)
    win._on_device_state(_mtk_composite_state())
    text = win.conn_state.text()
    assert "0e8d:201c" in text
    assert "ADB" in text and "06977371AD102074" in text, f"corner missing ADB line: {text!r}"


def test_adb_begin_server_row_fallback(win, monkeypatch):
    """The exact 'shows connected but actions say no adb' gap: the merged
    pick misses (USB descriptor flap) while the ADB daemon still reports
    the device — the daemon row must be used instead of refusing."""
    from python.core import bridge as _bridge
    from python.core import devices as _dev
    from python.core import jobs as _jobs
    from python.gui.qt_app import _flow_end

    # Both scans miss (flap): candidates empty twice.
    monkeypatch.setattr(_dev, "candidates_for_modes", lambda modes: [])
    # But the daemon reports exactly one authorized device.
    monkeypatch.setattr(_bridge, "adb_status",
                        lambda: [{"serial": "R9XFLAP1", "state": "device",
                                  "extra": ""}])

    def stub_validate(key, aid):
        assert (key, aid) == ("adb:R9XFLAP1", "adb_shell")
        return {"allowed": True}

    monkeypatch.setattr(_bridge, "validate_action", stub_validate)
    try:
        serial, key, flux = win._adb_begin("Battery report", "battery_report")
        assert (serial, key) == ("R9XFLAP1", "adb:R9XFLAP1")
        assert flux is not None
        _jobs.finish_job(flux.job_id, "CANCELLED", "test", "TEST")
    finally:
        _flow_end(key="adb:R9XFLAP1")


def test_adb_begin_server_fallback_multiple_picks(win, monkeypatch):
    """Pick misses + several authorized daemon rows: the daemon-row picker
    appears (never a bare refuse), and dismissing it stops nothing."""
    from python.core import bridge as _bridge
    from python.core import devices as _dev
    from python.core import jobs as _jobs
    from python.gui.qt_app import _flow_end

    monkeypatch.setattr(_dev, "candidates_for_modes", lambda modes: [])
    monkeypatch.setattr(_bridge, "adb_status",
                        lambda: [{"serial": "A1", "state": "device", "extra": ""},
                                 {"serial": "B1", "state": "device", "extra": ""}])
    monkeypatch.setattr(win, "_pick_from_keys",
                        lambda label, keys: "__cancelled__")

    def boom(key, aid):  # pragma: no cover
        raise AssertionError("must not validate after dismissal")

    monkeypatch.setattr(_bridge, "validate_action", boom)
    try:
        assert win._adb_begin("Battery report", "battery_report") == (None, None, None)
    finally:
        _flow_end(key=None)


def test_adb_begin_server_fallback_zero_warns(win, monkeypatch):
    from python.core import bridge as _bridge
    from python.core import devices as _dev
    from python.gui.qt_app import _flow_end

    monkeypatch.setattr(_dev, "candidates_for_modes", lambda modes: [])
    monkeypatch.setattr(_bridge, "adb_status", lambda: [])

    try:
        assert win._adb_begin("Battery report", "battery_report") == (None, None, None)
    finally:
        _flow_end(key=None)


def _stub_list_for_state(_unused=None):
    """Merged rows for whatever synthetic state the test drives: the
    monitor's per-category devices become rows (hermetic list_devices /
    list_merged stand-in — the real bridge sees only the physical bus)."""
    try:
        st = _LAST_TEST_STATE["state"]
    except (NameError, KeyError):
        return []
    rows = []
    seen = set()
    for cat in ("samsung", "mtk", "qcom", "spd", "apple", "other_android"):
        for d in (st.get(cat) or []):
            if not isinstance(d, dict):
                continue
            key = f"adb:{d['serial']}" if d.get("serial") else (
                f"usb:{d.get('vid', 0):04x}:{d.get('pid', 0):04x}"
                f"@{d.get('bus')}:{d.get('address')}")
            if key in seen:
                continue
            seen.add(key)
            adb = next((a for a in (st.get("adb") or [])
                        if isinstance(a, dict) and a.get("serial") == d.get("serial")), None)
            rows.append({
                "key": key,
                "label": f"{d.get('product', 'USB')} · {d.get('serial', '')} · "
                         f"{d.get('vid', 0):04x}:{d.get('pid', 0):04x}",
                "transports": ["ADB"] if adb else ["USB"],
                "serial": d.get("serial"),
                "usb": d,
                "adb": adb,
            })
    return rows


_LAST_TEST_STATE = {"state": {}}


def _two_device_state():
    """Tecno (MTK+ADB) + dongle (QCOM+ADB), both server-authorized."""
    tecno = {
        "vid": 0x0E8D, "pid": 0x201C, "bus": 2, "address": 50,
        "product": "TECNO SPARK 8", "manufacturer": "TECNO MOBILE LIMITED",
        "serial": "06977371AD102074", "is_samsung": False,
        "interfaces": [{"class": 255, "subclass": 66, "protocol": 1,
                        "endpoints": []}],
    }
    dongle = {
        "vid": 0x05C6, "pid": 0x90B4, "bus": 1, "address": 57,
        "product": "Android", "manufacturer": "Android",
        "serial": "3588b020", "is_samsung": False,
        "interfaces": [{"class": 255, "subclass": 66, "protocol": 1,
                        "endpoints": []}],
    }
    adb = [
        {"serial": "06977371AD102074", "state": "device", "extra": ""},
        {"serial": "3588b020", "state": "device", "extra": ""},
    ]
    return {
        "samsung": [], "mtk": [tecno], "hid": [], "adb": adb,
        "fastboot": [], "edl": [], "qcom": [dongle], "spd": [],
        "apple": [], "other_android": [],
        "mode": "ADB ENABLED (debug composite) - normal boot",
    }


def test_two_device_switching_display(win, monkeypatch):
    """Both phones render distinct rows; clicking switches the display."""
    from python.core import devices as _dev
    from python.core import bridge as _bridge

    # Hermetic: the rebuild's list_devices must see BOTH devices (the
    # real bridge only sees what is physically on the bus).
    def stub_list():
        st = _two_device_state()
        rows = []
        for d in st["mtk"] + st["qcom"]:
            key = f"adb:{d['serial']}"
            rows.append({
                "key": key,
                "label": f"{d['product']} · {d['serial']} · "
                         f"{d['vid']:04x}:{d['pid']:04x}",
                "transports": ["ADB"],
                "serial": d["serial"],
                "usb": d,
                "adb": {"serial": d["serial"], "state": "device", "extra": ""},
            })
        return rows

    monkeypatch.setattr(_dev, "list_devices", stub_list)
    monkeypatch.setattr(_bridge, "list_merged", stub_list)
    win._on_device_state(_two_device_state())
    # Both rows present with the ADB overlay on each.
    rows = [win.device_list.item(i) for i in range(win.device_list.count())]
    texts = [r.text() for r in rows]
    assert len(texts) == 2, f"expected 2 rows, got {texts}"
    assert any("TECNO" in t for t in texts), texts
    assert any("3588b020" in t for t in texts), texts
    # Click row 0 → display key switches to its key; click row 1 → other.
    for i in (0, 1):
        win._on_device_picked(rows[i])
        key = win._display_key
        assert key, "no display key after pick"
        # The corner reflects the picked device.
        text = win.conn_state.text()
        assert (key in text) or ("TECNO" in text) or ("3588b020" in text), \
            f"row {i} pick did not switch display: {text!r}"


def test_refresh_retries_when_scan_drops_a_device(win, monkeypatch):
    """The rebuild's second live scan can hit a flap window and drop a
    device the monitor just saw: settle-retry once, then render."""
    from python.core import devices as _dev

    calls = {"n": 0}

    def flaky_list():
        calls["n"] += 1
        rows = stub_two_rows()
        # First scan drops the Tecno (mid re-enumeration); second sees both.
        return rows if calls["n"] >= 2 else rows[:1]

    def stub_two_rows():
        st = _two_device_state()
        return [
            {"key": f"adb:{d['serial']}",
             "label": f"{d['product']} · {d['serial']}",
             "transports": ["ADB"], "serial": d["serial"], "usb": d,
             "adb": {"serial": d["serial"], "state": "device", "extra": ""}}
            for d in st["mtk"] + st["qcom"]
        ]

    monkeypatch.setattr(_dev, "list_devices", flaky_list)
    win._monitor._last_state = _two_device_state()
    win._refresh_device_list()
    assert calls["n"] >= 2, "retry should have fired"
    texts = [win.device_list.item(i).text()
             for i in range(win.device_list.count())]
    assert len(texts) == 2, f"both rows must render after retry: {texts}"


def test_adb_begin_multi_daemon_shows_picker(win, monkeypatch):
    """Pick misses + several authorized daemon rows: the picker appears
    over the daemon rows instead of refusing ('Pick a device' toast)."""
    from python.core import bridge as _bridge
    from python.core import devices as _dev
    from python.core import jobs as _jobs
    from python.gui.qt_app import _flow_end

    monkeypatch.setattr(_dev, "candidates_for_modes", lambda modes: [])
    monkeypatch.setattr(_bridge, "adb_status",
                        lambda: [{"serial": "A1", "state": "device", "extra": ""},
                                 {"serial": "B1", "state": "device", "extra": ""}])
    picked = {}

    def stub_pick(keys):
        picked["keys"] = keys
        return "adb:B1"

    monkeypatch.setattr(win, "_pick_from_keys",
                        lambda label, keys: stub_pick(keys))

    def stub_validate(key, aid):
        assert (key, aid) == ("adb:B1", "adb_shell")
        return {"allowed": True}

    monkeypatch.setattr(_bridge, "validate_action", stub_validate)
    try:
        serial, key, flux = win._adb_begin("Battery report", "battery_report")
        assert picked["keys"] == ["adb:A1", "adb:B1"]
        assert (serial, key) == ("B1", "adb:B1")
        _jobs.finish_job(flux.job_id, "CANCELLED", "test", "TEST")
    finally:
        _flow_end(key="adb:B1")


def test_mode_chip_mediatek_label_is_not_other():
    """Regression: 'MEDIATEK' does not contain the substring 'MTK' - a
    generic MTK-mode label ('MEDIATEK MODE (VID 0x0E8D PID 0x2008)') used
    to fall all the way through to OTHER."""
    from python.gui.qt_app import _mode_chip

    label, *_ = _mode_chip("MEDIATEK MODE (VID 0x0E8D PID 0x2008)")
    assert label == "MTK"
    # The MTK shorthand stays MTK; BROM keeps its more specific chip.
    label, *_ = _mode_chip("MTK (download agent)")
    assert label == "MTK"
    label, *_ = _mode_chip("SAMSUNG MTK BROM (held state)")
    assert label == "BROM"


def test_detect_mode_tecno_normal_boot_names_protocol_not_other():
    """Regression: a Tecno in normal boot (0e8d:2008, still-image/MTP
    interface class 6/1/1, product string 'Android ADB Interface', no ADB
    row) used to be claimed as low-level MediaTek by the first MTK loop -
    the badge showed OTHER. It must name the actual USB protocol."""
    from python.gui.qt_app import _detect_mode

    tecno = {
        "vid": 0x0E8D, "pid": 0x2008, "bus": 2, "address": 8,
        "manufacturer": "TECNO", "product": "Android ADB Interface",
        "serial": "151923756T008654",
        "interfaces": [{"class": 6, "subclass": 1, "protocol": 1}],
    }
    mode = _detect_mode([], [tecno])
    assert "PTP" in mode or "MTP" in mode
    assert "OTHER" not in mode
    assert "MEDIA" not in mode

    # Low-level PIDs keep their MediaTek labels.
    assert "BROM" in _detect_mode([], [dict(tecno, pid=0x0003, interfaces=[])])
    assert "PRELOADER" in _detect_mode([], [dict(tecno, pid=0x2000, interfaces=[])])
    assert "DA (flashing active)" in _detect_mode(
        [], [dict(tecno, pid=0x0004, interfaces=[])])
    # Preloader USB VCOM + OEM variant family names the preloader stage too.
    for pid in (0x2001, 0xF200, 0xD1E9, 0xD1E2, 0xD1EC, 0xD1DD):
        assert "PRELOADER" in _detect_mode(
            [], [dict(tecno, pid=pid, interfaces=[])]), hex(pid)
    # Emergency DA variants (0x0001/0x0002) name the DA stage.
    for pid in (0x0001, 0x0002, 0x1004):
        assert "DA (flashing active)" in _detect_mode(
            [], [dict(tecno, pid=pid, interfaces=[])]), hex(pid)

    # A Samsung device with no recognizable interfaces still resolves via
    # the PID table (existing behavior unchanged).
    assert _detect_mode([{"vid": 0x04E8, "pid": 0x6860, "interfaces": []}],
                        []) == "NORMAL BOOT / SETUP WIZARD (MTP)"
    # 0x685c is a normal-boot Samsung MTP PID, never a BootROM.
    assert _detect_mode([{"vid": 0x04E8, "pid": 0x685C, "interfaces": []}],
                        []) == "NORMAL BOOT (MTP) - pid 0x685c"


def test_mode_chip_qualcomm_normal_is_not_mtp():
    """Regression: 'QUALCOMM DEVICE (modem / normal mode)' contains the
    substring 'normal' and used to fall through to the MTP chip - the
    badge showed MTP for a Qualcomm-normal setup."""
    from python.gui.qt_app import _mode_chip

    label, *_ = _mode_chip("QUALCOMM DEVICE (modem / normal mode)")
    assert label == "QUALCOMM"
    # Samsung's normal-boot string keeps its MTP chip.
    label, *_ = _mode_chip("NORMAL BOOT / SETUP WIZARD (MTP)")
    assert label == "MTP"
    # ADB strings stay ADB.
    label, *_ = _mode_chip("ADB ENABLED (debug composite) - normal boot")
    assert label == "ADB"
    # EDL keeps its own chip: "Emergency Download" contains the substring
    # 'download' and used to fall through to the DOWNLOAD chip.
    label, *_ = _mode_chip("EDL MODE (Qualcomm Emergency Download)")
    assert label == "EDL"


def test_detect_mode_qualcomm_9006_is_diag_not_generic():
    """Regression: Qualcomm HS-USB Diagnostics (05c6:9006) is a distinct
    mode (Moto/Qualcomm devices in Diag) - it used to fold into the
    generic 'QUALCOMM DEVICE (modem / normal mode)' label."""
    from python.gui.qt_app import _detect_mode

    diag = {
        "vid": 0x05C6, "pid": 0x9006, "bus": 2, "address": 9,
        "interfaces": [{"class": 2, "subclass": 2, "protocol": 1}],
    }
    mode = _detect_mode([], [], [], [], [], [diag])
    assert "DIAG" in mode
    assert "9006" in mode
    # A non-diag Qualcomm device keeps the generic label.
    modem = {"vid": 0x05C6, "pid": 0x90DB, "interfaces": []}
    assert _detect_mode([], [], [], [], [], [modem]) == \
        "QUALCOMM DEVICE (modem / normal mode)"


def test_merged_rows_surface_adb_without_descriptor_interfaces():
    """Regression: the monitor moved to Rust merged rows, which carry NO USB
    descriptor `interfaces`. `_has_adb_iface` only understood a raw device dict
    or a bare interface list, so an authorized phone rendered as
    'ANDROID DEVICE (VID ...)' at the top right and the 'ADB Status' card
    stayed 'Not connected' - even though the row carried an explicit ADB
    transport. For that shape, transports/adb_state is the ADB signature."""
    from python.gui.qt_app import (
        _adb_overlay, _detect_mode, _generic_android_mode, _has_adb_iface,
    )

    row = {
        "key": "usb:0e8d:201c@2:120", "transports": ["ADB"],
        "vid": 0x0E8D, "pid": 0x201C, "bus": 2, "address": 120,
        "serial": "06977371AD102074", "is_adb": False, "adb_state": "device",
        "usb_product": "TECNO SPARK 8", "usb_manufacturer": "TECNO",
        "mode": "mediatek",
    }
    adb = [{"serial": "06977371AD102074", "state": "device",
            "extra": "model:KG6-GL"}]

    assert _has_adb_iface(row)
    # These labels feed the top-right "USB Mode" card + the ModeBadge, and the
    # "ADB Status" probe gate keys on "ADB" being present in the mode string.
    assert "ADB" in _generic_android_mode(row)
    assert "ADB" in _detect_mode([], [], adb, [], [], [], [],
                                 other_android=[row])
    assert _adb_overlay(adb, row) == "\nADB · connected (06977371AD102074)"

    # The pre-existing shapes keep working.
    assert _has_adb_iface({"interfaces": [
        {"class": 255, "subclass": 66, "protocol": 1}]})
    assert _has_adb_iface([{"class": 255, "subclass": 66, "protocol": 1}])
    assert not _has_adb_iface({"interfaces": [
        {"class": 6, "subclass": 1, "protocol": 1}]})

    # A non-ADB merged row is unchanged - never a false ADB claim.
    plain = dict(row, transports=["MTP"], adb_state=None)
    assert not _has_adb_iface(plain)
    assert "ADB" not in _generic_android_mode(plain)
    assert _adb_overlay(adb, plain) is None


def test_detect_mode_spd_download_pids_0001_0002_and_4d00():
    """Regression: the SPD download/engineering mode must cover the full
    BSL-native download PID set (0x4D00/0x4D02/0x4E00) plus the doc-observed
    download PIDs (0x0001/0x0002) — parity with the Rust
    `spd::is_download_pid` SPD_DOWNLOAD_PIDS union."""
    from python.gui.qt_app import _detect_mode, _spd_mode

    for pid in (0x4D00, 0x4D02, 0x4E00, 0x0001, 0x0002):
        d = {"vid": 0x1782, "pid": pid, "bus": 2, "address": 7,
             "interfaces": []}
        assert _spd_mode(d) == "SPD DOWNLOAD MODE (Spreadtrum FDL / BROM)", \
            f"pid {pid:#06x} should be a download mode"
        # _detect_mode routes the download-mode SPD row into the SPD branch.
        assert _detect_mode([], [], [], [], [], [], [d]) == \
            "SPD DOWNLOAD MODE (Spreadtrum FDL / BROM)"

    d = {"vid": 0x1782, "pid": 0x1234, "bus": 2, "address": 7,
         "interfaces": []}
    assert _spd_mode(d) == "SPREADTRUM DEVICE (normal / other)"


def test_detect_mode_mtk_prefix_is_brand_aware():
    """Chip detection knows the model brand: a TECNO/Samsung/LG MediaTek
    stage is labelled with its brand, not as a generic MEDIATEK device."""
    from python.gui.qt_app import _detect_mode

    tecno = {"vid": 0x0E8D, "pid": 0x2000, "bus": 2, "address": 9,
             "manufacturer": "TECNO", "product": "MT65xx Preloader",
             "interfaces": []}
    assert _detect_mode([], [tecno], [], []) == \
        "TECNO MTK PRELOADER (first bootloader stage)"

    samsung = {"vid": 0x0E8D, "pid": 0x2001, "bus": 2, "address": 9,
               "manufacturer": "SAMSUNG", "product": "MT65xx Preloader",
               "interfaces": []}
    assert _detect_mode([], [samsung], [], []) == \
        "SAMSUNG MTK PRELOADER (first bootloader stage)"

    # OEM VID BROM (LG 0x1004) names both the chip and the brand.
    lg = {"vid": 0x1004, "pid": 0x0003, "bus": 2, "address": 9,
          "manufacturer": "LG Electronics", "product": "",
          "interfaces": []}
    assert _detect_mode([], [lg], [], []) == "LG MTK BROM (held state)"


def test_apple_devices_are_detected_and_not_generic_android():
    """Apple (iPhone/iPad) USB devices (VID 0x05ac) are detected as Apple and
    never folded into the generic Android bucket."""
    from python.gui.qt_app import (
        _apple_mode, _detect_mode, _generic_android_mode, _is_apple,
    )

    apple = {
        "vid": 0x05AC, "pid": 0x12A8, "bus": 2, "address": 11,
        "manufacturer": "Apple Inc.", "product": "iPhone", "interfaces": [],
    }
    assert _is_apple(apple) is True
    assert _is_apple({"vid": 0x04E8, "pid": 0x6860, "interfaces": []}) is False
    assert _generic_android_mode(apple) is False

    assert _apple_mode(apple) == "APPLE DEVICE (normal / other)"
    assert _apple_mode(dict(apple, pid=0x1222)) == \
        "APPLE DFU MODE (Device Firmware Update)"
    assert _apple_mode(dict(apple, product="iPhone Recovery")) == \
        "APPLE RECOVERY MODE (iTunes restore)"
    assert _detect_mode([], [], [], None, None, None, None, [apple]) == \
        "APPLE DEVICE (normal / other)"
    assert _detect_mode([], [], [], None, None, None, None,
                         [dict(apple, pid=0x1222)]) == \
        "APPLE DFU MODE (Device Firmware Update)"


def test_spd_mode_is_brand_aware():
    from python.gui.qt_app import _spd_mode

    d = {"vid": 0x1782, "pid": 0x4D00, "bus": 2, "address": 7,
         "manufacturer": "itel", "product": "", "interfaces": []}
    assert _spd_mode(d) == "ITEL SPD DOWNLOAD MODE (Spreadtrum FDL / BROM)"


def test_battery_load_test_button_delegates_to_rust_flow(win, monkeypatch):
    """General > Battery > Start Load Test must call the Rust
    `battery_load_test` flow instead of measuring in Python (the old Python
    handler treated microvolts as millivolts and kept USB charging on)."""
    import threading

    from python.core import bridge as _bridge
    from python.core import core as _core

    seen = {}
    done = threading.Event()

    class FakeFlow:
        def __init__(self, key, label):
            seen["key"] = key
            seen["label"] = label

        def run(self, ctx, log):
            seen["serial"] = ctx.get("serial")
            seen["device_key"] = ctx.get("device_key")
            log("   >>> BATTERY IS GOOD - healthy, no replacement needed")
            done.set()

    def no_shell(*_a, **_k):
        raise AssertionError("load test must not measure through Python adb_shell")

    monkeypatch.setattr(win, "_adb_begin",
                        lambda *_a, **_k: ("SER123", "adb:SER123", None))
    monkeypatch.setattr(_core, "_RustFlow", FakeFlow)
    monkeypatch.setattr(_bridge, "adb_shell", no_shell)

    win._battery_load_test_run()
    assert done.wait(2.0), "battery load test worker did not run"
    assert seen["key"] == "battery_load_test"
    assert seen["serial"] == "SER123"
    assert seen["device_key"] == "adb:SER123"
