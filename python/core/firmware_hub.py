# SPDX-License-Identifier: MIT
"""
Firmware Hub core wrapper (Samsung official firmware downloader) via Rust bridge.
Provides programmatic check-update, download, and auto-decryption for Samsung firmware.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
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
