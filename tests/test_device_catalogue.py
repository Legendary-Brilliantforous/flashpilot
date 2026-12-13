"""Device catalogue consistency.

`operations/device_research/device_catalogue.json` is the research corpus;
`python/gui/supported_devices.json` is what the Devices browser renders. They
drift silently when a catalogue batch is imported by hand, so this pins the
contract for the SPD (Unisoc) rows: every catalogue device must resolve to a
supported model, and every supported model must carry a valid engine/vid/status.
"""
import json
import os
import re
from collections import Counter, defaultdict

import pytest

ROOT = os.path.join(os.path.dirname(__file__), "..")
SUPPORTED = os.path.join(ROOT, "python", "gui", "supported_devices.json")
CATALOGUE = os.path.join(ROOT, "operations", "device_research", "device_catalogue.json")

# Catalogue brand names that map onto a supported brand key.
BRAND_ALIASES = {
    "samsung": "samsung", "apple": "apple", "tecno": "tecno",
    "infinix": "infinix", "itel": "itel", "xiaomi": "xiaomi", "oppo": "oppo",
    "realme": "realme", "oneplus": "oneplus", "vivo": "vivo",
    "huawei": "huawei", "honor": "huawei", "motorola": "motorola",
    "nokia": "nokia", "tcl": "tcl_zte", "alcatel": "tcl_zte",
    "zte": "tcl_zte", "asus": "asus_sharp", "sharp": "asus_sharp",
    "blu": "blu", "lava": "lava", "lenovo": "lenovo", "meizu": "meizu",
    "wiko": "wiko", "rockchip": "rockchip", "symphony": "symphony",
    "ulefone": "others", "blackview": "others", "t mobile": "others",
    "t-mobile": "others",
    "allview": "allview", "coolpad": "coolpad", "micromax": "micromax",
    "vsmart": "vsmart", "yezz": "yezz", "amazon": "amazon",
    "archos": "archos",
}

# Catalogue brands deliberately kept out of the database: LG left the phone
# business; HTC is legacy hardware FlashPilot does not service.
EXCLUDED_BRANDS = {"lg", "htc"}

VALID_ENGINES = {"odin", "mtk", "qcom", "spd", "rockchip", "apple", "motorola"}
VALID_STATUS = {"researched", "planned"}


def _norm(text):
    text = text.lower()
    text = re.sub(r"\(.*?\)", " ", text)
    text = re.sub(r"[^a-z0-9]+", " ", text)
    return " ".join(text.split())


def _compact(text):
    return re.sub(r"[^a-z0-9]", "", text.lower())


def _strip_brand(model, brand):
    name, prefix = _norm(model), _norm(brand)
    return name[len(prefix) + 1:] if name.startswith(prefix + " ") else name


@pytest.fixture(scope="module")
def supported():
    with open(SUPPORTED, encoding="utf-8") as f:
        return json.load(f)


@pytest.fixture(scope="module")
def catalogue():
    with open(CATALOGUE, encoding="utf-8") as f:
        return json.load(f)


def _names_by_brand(supported):
    names = defaultdict(set)
    for brand in supported["brands"]:
        for model in brand["models"]:
            names[brand["key"]].update(
                {_norm(model["model"]), _strip_brand(model["model"], brand["label"])}
            )
            if model.get("codes"):
                names[brand["key"]].add(_norm(model["codes"]))
    return names


def _is_covered(brand_label, model, names):
    key = BRAND_ALIASES.get(brand_label.lower())
    if key is None:
        return False
    known = names.get(key, set())
    if _strip_brand(model, brand_label) in known or _norm(model) in known:
        return True
    # Catalogue names sometimes carry the full code ("SM-A035F", "RMX3261")
    # where the supported entry stores the short code ("A035F").
    compact_model = _compact(model)
    return any(
        len(_compact(name)) >= 4 and _compact(name) in compact_model
        for name in known
    )


def test_every_catalogue_brand_is_mapped_or_excluded(catalogue):
    """A brand missing from the alias table silently drops out of every
    coverage count (Honor, Ulefone, Blackview and T-Mobile all did), so every
    catalogue brand must be either mapped or explicitly excluded."""
    unmapped = [
        brand
        for brand in sorted({r["brand"] for r in catalogue}, key=str.lower)
        if brand.lower() not in BRAND_ALIASES
        and brand.lower() not in EXCLUDED_BRANDS
    ]
    assert not unmapped, f"catalogue brands with no alias or exclusion: {unmapped}"


def test_every_spd_catalogue_row_is_supported(supported, catalogue):
    names = _names_by_brand(supported)
    spd = [r for r in catalogue if r["engine"] == "spd"]
    missing = [
        (r["brand"], r["model"])
        for r in spd
        if not _is_covered(r["brand"], r["model"], names)
    ]
    assert not missing, (
        f"{len(missing)} SPD catalogue row(s) have no supported-devices entry: "
        f"{missing[:10]}"
    )


def test_supported_models_have_valid_identity(supported):
    problems = []
    seen = set()
    for brand in supported["brands"]:
        assert brand.get("key") and brand.get("label"), brand
        for model in brand["models"]:
            tag = f"{brand['key']}/{model.get('model')}"
            if not model.get("model"):
                problems.append(f"{brand['key']}: empty model name")
                continue
            key = (brand["key"], model["model"])
            if key in seen:
                problems.append(f"{tag}: duplicate model")
            seen.add(key)
            if model.get("engine") not in VALID_ENGINES:
                problems.append(f"{tag}: bad engine {model.get('engine')!r}")
            if model.get("status") not in VALID_STATUS:
                problems.append(f"{tag}: bad status {model.get('status')!r}")
            if not str(model.get("vid") or "").strip():
                problems.append(f"{tag}: empty vid")
    assert not problems, problems[:10]


def test_spd_models_declare_at_least_one_action(supported):
    """SPD rows are rendered as actionable cards; an empty action list makes a
    model look supported but do nothing (the catalogue import got this wrong
    once), so pin it for the Unisoc surface."""
    empty = [
        f"{brand['key']}/{model['model']}"
        for brand in supported["brands"]
        for model in brand["models"]
        if model.get("engine") == "spd" and not model.get("actions")
    ]
    assert not empty, empty[:10]


def test_spd_models_use_the_unisoc_vid(supported):
    bad = Counter()
    for brand in supported["brands"]:
        for model in brand["models"]:
            if model.get("engine") == "spd":
                vids = str(model.get("vid", "")).split("|")
                if "1782" not in vids:
                    bad[f"{brand['key']}/{model['model']}"] += 1
    assert not bad, dict(bad)
