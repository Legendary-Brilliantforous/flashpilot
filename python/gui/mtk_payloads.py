"""MTK BROM payload catalog for the GUI payload picker.

The Rust bridge owns the bundled per-SoC payload inventory (`mtk-payload-list`
returns `file`/`chip`/`hwcode`/`available`/`path` rows from the exploit chip
table — never the internal generic stage blobs). This module enriches those
rows with the device models whose chip the payload targets, so the MTK page
can show compatibility BEFORE anything is sent to the phone.

Model data comes from `supported_devices.json` (brand → models → chip text).
Matching is token-based and deliberately conservative: a payload only claims
the models whose chip text shares an explicit chip token (`MT6768`,
`Helio G85`, `Dimensity 700`, …). Unknown or missing chip text matches
nothing — compatibility is never silently asserted.
"""

import json
import os
import re

# MediaTek hw code -> SoC / marketing name (mirrors python/core/mtk.py).
from ..core.mtk import CHIP_NAMES

_DEVICES_JSON = os.path.join(os.path.dirname(__file__), "supported_devices.json")

# Chip token shapes that device and payload chip texts share.
_MT_TOKEN = re.compile(r"\bMT\d{4}[A-Z0-9]*", re.IGNORECASE)
# Series lists after a marketing keyword, matched against lowercased text.
# Helio series are letter+digits ("G80 / G85"); Dimensity series are pure
# digits ("700 / 810", "6100+").
_SERIES_PATTERNS = {
    "helio": re.compile(
        r"[a-z]\d{1,3}[a-z0-9+]*(?:\s*[/,|]\s*[a-z]\d{1,3}[a-z0-9+]*)*"),
    "dimensity": re.compile(
        r"\d{3,4}\+?(?:\s*[/,|]\s*\d{3,4}\+?)*"),
}


def chip_tokens(chip_text):
    """Explicit chip tokens named by a chip string, lowercased.

    Extracts `MTxxxx[..]` part numbers, `helio <series>` marketing names and
    `dimensity <series>` marketing names. Returns an empty set when the text
    is missing or names nothing recognisable — callers must treat that as
    "unknown", never as a wildcard match.
    """
    if not chip_text:
        return set()
    text = str(chip_text)
    tokens = set(t.lower() for t in _MT_TOKEN.findall(text))
    low = text.lower()
    for keyword, series in _SERIES_PATTERNS.items():
        for m in re.finditer(rf"\b{keyword}\b", low):
            seq = series.match(low[m.end():].lstrip())
            if seq:
                for part in re.findall(r"[a-z0-9+]+", seq.group(0)):
                    tokens.add(f"{keyword} {part}")
    return tokens


def _load_device_models():
    """[(brand_label, model, chip_text)] rows from supported_devices.json.

    Defensive: a missing/corrupt file yields [] — the catalog still lists
    payloads, just without compatibility models.
    """
    try:
        with open(_DEVICES_JSON, "r", encoding="utf-8") as fh:
            data = json.load(fh)
    except Exception:
        return []
    brands = data.get("brands") if isinstance(data, dict) else None
    if not isinstance(brands, list):
        return []
    rows = []
    for brand in brands:
        if not isinstance(brand, dict):
            continue
        label = str(brand.get("label") or brand.get("key") or "").strip()
        models = brand.get("models")
        if not isinstance(models, list):
            continue
        for model in models:
            if not isinstance(model, dict):
                continue
            name = str(model.get("model") or "").strip()
            chip = str(model.get("chip") or "").strip()
            if name and chip:
                rows.append((label, name, chip))
    return rows


def payload_models(chip_text):
    """Device models compatible with a payload chip string.

    A model matches when its chip text shares at least one explicit chip
    token with the payload chip. Unknown/empty chip text returns [] —
    never a silent "compatible with everything".
    """
    want = chip_tokens(chip_text)
    if not want:
        return []
    matched = []
    for brand, model, chip in _load_device_models():
        if chip_tokens(chip) & want:
            # Model names often already carry the brand ("Samsung Galaxy
            # A22") — only prepend the brand label when it is missing.
            if brand and not model.lower().startswith(brand.lower()):
                matched.append(f"{brand} {model}")
            else:
                matched.append(model)
    return matched


def _chip_display(hwcode, chip_text):
    """Human chip label for a payload row (marketing name when known)."""
    name = CHIP_NAMES.get(hwcode)
    if name:
        # Drop the " - used in ..." tail: the models label carries that.
        return re.split(r"\s+-\s+", name, maxsplit=1)[0].strip()
    return (chip_text or "").strip() or f"hw code 0x{hwcode:04X}"


def payload_catalog():
    """Bridge payload rows enriched with compatible `models` and a display
    `chip_label`. Defensive against a missing bridge or malformed rows."""
    try:
        from ..core import bridge

        rows = bridge.mtk_payload_list() or []
    except Exception:
        rows = []
    catalog = []
    for row in rows:
        if not isinstance(row, dict):
            continue
        try:
            hwcode = int(row.get("hwcode"))
        except (TypeError, ValueError):
            hwcode = None
        chip_text = str(row.get("chip") or "").strip()
        models = payload_models(chip_text)
        entry = dict(row)
        entry["hwcode"] = hwcode
        entry["chip_label"] = (
            _chip_display(hwcode, chip_text) if hwcode is not None else chip_text
        )
        entry["models"] = models
        catalog.append(entry)
    return catalog


def payload_combo_label(entry):
    """`file — chip — N model(s)` label for the picker combo."""
    models = entry.get("models") or []
    chip = entry.get("chip_label") or entry.get("chip") or "?"
    return "{file} — {chip} — {n} model(s)".format(
        file=entry.get("file") or "?", chip=chip, n=len(models))
