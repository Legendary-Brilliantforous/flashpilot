"""Live, read-only device identity probes for the FlashPilot advisor.

The only bridge entry points used here are ``list_merged`` (USB/ADB
enumeration), the read-only ``qcom_info``/``spd_info`` commands, and ADB
getprop identity lookups through ``device_info.get_live_identity``.  This
module never runs a flow, uploads a payload, writes a partition, reboots a
device, or changes its mode.

Serials remain unmasked in :class:`DeviceProbe` so the GUI can choose its own
presentation.  Callers must use :mod:`python.core.ai.guard` to redact them
before sending probe data outside the process.
"""

from __future__ import annotations

from dataclasses import dataclass, field
import re

from python.core import bridge, device_info, jobs

from .guard import redact

__all__ = ["DeviceProbe", "probe_devices"]


@dataclass
class DeviceProbe:
    key: str = ""             # canonical device key, e.g. "adb:<serial>" / "usb:<ports>"
    transport: str = ""       # ADB | Download | BROM | EDL | Fastboot | BSL | MTP | unknown
    engine: str = ""          # samsung | mediatek | qualcomm | spd | rockchip | apple | unknown
    model: str = ""           # device model / marketing name, "" when unknown
    brand: str = ""
    serial: str = ""
    android: str = ""
    build: str = ""
    identity_source: str = "" # adb | usb | mode-info | none
    model_known: bool = False # False when the mode does not expose the model
    detail: list[str] = field(default_factory=list)  # short evidence lines
    error: str = ""


_TRANSPORT_LABELS = {
    "adb": "ADB",
    "download": "Download",
    "download mode": "Download",
    "samsung download": "Download",
    "brom": "BROM",
    "mtk": "MTK",
    "mediatek": "MTK",
    "mtk brom": "BROM",
    "brom (mtk)": "BROM",
    "preloader": "Preloader",
    "mtk preloader": "Preloader",
    "da": "DA",
    "mtk da": "DA",
    "edl": "EDL",
    "fastboot": "Fastboot",
    "bsl": "BSL",
    "spd": "BSL",
    "mtp": "MTP",
}

_MODE_TRANSPORTS = {
    "adb": "ADB",
    "android-adb": "ADB",
    "android-mtp": "MTP",
    "mtp": "MTP",
    "fastboot": "Fastboot",
    "qualcomm-edl": "EDL",
    "samsung-download": "Download",
    "samsung-odin": "Download",
    "mediatek-brom": "BROM",
    "mediatek-preloader": "Preloader",
    "mediatek-da": "DA",
    "mediatek": "MTK",
    "spd": "BSL",
}

_BOOTLOADER_TRANSPORTS = {
    "Download", "BROM", "Preloader", "DA", "MTK", "EDL", "Fastboot", "BSL",
}
_ENGINE_PREFIXES = ("samsung", "mediatek", "qualcomm", "spd", "rockchip", "apple")
_MISSING_VALUES = {"", "adb", "unknown", "n/a", "na", "none", "null", "?"}
_PLACEHOLDER_VALUES = {
    "0123456789abcdef",
    "0123456789abcde",
    "0123456789abc",
    "0123456789ab",
    "0123456789",
    "1234567890abcdef",
    "1234567890abcde",
    "abcdef0123456789",
}
_PLACEHOLDER_RE = re.compile(r"^(?:012345.*|123456.*|0+|1+)$", re.IGNORECASE)
_INFO_LINE_RE = re.compile(
    r"^\s*[\"']?([A-Za-z][A-Za-z0-9_ -]*)[\"']?\s*[:=]\s*(.+?)\s*$"
)
_INFO_MODEL_KEYS = ("model", "model_name", "product", "product_name", "device_name", "name")


def _text(value) -> str:
    return "" if value is None else str(value).strip()


def _looks_placeholder(value: str) -> bool:
    text = _text(value).lower()
    if text in _MISSING_VALUES or text in _PLACEHOLDER_VALUES:
        return True
    if _PLACEHOLDER_RE.fullmatch(text):
        return True
    return len(text) >= 8 and len(set(text)) == 1


