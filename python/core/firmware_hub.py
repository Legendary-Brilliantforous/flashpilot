# SPDX-License-Identifier: MIT
"""
Firmware Hub core wrapper (official firmware downloaders) via Rust bridge.

Two layers live here:

* the original Samsung FUS functions (``check_latest_version``,
  ``get_firmware_details``, ``download_and_decrypt_firmware``) — unchanged;
* the brand-aware wrappers (``fw_check`` / ``fw_details`` / ``fw_download``)
  that dispatch to the generic Rust ``firmware-hub-check|details|download
  <brand> [args...]`` commands for the other providers (Transsion, Oplus,
  Xiaomi, Motorola, Apple). Samsung keeps delegating to the FUS functions so
  its behaviour never depends on the generic commands.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import threading
from types import SimpleNamespace

from . import bridge


class FusError(RuntimeError):
    """Base error for FUS firmware operations."""


class FusCancelled(FusError):
    """Raised when a cooperative cancel was requested mid-operation."""

    code = "CANCELLED"


class FusDiskSpaceError(FusError):
    """Raised when the output directory lacks room for the firmware."""


def normalize_version(ver: str) -> str:
    """Normalize a Samsung version code to the four-part form."""
    ver = (ver or "").strip()
    parts = [p for p in ver.split("/") if p]
    if len(parts) == 3:
        parts.append(parts[0])
    if len(parts) >= 3 and not parts[2]:
        parts[2] = parts[0]
    return "/".join(parts) if parts else ver


def check_latest_version(model: str, region: str, cancel_event=None) -> str:
    """Check the latest available firmware version for a model and region."""
    model = (model or "").strip().upper()
    region = (region or "").strip().upper()
    try:
        out = bridge._run(["firmware-hub-history", model, region])
        data = json.loads(out)
        latest = data.get("latest", "")
        if not latest:
            raise FusError(f"No firmware version listed for {model} ({region}).")
        return normalize_version(latest)
    except Exception as e:
        if isinstance(e, FusError):
            raise
        raise FusError(f"Firmware version lookup for {model} ({region}) failed: {e}") from e


def list_all_versions(model: str, region: str, cancel_event=None) -> list:
    """List all available firmware versions for a model and region."""
    model = (model or "").strip().upper()
    region = (region or "").strip().upper()
    try:
        out = bridge._run(["firmware-hub-history", model, region])
        data = json.loads(out)
        latest = data.get("latest", "")
        previous = data.get("previous", [])
        beta = data.get("beta", [])
        versions = []
        if latest:
            versions.append({"version": latest, "size": 0, "rcount": 1})
        for v in previous:
            versions.append({"version": v, "size": 0, "rcount": 0})
        for v in beta:
            versions.append({"version": v, "size": 0, "rcount": 0})
        return versions
    except Exception as e:
        if isinstance(e, FusError):
            raise
        raise FusError(f"Failed to list firmware versions for {model} ({region}): {e}") from e


def get_firmware_details(model: str, region: str, version: str | None = None) -> dict:
    """SamFW-style firmware record for a model+region."""
    model = (model or "").strip().upper()
    region = (region or "").strip().upper()
    ver = normalize_version(version) if version and version.strip() else check_latest_version(model, region)
    latest = None
    try:
        latest = check_latest_version(model, region)
    except Exception:
        pass

    filename = None
    size = None
    try:
        out = bridge._run(["firmware-hub-info", model, region, ver])
        info = json.loads(out)
        filename = info.get("filename")
        size = info.get("size_bytes")
    except Exception:
        pass

    parts = ver.split("/")
    pda = parts[0] if len(parts) > 0 else ver
    csc = parts[1] if len(parts) > 1 else ""
    cp = parts[2] if len(parts) > 2 else ""

    return {
        "model": model,
        "region": region,
        "version": ver,
        "pda": pda,
        "csc": csc,
        "cp": cp,
        "size_bytes": size,
        "filename": filename,
        "is_latest": bool(latest and ver == latest),
    }


def verify_tar_md5(path: str):
    """Verify the trailing MD5 digest of a Samsung ``.tar.md5`` file."""
    try:
        size = os.path.getsize(path)
    except OSError:
        return (None, None)
    if size <= 32:
        return (None, None)
    with open(path, "rb") as fh:
        tail_len = min(80, size)
        fh.seek(size - tail_len)
        tail = fh.read(tail_len)
        match = re.search(rb"([0-9a-fA-F]{32})\s*$", tail)
        if not match:
            return (None, None)
        hash_end = size - tail_len + match.start(1)
        if hash_end <= 0:
            return (None, None)
        digest = hashlib.md5()
        fh.seek(0)
        remaining = hash_end
        while remaining > 0:
            block = fh.read(min(1024 * 1024, remaining))
            if not block:
                break
            digest.update(block)
            remaining -= len(block)
    embedded = match.group(1).decode("ascii").lower()
    return (digest.hexdigest() == embedded, embedded)


def compute_checksums(path: str) -> dict:
    """Compute MD5/SHA-256 for an existing file, verifying embedded MD5."""
    md5 = hashlib.md5()
    sha256 = hashlib.sha256()
    with open(path, "rb") as fh:
        while True:
            block = fh.read(1024 * 1024)
            if not block:
                break
            md5.update(block)
            sha256.update(block)
    computed_md5 = md5.hexdigest()
    info = {
        "md5": computed_md5,
        "md5_file": computed_md5,
        "sha256": sha256.hexdigest(),
        "md5_verified": False,
        "size_bytes": os.path.getsize(path),
    }
    if path.lower().endswith(".tar.md5"):
        ok, embedded = verify_tar_md5(path)
        if embedded:
            info["md5_embedded"] = embedded
            info["md5"] = embedded
        if ok is not None:
            info["md5_verified"] = bool(ok)
    return info


def download_and_decrypt_firmware(
    model: str,
    region: str,
    fw_ver: str,
    out_dir: str,
    progress_callback=None,
    log_callback=None,
    cancel_event=None,
    decrypt_progress_callback=None,
    verify: bool = True,
    meta_out: dict | None = None,
) -> str:
    """Download and automatically decrypt firmware via Rust bridge."""
    model = (model or "").strip().upper()
    region = (region or "").strip().upper()
    fw_ver = (fw_ver or "").strip()
    out_dir = os.path.expanduser((out_dir or "").strip())
    if not fw_ver:
        raise FusError("Firmware version is required.")
    if not out_dir:
        raise FusError("Output directory is required.")

    if log_callback:
        log_callback(f"Starting firmware download for {model} ({region}) v{fw_ver}...")

    old_hook = bridge._log_hook
    def log_intercept(line):
        if log_callback:
            log_callback(line)
        if line.startswith("[progress]"):
            try:
                val = int(line.split("]", 1)[1].strip())
                if progress_callback:
                    progress_callback(val, val)
                if decrypt_progress_callback:
                    decrypt_progress_callback(val, val)
            except Exception:
                pass

    bridge.set_log_hook(log_intercept)
    try:
        out = bridge._run(["firmware-hub-download", model, region, fw_ver, out_dir])
        dec_file = out.strip()
        if not dec_file or not os.path.exists(dec_file):
            raise FusError(f"Download completed but output file not found at {dec_file}")

        checksums = compute_checksums(dec_file)
        if meta_out is not None:
            meta_out.update({
                "path": dec_file,
                "filename": dec_file,
                **checksums,
            })
        return dec_file
    except bridge.BridgeCancelled as e:
        raise FusCancelled("Cancelled by user") from e
    except Exception as e:
        if isinstance(e, FusCancelled) or "cancelled" in str(e).lower():
            raise FusCancelled("Cancelled by user") from e
        raise FusError(f"Download/decryption failed: {e}") from e
    finally:
        bridge.set_log_hook(old_hook)


# ---------------------------------------------------------------------------
# Brand-aware Firmware Hub (multi-provider layer)
# ---------------------------------------------------------------------------
# Generic Rust bridge contract (see operations/device_research/firmware_sources.md):
#   firmware-hub-check    <brand> [args...] -> provider JSON on stdout
#   firmware-hub-details  <brand> [args...] -> richer provider JSON
#   firmware-hub-download <brand> <out_path> [args...] -> file download with
#       `PROGRESS done/total` progress lines on stderr and per-provider
#       strong/weak verification.
# Samsung is NOT routed through these: fw_*("samsung", ...) delegates to the
# FUS functions above, which speak to the dedicated firmware-hub-history/info/
# download commands.

# Provider brand keys accepted by the bridge commands.
PROVIDER_BRANDS = ("samsung", "transsion", "oplus", "xiaomi", "motorola", "apple")

# GUI/display brand -> provider brand. Transsion covers Tecno/Infinix/itel,
# Oplus covers Oppo/Realme/OnePlus, Xiaomi covers Redmi/Poco.
BRAND_ALIASES = {
    "tecno": "transsion",
    "infinix": "transsion",
    "itel": "transsion",
    "oppo": "oplus",
    "realme": "oplus",
    "oneplus": "oplus",
    "redmi": "xiaomi",
    "poco": "xiaomi",
}

# Keyword argument -> CLI flag per brand. Flags are emitted in this order;
# empty/None values are skipped so optional fields just disappear.
_BRAND_FLAGS = {
    "transsion": (
        ("oem", "--oem"),
        ("product_base", "--product-base"),
        ("model", "--model"),
        ("android", "--android"),
        ("region", "--region"),
        ("incremental", "--incremental"),
    ),
    "oplus": (
        ("model", "--model"),
        ("ota_version", "--ota-version"),
        ("rui", "--rui"),
        ("region", "--region"),
        ("url", "--url"),
    ),
    "xiaomi": (
        ("codename", "--codename"),
        ("region", "--region"),
        ("kind", "--kind"),
        ("branch", "--branch"),
        ("phone_id", "--phone-id"),
        ("phone_name", "--phone-name"),
    ),
    "motorola": (
        ("model", "--model"),
        ("imei", "--imei"),
        ("serial", "--serial"),
        ("carrier", "--carrier"),
    ),
    "apple": (
        ("identifier", "--identifier"),
        ("version", "--version"),
        ("build", "--build"),
    ),
}

# Valueless (boolean) flags per brand.
_BRAND_BOOL_FLAGS = {
    "apple": (
        ("signed_only", "--signed-only"),
        ("unsigned_only", "--unsigned-only"),
    ),
}

# Bridge timeouts: provider lookups are multi-round-trip HTTPS (Motorola adds
# RSA key exchange, Apple's device list is large); downloads are multi-GB.
DEFAULT_CHECK_TIMEOUT = 60
DEFAULT_DETAILS_TIMEOUT = 90
DEFAULT_DOWNLOAD_TIMEOUT = 3600

_PROGRESS_RE = re.compile(r"^PROGRESS\s+(\d+)\s*/\s*(\d+)\s*$")


def parse_progress_line(line):
    """Parse a bridge ``PROGRESS done/total`` stderr line.

    Returns ``(done, total)`` ints, or ``None`` when the line is not a
    progress report (log chatter, checksum notes, ...)."""
    match = _PROGRESS_RE.match(str(line or "").strip())
    if not match:
        return None
    try:
        return int(match.group(1)), int(match.group(2))
    except ValueError:  # pragma: no cover - regex guarantees digits
        return None


def provider_brand(brand: str) -> str:
    """Map a display brand (or alias) to its provider key.

    Raises :class:`FusError` for brands the bridge does not implement."""
    key = BRAND_ALIASES.get((brand or "").strip().lower(),
                            (brand or "").strip().lower())
    if key not in PROVIDER_BRANDS:
        raise FusError(f"Unsupported firmware brand: {brand!r}")
    return key


def brand_args(brand: str, **kw) -> list:
    """Build the ``[args...]`` part of a generic ``firmware-hub-*`` command.

    Pure: no bridge/network I/O. Unknown keyword arguments are ignored so
    callers can pass one shared field bag to check/details/download."""
    key = provider_brand(brand)
    args: list = []
    for name, flag in _BRAND_FLAGS.get(key, ()):
        val = kw.get(name)
        if val is None:
            continue
        if isinstance(val, str):
            val = val.strip()
            if not val:
                continue
        args += [flag, str(val)]
    for name, flag in _BRAND_BOOL_FLAGS.get(key, ()):
        if kw.get(name):
            args.append(flag)
    return args


# ---- Motorola LMSA session token (OS keyring, never logged) ---------------
# Pattern mirrors python/core/ai/keys.py: keyring-only storage, graceful
# "unavailable" instead of a plaintext fallback, and no masking here because
# the token is only ever written into the bridge process env.
MOTO_TOKEN_SERVICE = "flashpilot-firmware"
MOTO_TOKEN_ACCOUNT = "motorola-lmsa"


def _keyring_module():
    try:
        import keyring  # type: ignore
    except Exception:  # noqa: BLE001 - any import failure means "unavailable"
        return None
    return keyring


def moto_token_available() -> tuple:
    """Return ``(usable, reason)`` for the keyring backend (AI-keys pattern)."""
    kr = _keyring_module()
    if kr is None:
        return False, "the Python 'keyring' package is not installed"
    try:
        backend = kr.get_keyring()
    except Exception:  # noqa: BLE001
        return False, "the OS keyring did not return a backend"
    name = f"{type(backend).__module__}.{type(backend).__name__}".lower()
    if "fail" in name or "null" in name:
        return False, "no Secret Service backend is running"
    return True, type(backend).__name__


def get_moto_token() -> str | None:
    """The stored Lenovo/Motorola LMSA token, or ``None``."""
    kr = _keyring_module()
    if kr is None:
        return None
    try:
        value = kr.get_password(MOTO_TOKEN_SERVICE, MOTO_TOKEN_ACCOUNT)
    except Exception:  # noqa: BLE001 - never leak keyring errors to the caller
        return None
    return (value or "").strip() or None


def store_moto_token(token: str) -> None:
    """Persist the Motorola LMSA token in the OS keyring.

    Raises :class:`FusError` when no usable keyring exists (no silent
    plaintext fallback — same policy as the AI provider keys)."""
    token = (token or "").strip()
    if not token:
        raise FusError("An empty Motorola token cannot be stored.")
    usable, reason = moto_token_available()
    if not usable:
        raise FusError(f"Storing the Motorola token needs a system keyring: {reason}")
    kr = _keyring_module()
    try:
        kr.set_password(MOTO_TOKEN_SERVICE, MOTO_TOKEN_ACCOUNT, token)
    except Exception as e:  # noqa: BLE001
        raise FusError(f"Could not store the Motorola token: {e}") from e


def remove_moto_token() -> None:
    """Drop the stored Motorola token, ignoring "not found" / no keyring."""
    kr = _keyring_module()
    if kr is None:
        return
    try:
        kr.delete_password(MOTO_TOKEN_SERVICE, MOTO_TOKEN_ACCOUNT)
    except Exception:  # noqa: BLE001
        pass


def _bridge_env_for(brand: str):
    """Process env for a bridge call: exports the stored Motorola token as
    ``FLASHPILOT_MOTO_TOKEN`` (contract: the bridge reads it from env; it is
    never logged or passed on argv)."""
    if provider_brand(brand) != "motorola":
        return None
    env = dict(os.environ)
    token = get_moto_token()
    if token:
        env["FLASHPILOT_MOTO_TOKEN"] = token
    else:
        env.pop("FLASHPILOT_MOTO_TOKEN", None)
    return env


def _fw_run(args, timeout, brand):
    """One bridge call for the generic providers (JSON object expected)."""
    try:
        out = bridge._run(args, timeout=timeout, env=_bridge_env_for(brand))
        return json.loads(out)
    except bridge.BridgeCancelled as e:
        raise FusCancelled("Cancelled by user") from e
    except json.JSONDecodeError as e:
        raise FusError(f"Firmware Hub returned malformed data: {e}") from e


def fw_check(brand: str, timeout: int = DEFAULT_CHECK_TIMEOUT, **kw) -> dict:
    """Provider availability/version check for any supported brand.

    Returns the provider JSON object (``{"brand", "model", "region",
    "version", "build", "size_bytes", "filename", "url", "signed",
    "checksums", "extra"}``). Samsung delegates to
    :func:`check_latest_version` so its path never depends on the generic
    commands."""
    key = provider_brand(brand)
    if key == "samsung":
        model = (kw.get("model") or "").strip()
        region = (kw.get("region") or "").strip()
        version = check_latest_version(model, region)
        return {
            "brand": "samsung", "model": model.upper(), "region": region.upper(),
            "version": version, "build": None, "size_bytes": None,
            "filename": None, "url": None, "signed": None,
            "checksums": {}, "extra": {},
        }
    return _fw_run(["firmware-hub-check", key, *brand_args(brand, **kw)],
                   timeout, brand)


def fw_details(brand: str, timeout: int = DEFAULT_DETAILS_TIMEOUT, **kw) -> dict:
    """Richer provider record (direct URL, checksums, signing state).

    Samsung delegates to :func:`get_firmware_details` (SamFW-style record
    with pda/csc/cp); other brands return the bridge JSON verbatim."""
    key = provider_brand(brand)
    if key == "samsung":
        details = get_firmware_details(
            kw.get("model") or "",
            kw.get("region") or "",
            version=kw.get("version"),
        )
        details.setdefault("brand", "samsung")
        details.setdefault("checksums", {})
        details.setdefault("extra", {})
        details.setdefault("url", None)
        details.setdefault("signed", None)
        return details
    return _fw_run(["firmware-hub-details", key, *brand_args(brand, **kw)],
                   timeout, brand)


def fw_download(
    brand: str,
    out_path: str,
    *,
    progress_cb=None,
    log_callback=None,
    cancel_event=None,
    device_key=None,
    meta_out: dict | None = None,
    timeout: int = DEFAULT_DOWNLOAD_TIMEOUT,
    **kw,
) -> str:
    """Download the provider package to *out_path* (a file path for the
    generic brands; for Samsung, the output *directory* — the legacy FUS
    behaviour).

    ``PROGRESS done/total`` stderr lines are parsed and forwarded to
    ``progress_cb(done, total)``. Cancellation goes through the shared
    cancel registry: the bridge call runs inside the *device_key* scope
    (the GUI's Stop trips exactly that scope, like every flow), and a
    caller-supplied ``cancel_event`` callable is mirrored into the same
    scope from the stderr hook — never broadcast, so other devices keep
    running. On success the file's checksums are computed and merged into
    ``meta_out``."""
    key = provider_brand(brand)
    if key == "samsung":
        return download_and_decrypt_firmware(
            kw.get("model") or "",
            kw.get("region") or "",
            kw.get("version") or "",
            out_path,
            progress_callback=progress_cb,
            log_callback=log_callback,
            cancel_event=cancel_event,
            decrypt_progress_callback=kw.get("decrypt_progress_callback"),
            meta_out=meta_out,
        )

    if cancel_event is not None:
        try:
            if cancel_event():
                raise FusCancelled("Cancelled by user")
        except FusCancelled:
            raise
        except Exception:  # noqa: BLE001 - a broken callback must not abort the download
            pass

    if log_callback:
        log_callback(f"Starting {key} firmware download...")

    scope = device_key if device_key else "firmware_hub:download"
    stop_seen = threading.Event()

    def log_intercept(line):
        if log_callback:
            log_callback(line)
        if (cancel_event is not None and not stop_seen.is_set()):
            tripped = False
            try:
                tripped = bool(cancel_event())
            except Exception:  # noqa: BLE001
                tripped = False
            if tripped:
                stop_seen.set()
                # Mirror into the device scope (never a broadcast): the
                # bridge poll loop TERMs the subprocess gracefully, same
                # path as the GUI Stop button.
                bridge.request_cancel(key=scope)
        progress = parse_progress_line(line)
        if progress and progress_cb:
            try:
                progress_cb(progress[0], progress[1])
            except Exception:  # noqa: BLE001
                pass

    from . import devices as _devices

    old_hook = bridge._log_hook
    bridge.set_log_hook(log_intercept)
    try:
        with _devices.device_scope(scope):
            out = bridge._run(
                ["firmware-hub-download", key, out_path, *brand_args(brand, **kw)],
                timeout=timeout, env=_bridge_env_for(brand),
            )
        dec_file = out.strip()
        if not dec_file or not os.path.exists(dec_file):
            raise FusError(f"Download completed but output file not found at {dec_file}")
        if meta_out is not None:
            meta_out.update({
                "path": dec_file,
                "filename": os.path.basename(dec_file),
                **compute_checksums(dec_file),
            })
        return dec_file
    except bridge.BridgeCancelled as e:
        raise FusCancelled("Cancelled by user") from e
    except Exception as e:
        if isinstance(e, FusCancelled) or "cancelled" in str(e).lower():
            raise FusCancelled("Cancelled by user") from e
        raise FusError(f"Download failed: {e}") from e
    finally:
        bridge.set_log_hook(old_hook)
