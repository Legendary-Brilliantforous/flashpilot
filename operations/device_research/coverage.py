#!/usr/bin/env python3
"""Recompute the catalogue-coverage numbers in `device_coverage.md`.

Reads `device_catalogue.json` (research corpus) and
`python/gui/supported_devices.json` (shipped database), applies the matcher
described in §7.1 of the coverage document, and prints the totals, per-brand
table and database engine split.

Run from anywhere:

    .venv/bin/python operations/device_research/coverage.py

The matcher is deliberately heuristic: model-code intersection first, then an
exact normalized name, then token-prefix absorption (one database entry can
cover several SKU variants). It does not touch the network or any device.
"""
import json
import re
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CATALOGUE = ROOT / "operations" / "device_research" / "device_catalogue.json"
SUPPORTED = ROOT / "python" / "gui" / "supported_devices.json"

# Catalogue brand -> database bucket. Keep in sync with
# tests/test_device_catalogue.py (that test fails when a brand is missing here).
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
    "t-mobile": "others", "allview": "allview", "coolpad": "coolpad",
    "micromax": "micromax", "vsmart": "vsmart", "yezz": "yezz",
    "amazon": "amazon", "archos": "archos",
}
EXCLUDED_BRANDS = {"lg", "htc"}

# Words that carry no model identity: brand names and marketing prefixes.
BRAND_WORDS = {
    "samsung", "galaxy", "apple", "iphone", "tecno", "infinix", "itel", "xiaomi",
    "redmi", "poco", "pocophone", "oppo", "realme", "narzo", "oneplus", "vivo",
    "iqoo", "huawei", "honor", "motorola", "moto", "nokia", "tcl", "alcatel",
    "zte", "asus", "sharp", "blu", "lava", "lenovo", "meizu", "wiko", "ulefone",
    "blackview", "symphony", "allview", "coolpad", "micromax", "vsmart", "yezz",
    "amazon", "archos", "t", "mobile",
}
NOISE = {"dual", "sim", "5g"}


def normalize(text):
    text = re.sub(r"\(.*?\)", " ", text.lower())
    return re.sub(r"[^a-z0-9]+", " ", text).split()


def compact(text):
    return re.sub(r"[^a-z0-9]", "", text.lower())


def codes(text):
    return [
        compact(part)
        for group in re.findall(r"\(([^)]*)\)", text)
        for part in group.split(",")
        if compact(part)
    ]


def tokens(text, brand=None):
    words = normalize(text)
    prefix = normalize(brand) if brand else []
    if prefix and words[: len(prefix)] == prefix:
        words = words[len(prefix):]
    return [w for w in words if w not in BRAND_WORDS and w not in NOISE]


def token_prefix(a, b):
    if not a or not b:
        return False
    short, long = (a, b) if len(a) <= len(b) else (b, a)
    if long[: len(short)] != short:
        return False
    return not any(re.fullmatch(r"\d+", w) for w in long[len(short):])


def main():
    catalogue = json.loads(CATALOGUE.read_text(encoding="utf-8"))
    database = json.loads(SUPPORTED.read_text(encoding="utf-8"))

    index = {}
    for brand in database["brands"]:
        record = index.setdefault(brand["key"], {"codes": set(), "names": []})
        for model in brand["models"]:
            record["codes"].update(codes(model["model"]))
            if model.get("codes"):
                record["codes"].update(
                    compact(code) for code in model["codes"].split(",") if compact(code)
                )
            record["names"].append(tokens(model["model"]))

    per_brand = {}
    missing_engines = Counter()
    for row in catalogue:
        stats = per_brand.setdefault(
            row["brand"],
            {"rows": 0, "mtk": 0, "qcom": 0, "spd": 0, "odin": 0,
             "unknown": 0, "in_db": 0},
        )
        stats["rows"] += 1
        stats[row["engine"] if row["engine"] in stats else "unknown"] += 1

        key = BRAND_ALIASES.get(row["brand"].lower())
        record = index.get(key) if key else None
        hit = False
        if record:
            if set(codes(row["model"])) & record["codes"]:
                hit = True
            else:
                name = tokens(row["model"], row["brand"])
                hit = any(
                    name == known or token_prefix(name, known)
                    for known in record["names"]
                )
        stats["in_db"] += hit
        if not hit:
            missing_engines[row["engine"]] += 1

    rows = len(catalogue)
    represented = sum(stats["in_db"] for stats in per_brand.values())
    catalogue_engines = Counter(row["engine"] for row in catalogue)
    db_engines = Counter(
        model["engine"] for brand in database["brands"] for model in brand["models"]
    )
    statuses = Counter(
        model["status"] for brand in database["brands"] for model in brand["models"]
    )

    print(f"catalogue: {rows} rows / {len(per_brand)} brands")
    print("catalogue engines:", dict(catalogue_engines))
    print(
        f"database: {sum(len(b['models']) for b in database['brands'])} models / "
        f"{len(database['brands'])} buckets "
        f"({statuses['researched']} researched, {statuses['planned']} planned)"
    )
    print("database engines:", dict(db_engines))
    print(
        f"represented: {represented} ({represented / rows:.0%}); "
        f"missing: {rows - represented} ({(rows - represented) / rows:.0%})"
    )
    print("missing engines:", dict(missing_engines))
    print("\n| Brand | Rows | MTK | QCOM | SPD | Odin | Unknown | In DB | Gap |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
    for brand, stats in sorted(
        per_brand.items(), key=lambda item: (-item[1]["rows"], item[0].lower())
    ):
        print(
            f"| {brand} | {stats['rows']} | {stats['mtk']} | {stats['qcom']} | "
            f"{stats['spd']} | {stats['odin']} | {stats['unknown']} | "
            f"{stats['in_db']} | {stats['rows'] - stats['in_db']} |"
        )
    print(
        f"| **Total** | **{rows}** | **{catalogue_engines['mtk']}** | "
        f"**{catalogue_engines['qcom']}** | **{catalogue_engines['spd']}** | "
        f"**{catalogue_engines['odin']}** | **{catalogue_engines['unknown']}** | "
        f"**{represented}** | **{rows - represented}** |"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