def _clean_field(value) -> str:
    text = _text(value)
    return "" if _looks_placeholder(text) else text


def _clean_model(value) -> str:
    # A placeholder serial occasionally leaks into a model/product field.
    # Treat it as missing rather than presenting it as device identity.
    return _clean_field(value)


def _transport(row: dict) -> str:
    transports = row.get("transports")
    if isinstance(transports, str):
        transports = [transports]
    if isinstance(transports, (list, tuple)):
        for entry in transports:
            canonical = _TRANSPORT_LABELS.get(_text(entry).lower())
            if canonical:
                return canonical
    return _MODE_TRANSPORTS.get(_text(row.get("mode")).lower(), "unknown")


def _engine(row: dict) -> str:
    mode = _text(row.get("mode")).lower()
    for engine in _ENGINE_PREFIXES:
        if mode == engine or mode.startswith(engine + "-"):
            return engine
    return "unknown"


def _short_error(prefix: str, exc: Exception) -> str:
    # Errors can contain paths or device identifiers.  They are not identity
    # fields, so redact those before retaining a short diagnostic.
    message = " ".join(str(exc).split())
    message = "".join(ch for ch in message if ord(ch) >= 32 and ord(ch) != 127)
    message = redact(message) or type(exc).__name__
    if len(message) > 180:
        message = message[:177].rstrip() + "..."
    return f"{prefix}: {message}"[:240]


def _base_probe(row: dict) -> DeviceProbe:
    probe = DeviceProbe(
        key=_text(row.get("key")),
        transport=_transport(row),
        engine=_engine(row),
        brand=_text(row.get("brand")),
        # Deliberately raw: callers redact at their output boundary.
        serial=_text(row.get("serial")),
        identity_source="none",
    )
    probe.detail.append(f"Mode: {probe.transport}")

    row_model = _clean_model(row.get("model"))
    usb_model = _clean_model(row.get("usb_product"))
    if row_model:
        # detect-merged's model field comes from the ADB server row.
        probe.model = row_model
        probe.model_known = True
        probe.identity_source = "adb"
        probe.detail.append("Model from device enumeration")
    elif usb_model:
        probe.model = usb_model
        probe.model_known = True
        probe.identity_source = "usb"
        probe.detail.append("Identity from USB descriptor")
    else:
        probe.detail.append("Model not exposed by enumeration")
    return probe


def _enrich_adb(probe: DeviceProbe, row: dict) -> None:
    if probe.transport != "ADB" or _text(row.get("adb_state")).lower() != "device":
        return
    if not probe.serial:
        probe.detail.append("ADB live identity skipped: serial unavailable")
        return
    if _looks_placeholder(probe.serial):
        # Never let a placeholder pin fall back to the first authorized phone.
        probe.detail.append("ADB live identity skipped: placeholder serial")
        return

    try:
        identity = device_info.get_live_identity(pinned_serial=probe.serial)
    except Exception as exc:  # noqa: BLE001 - a probe must not escape into the advisor
        probe.error = _short_error("ADB identity probe failed", exc)
        return
    if not isinstance(identity, dict):
        return

    enriched = False
    raw_model = _text(identity.get("model"))
    live_model = _clean_model(raw_model)
    if live_model:
        probe.model = live_model
        probe.model_known = True
        probe.identity_source = "adb"
        enriched = True
    elif raw_model:
        probe.detail.append("Ignored placeholder model from ADB")

    android = _clean_field(identity.get("android_ver"))
    if android:
        probe.android = android
        enriched = True
    build = _clean_field(identity.get("build"))
    if build:
        probe.build = build
        enriched = True
    brand = _clean_field(identity.get("brand") or identity.get("mfr"))
    if brand:
        probe.brand = brand
        enriched = True

    if enriched:
        probe.detail.append("Identity enriched by ADB getprop")


def _bus_target(row: dict) -> str:
    bus = _text(row.get("bus"))
    address = _text(row.get("address"))
    return f"{bus}:{address}" if bus and address else ""


