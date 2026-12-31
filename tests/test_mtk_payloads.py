"""MTK payload picker: model matching helper + the MTK page widgets.

`python/gui/mtk_payloads.py` maps a payload's chip string to the device
models that use that chip (from `supported_devices.json`). The matching must
be conservative: a payload only claims models whose chip text shares an
explicit chip token, and unknown/empty chip text claims nothing.

The GUI tests pin the MTK page contract: the `Wait for BROM (VCOM)` button
(poll-only, never crash-to-BROM) and the payload picker widgets (combo,
resolved path, compatibility label, confirm-gated send button).
"""
import os

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest

from python.gui.mtk_payloads import (
    chip_tokens,
    payload_catalog,
    payload_models,
)


class TestChipTokens:
    """Token extraction shared by the payload/model matching."""

    def test_mt_part_numbers(self):
        assert chip_tokens("MT6768/MT6769") == {"mt6768", "mt6769"}
        assert chip_tokens("Samsung Galaxy A13 (MT6833V)") == {"mt6833v"}
        assert chip_tokens("MT6735/T/MT8735A") >= {"mt6735", "mt8735a"}

    def test_helio_and_dimensity_series(self):
        assert chip_tokens("MT6768/MT6769 (Helio G80 / G85)") >= {
            "helio g80", "helio g85"}
        assert chip_tokens("Dimensity 700 / 810") == {"dimensity 700",
                                                      "dimensity 810"}
        assert chip_tokens("Helio G85") == {"helio g85"}

    def test_unknown_or_missing_chip_has_no_tokens(self):
        assert chip_tokens("") == set()
        assert chip_tokens(None) == set()
        assert chip_tokens("Exynos 850") == set()
        assert chip_tokens("unknown") == set()


class TestPayloadModels:
    """Payload chip -> compatible device models (supported_devices.json)."""

    def test_known_chip_match(self):
        # Samsung Galaxy A01 Core / A02 are MT6739 models in the catalogue.
        models = payload_models("MT6739")
        assert models, "MT6739 must match the catalogue's MT6739 models"
        assert any("A01 Core" in m for m in models)

    def test_helio_marketing_name_match(self):
        # Galaxy A05/A06 are catalogued as "Helio G85".
        models = payload_models("MT6768/MT6769 (Helio G80 / G85)")
        assert any("Galaxy A05" in m for m in models)

    def test_unknown_chip_returns_no_models(self):
        assert payload_models("") == []
        assert payload_models(None) == []
        assert payload_models("definitely not a chip") == []
        assert payload_models("Exynos 850") == []

    def test_matches_are_model_strings(self):
        for m in payload_models("MT6763"):
            assert isinstance(m, str) and m.strip()


class TestPayloadCatalog:
    """Bridge-backed catalog rows (defensive when the bridge is absent)."""

    def test_catalog_shape_when_bridge_present(self):
        rows = payload_catalog()
        assert isinstance(rows, list)
        for row in rows:
            assert row.get("file")
            assert row.get("chip")
            assert isinstance(row.get("hwcode"), int)
            assert isinstance(row.get("available"), bool)
            assert isinstance(row.get("models"), list)
            # Generic stage blobs are never user-selectable payloads.
            assert not str(row["file"]).startswith("generic")


FAKE_CATALOG = [{
    "file": "mt6763_payload.bin",
    "chip": "MT6763",
    "hwcode": 0x690,
    "available": True,
    "path": "/tmp/bundled/mt6763_payload.bin",
}]


@pytest.fixture()
def picker_window(test_window, monkeypatch):
    """Window whose payload catalog is deterministic (no bridge I/O)."""
    from python.gui import qt_app as qt

    monkeypatch.setattr(qt, "_mtk_payload_catalog",
                        lambda: [dict(r) for r in FAKE_CATALOG])
    return test_window()


class TestMtkPagePayloadPicker:
    """The MTK page exposes the BROM wait button and the payload picker."""

    def test_brom_wait_button_exists(self, picker_window):
        w = picker_window
        assert w.mtk_brom_wait_btn is not None
        assert "BROM" in w.mtk_brom_wait_btn.text()
        assert w.mtk_brom_wait_btn.isEnabled()

    def test_payload_picker_widgets(self, picker_window):
        w = picker_window
        combo = w.mtk_payload_combo
        assert combo.count() >= 2  # fake bundled row + custom entry
        # The final item is the custom-file entry (no row data).
        assert combo.itemData(combo.count() - 1) is None
        assert "Custom" in combo.itemText(combo.count() - 1)
        # A bundled row resolves its file and compatibility listing.
        combo.setCurrentIndex(0)
        row = combo.itemData(0)
        assert row and row["file"] == "mt6763_payload.bin"
        assert w.mtk_payload_path.text() == row["path"]
        assert w.mtk_payload_models.text().strip()
        # Selecting custom clears the path and warns about compatibility.
        combo.setCurrentIndex(combo.count() - 1)
        assert w.mtk_payload_path.text() == ""
        assert "compatibility unknown" in w.mtk_payload_models.text().lower()

    def test_payload_path_is_read_only(self, picker_window):
        w = picker_window
        assert w.mtk_payload_path.isReadOnly()

    def test_send_button_is_registered(self, picker_window):
        w = picker_window
        assert w.mtk_payload_send_btn is not None
        assert any(ref() is w.mtk_payload_send_btn
                   for ref, *_ in w._gated_buttons)