def _handshake_allowed(probe: DeviceProbe) -> bool:
    """Fail closed: any active job, or an unknown job state, blocks a handshake."""
    try:
        active = jobs.active_jobs()
    except Exception as exc:  # noqa: BLE001 - safety check failure must not escape
        probe.detail.append("Mode handshake skipped: active-operation check failed")
        probe.error = _short_error(
            "Active-operation check failed; the device was not probed", exc
        )
        return False
    if active:
        probe.detail.append("Mode handshake skipped: an operation is running")
        probe.error = "An operation is running; the device was not probed"
        return False
    return True


def _info_key(raw: str) -> str:
    return raw.strip().lower().replace("-", "_").replace(" ", "_")


def _info_model(output) -> str:
    if isinstance(output, dict):
        normalized = {_info_key(str(key)): value for key, value in output.items()}
        for key in _INFO_MODEL_KEYS:
            model = _clean_model(normalized.get(key))
            if model:
                return model
        return ""
    if not isinstance(output, str):
        return ""

    candidates: dict[str, str] = {}
    for line in output.splitlines():
        match = _INFO_LINE_RE.match(line)
        if not match:
            continue
        key = _info_key(match.group(1))
        if key not in _INFO_MODEL_KEYS:
            continue
        value = match.group(2).strip()
        if value.endswith(","):
            value = value[:-1].rstrip()
        if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
            value = value[1:-1]
        model = _clean_model(value)
        if not model:
            continue
        if key in ("model", "model_name"):
            return model
        candidates.setdefault(key, model)
    for key in _INFO_MODEL_KEYS[2:]:
        if candidates.get(key):
            return candidates[key]
    return ""


def _run_mode_info(probe: DeviceProbe, row: dict, timeout: float) -> None:
    if probe.engine == "qualcomm" and probe.transport == "EDL":
        command = bridge.qcom_info
        label = "Qualcomm Sahara"
    elif probe.engine == "spd" and probe.transport == "BSL":
        command = bridge.spd_info
        label = "UNISOC BSL"
    else:
        # No other mode has a safe structured model read in this Python API.
        # In particular, Odin requires PIT context and MTK info is a GUI flow;
        # neither may be approximated by running a flow from this probe.
        probe.model = ""
        probe.model_known = False
        probe.identity_source = "none"
        probe.detail.append("This mode does not expose the model automatically")
        return

    if not _handshake_allowed(probe):
        return
    target = _bus_target(row)
    if not target:
        probe.error = "Mode info skipped: USB bus/address is unavailable"
        return

    try:
        output = command(target, timeout=timeout)
    except Exception as exc:  # noqa: BLE001 - hardware/bridge errors stay in the result
        probe.error = _short_error(f"{label} info failed", exc)
        return

    model = _info_model(output)
    if model:
        probe.model = model
        probe.model_known = True
        probe.identity_source = "mode-info"
        probe.detail.append(f"Model from {label} info")
    else:
        probe.detail.append(f"{label} reported no product name")


def probe_devices(pinned_key: str | None = None, timeout: float = 20.0) -> list[DeviceProbe]:
    """Probe the connected devices (read-only). Returns [] when none are connected."""
    try:
        rows = bridge.list_merged(timeout=timeout)
    except Exception:  # noqa: BLE001 - enumeration failure means no probe data
        return []
    if not isinstance(rows, list):
        return []

    probes: list[DeviceProbe] = []
    for row in rows:
        if not isinstance(row, dict):
            continue
        key = _text(row.get("key"))
        if pinned_key is not None and key != pinned_key:
            continue
        try:
            probe = _base_probe(row)
            _enrich_adb(probe, row)
            if probe.transport in _BOOTLOADER_TRANSPORTS:
                _run_mode_info(probe, row, timeout)
            probes.append(probe)
        except Exception as exc:  # noqa: BLE001 - one malformed row must not abort the scan
            probes.append(DeviceProbe(
                key=key,
                serial=_text(row.get("serial")),
                identity_source="none",
                detail=["Mode: unknown"],
                error=_short_error("Device probe failed", exc),
            ))
    return probes
