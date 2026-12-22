"""Firmware Hub (official firmware downloaders) page builder.

Brand-aware: a chip selector switches between the supported providers
(Samsung FUS, Transsion GMS OTA, Oplus OTA, Xiaomi MIUI, Motorola LMSA,
Apple IPSW) and the field rows adapt to what each provider needs. See
``operations/device_research/firmware_sources.md`` for the provider specs.
"""
import os

from PyQt6.QtCore import Qt
from PyQt6.QtWidgets import (
    QComboBox,
    QFrame,
    QGridLayout,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QProgressBar,
    QPushButton,
    QVBoxLayout,
    QWidget,
)

from ..theme import C, FONT_MONO, FONT_SIZE, RADIUS, _btn_ghost, _btn_primary, _card_qss
from ..widgets import SectionTitle, flow_row


# Chip selector entries: (chip key, label, provider brand, Transsion OEM preset).
_BRAND_CHIPS = (
    ("samsung", "Samsung", "samsung", ""),
    ("tecno", "Tecno", "transsion", "TECNO"),
    ("itel", "itel", "transsion", "itel"),
    ("infinix", "Infinix", "transsion", "Infinix"),
    ("oppo", "Oppo", "oplus", ""),
    ("redmi", "Redmi", "xiaomi", ""),
    ("motorola", "Motorola", "motorola", ""),
    ("apple", "Apple", "apple", ""),
)

# Per-provider source description (official vendor sources only).
_SOURCE_TEXTS = {
    "samsung": "Official Samsung firmware from the vendor FUS servers (SAMFIRM protocol), with auto-decryption into ready-to-flash .tar.md5 archives.",
    "transsion": "Official Tecno / Infinix / itel OTA packages, published through Google's device check-in (GMS OTA). Only models Google publishes answer — a clean 'no update' is normal.",
    "oplus": "Official OPPO / Realme / OnePlus (ColorOS / RealmeUI) OTA packages from the vendor update endpoints.",
    "xiaomi": "Official Xiaomi / Redmi / Poco Recovery and Fastboot ROMs from the MIUI community API.",
    "motorola": "Official Motorola firmware from the Lenovo LMSA (Software Fix) service. Needs your Lenovo / Motorola account token (short-lived; paste it below — stored in the system keyring).",
    "apple": "Official Apple IPSW files (Apple CDN links) indexed by the ipsw.me API. Downloads are large (5–12 GB) and verified by SHA-256.",
}


class FirmwareHubPageMixin:
    # ----------------------------- Firmware Downloader page --------------
    def _build_firmware_hub_page(self):
        panel = QFrame()
        panel.setObjectName("card")
        panel.setStyleSheet(_card_qss())
        panel_lay = QVBoxLayout(panel)
        panel_lay.setContentsMargins(0, 0, 0, 0)
        panel_lay.setSpacing(0)
        page_scroll = self._ops_scroll_area()
        host = QWidget()
        host.setStyleSheet("background: transparent;")
        lay = QVBoxLayout(host)
        lay.setContentsMargins(16, 16, 16, 16)
        lay.setSpacing(12)

        lay.addWidget(SectionTitle(self.tr("FIRMWARE HUB")))
        info = QLabel(self.tr(
            "Firmware Hub — query the official vendor servers for the latest stock firmware "
            "(Samsung FUS, Tecno/Infinix/itel GMS OTA, OPPO/Realme/OnePlus OTA, Xiaomi MIUI, "
            "Motorola LMSA, Apple IPSW), check and pick versions, and download with progress "
            "and verification. Samsung archives are auto-decrypted into ready-to-flash .tar.md5.")
        )
        info.setStyleSheet(f"color:{C['dim']}; font-size:{FONT_SIZE['small']}px;")
        info.setWordWrap(True)
        lay.addWidget(info)
        # Lock-independence note: only the flash step needs Download mode —
        # the downloads themselves always work, whatever lock the phone has.
        lock_note = QLabel(
            self.tr("Firmware downloads are lock-independent — they work even when the phone is screen-locked, FRP-locked or MDM-locked; only flashing to the device needs Download mode.")
        )
        lock_note.setStyleSheet(f"color:{C['dim']}; font-size:{FONT_SIZE['small']}px;")
        lock_note.setWordWrap(True)
        lock_note.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        lay.addWidget(lock_note)

        # Brand selector chips: Samsung is the default provider; every other
        # chip switches the form to that brand's official source.
        chip_box = QWidget()
        chip_lay = QVBoxLayout(chip_box)
        chip_lay.setContentsMargins(0, 0, 0, 0)
        chip_lay.setSpacing(4)
        chip_caption = QLabel(self.tr("Supported brands"))
        chip_caption.setStyleSheet(f"color:{C['mute']}; font-size:{FONT_SIZE['small']}px;")
        chip_lay.addWidget(chip_caption)
        chip_host, chip_row = flow_row(spacing=8)
        self.firmware_hub_brand_chips = {}
        for key, label, provider, _oem in _BRAND_CHIPS:
            chip = QPushButton(label)
            chip.setCheckable(True)
            chip.setCursor(Qt.CursorShape.PointingHandCursor)
            chip.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            chip.setStyleSheet(_brand_chip_qss())
            chip.setToolTip(self.tr(_SOURCE_TEXTS[provider]))
            chip.toggled.connect(
                lambda checked, k=key: checked and self._firmware_hub_select_brand(k))
            self.firmware_hub_brand_chips[key] = chip
            chip_row.addWidget(chip)
        chip_lay.addWidget(chip_host)
        lay.addWidget(chip_box)

        # Per-provider source description (updates with the selected brand).
        self.firmware_hub_source_lbl = QLabel("")
        self.firmware_hub_source_lbl.setStyleSheet(
            f"color:{C['dim']}; font-size:{FONT_SIZE['small']}px; font-style:italic;")
        self.firmware_hub_source_lbl.setWordWrap(True)
        self.firmware_hub_source_lbl.setTextInteractionFlags(
            Qt.TextInteractionFlag.TextSelectableByMouse)
        lay.addWidget(self.firmware_hub_source_lbl)

        form_card = QFrame()
        form_card.setStyleSheet(
            f"QFrame {{ background: {C['inset']}; border: 1px solid {C['border']};"
            f" border-radius: {RADIUS['md']}px; padding: 12px; }}"
        )
        form_lay = QVBoxLayout(form_card)
        form_lay.setSpacing(12)

        _settings = getattr(self, "settings", None)

        def _saved(key, default=""):
            if _settings is None:
                return default
            try:
                val = _settings.value(f"firmware_hub/{key}", "")
                if val in (None, ""):
                    val = _settings.value(f"fus/{key}", default)  # legacy key from older installs
                return str(val or default)
            except Exception:
                return default

        # One host widget per provider; visibility follows the chip selection
        # so the form always shows exactly the fields that provider needs.
        self._firmware_hub_brand_hosts = {}

        def _brand_host(provider):
            w = QWidget()
            w.setStyleSheet("background: transparent;")
            grid = QGridLayout(w)
            grid.setContentsMargins(0, 0, 0, 0)
            grid.setHorizontalSpacing(10)
            grid.setVerticalSpacing(8)
            self._firmware_hub_brand_hosts[provider] = w
            form_lay.addWidget(w)
            return grid

        def _field_label(text):
            lbl = QLabel(text)
            lbl.setStyleSheet(
                f"color:{C['text']}; font-size:{FONT_SIZE['small']}px; font-weight:600;")
            return lbl

        def _combo(items, current_data=None):
            combo = QComboBox()
            for label, data in items:
                combo.addItem(label, data)
            if current_data is not None:
                idx = combo.findData(current_data)
                if idx >= 0:
                    combo.setCurrentIndex(idx)
            combo.setStyleSheet(
                f"QComboBox {{ background:{C['card']}; color:{C['text']};"
                f" border:1px solid {C['border']}; border-radius:6px; padding:4px 8px; }}"
                f" QComboBox QAbstractItemView {{ background:{C['card']}; color:{C['text']};"
                f" selection-background-color:{C['accent']}; }}")
            return combo

        # --- Samsung: model + region (+ version) -------------------------
        grid = _brand_host("samsung")
        self.firmware_hub_model_input = QLineEdit(_saved("model"))
        self.firmware_hub_model_input.setPlaceholderText(self.tr("e.g. SM-S918B"))
        self.firmware_hub_model_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("model", self.firmware_hub_model_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Device Model:")), 0, 0)
        grid.addWidget(self.firmware_hub_model_input, 0, 1)

        self.firmware_hub_region_input = QLineEdit(_saved("region"))
        self.firmware_hub_region_input.setPlaceholderText(self.tr("e.g. EUX"))
        self.firmware_hub_region_input.setMaximumWidth(110)
        self.firmware_hub_region_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("region", self.firmware_hub_region_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Region:")), 0, 2)
        grid.addWidget(self.firmware_hub_region_input, 0, 3)

        self.firmware_hub_version_input = QLineEdit(_saved("version"))
        self.firmware_hub_version_input.setPlaceholderText(self.tr(
            "e.g. S918BXXU3BWCV/S918BOXM3BWCV/S918BXXU3BWCV (blank = latest)"))
        grid.addWidget(_field_label(self.tr("Firmware Version:")), 1, 0)
        grid.addWidget(self.firmware_hub_version_input, 1, 1, 1, 3)
        grid.setColumnStretch(1, 1)
        grid.setColumnStretch(3, 0)

        # --- Transsion (Tecno / Infinix / itel) ---------------------------
        grid = _brand_host("transsion")
        self.firmware_hub_oem_combo = _combo([
            ("TECNO", "TECNO"), ("Infinix", "Infinix"), ("itel", "itel")],
            _saved("ts_oem", "TECNO"))
        self.firmware_hub_oem_combo.currentTextChanged.connect(
            lambda _t: self._firmware_hub_remember("ts_oem", self.firmware_hub_oem_combo.currentText()))
        grid.addWidget(_field_label(self.tr("OEM:")), 0, 0)
        grid.addWidget(self.firmware_hub_oem_combo, 0, 1)

        self.firmware_hub_product_base_input = QLineEdit(_saved("ts_product_base"))
        self.firmware_hub_product_base_input.setPlaceholderText(self.tr("e.g. KL7 or X6850"))
        self.firmware_hub_product_base_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("ts_product_base", self.firmware_hub_product_base_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Product Base:")), 0, 2)
        grid.addWidget(self.firmware_hub_product_base_input, 0, 3)

        self.firmware_hub_ts_region_input = QLineEdit(_saved("ts_region"))
        self.firmware_hub_ts_region_input.setPlaceholderText(self.tr("e.g. OP (may contain hyphens)"))
        self.firmware_hub_ts_region_input.setMaximumWidth(140)
        self.firmware_hub_ts_region_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("ts_region", self.firmware_hub_ts_region_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Region:")), 1, 0)
        grid.addWidget(self.firmware_hub_ts_region_input, 1, 1)

        self.firmware_hub_ts_android_input = QLineEdit(_saved("ts_android"))
        self.firmware_hub_ts_android_input.setPlaceholderText(self.tr("e.g. 14"))
        self.firmware_hub_ts_android_input.setMaximumWidth(140)
        self.firmware_hub_ts_android_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("ts_android", self.firmware_hub_ts_android_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Android Version:")), 1, 2)
        grid.addWidget(self.firmware_hub_ts_android_input, 1, 3)

        self.firmware_hub_ts_incremental_input = QLineEdit(_saved("ts_incremental"))
        self.firmware_hub_ts_incremental_input.setPlaceholderText(self.tr(
            "ro.build.version.incremental, e.g. 260701V1096"))
        self.firmware_hub_ts_incremental_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("ts_incremental", self.firmware_hub_ts_incremental_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Incremental:")), 2, 0)
        grid.addWidget(self.firmware_hub_ts_incremental_input, 2, 1, 1, 3)
        grid.setColumnStretch(3, 1)

        # --- Oplus (Oppo / Realme / OnePlus) ------------------------------
        grid = _brand_host("oplus")
        self.firmware_hub_oplus_model_input = QLineEdit(_saved("oplus_model"))
        self.firmware_hub_oplus_model_input.setPlaceholderText(self.tr("e.g. CPH2451, RMX3521, ONEPLUS A05..."))
        self.firmware_hub_oplus_model_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("oplus_model", self.firmware_hub_oplus_model_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Device Model:")), 0, 0)
        grid.addWidget(self.firmware_hub_oplus_model_input, 0, 1)

        self.firmware_hub_rui_combo = _combo([
            ("1", 1), ("2", 2), ("3", 3)], _saved("oplus_rui", "3"))
        try:
            self.firmware_hub_rui_combo.setCurrentIndex(
                max(0, int(_saved("oplus_rui", "3")) - 1))
        except ValueError:
            pass
        self.firmware_hub_rui_combo.currentIndexChanged.connect(
            lambda _i: self._firmware_hub_remember("oplus_rui", self.firmware_hub_rui_combo.currentText()))
        grid.addWidget(_field_label(self.tr("RealmeUI / ColorOS Generation:")), 0, 2)
        grid.addWidget(self.firmware_hub_rui_combo, 0, 3)

        self.firmware_hub_oplus_region_combo = _combo([
            (self.tr("Global"), "gl"), ("CN", "cn"), ("IN", "in"), ("EU", "eu")],
            _saved("oplus_region", "gl"))
        self.firmware_hub_oplus_region_combo.currentIndexChanged.connect(
            lambda _i: self._firmware_hub_remember("oplus_region", self.firmware_hub_oplus_region_combo.currentData()))
        grid.addWidget(_field_label(self.tr("Region:")), 1, 0)
        grid.addWidget(self.firmware_hub_oplus_region_combo, 1, 1)

        self.firmware_hub_oplus_ota_input = QLineEdit(_saved("oplus_ota"))
        self.firmware_hub_oplus_ota_input.setPlaceholderText(self.tr(
            "ro.build.version.ota, e.g. RF0A_15_C.8 (blank = latest)"))
        self.firmware_hub_oplus_ota_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("oplus_ota", self.firmware_hub_oplus_ota_input.text().strip()))
        grid.addWidget(_field_label(self.tr("OTA Version:")), 1, 2)
        grid.addWidget(self.firmware_hub_oplus_ota_input, 1, 3)
        grid.setColumnStretch(1, 1)

        # --- Xiaomi / Redmi / Poco ----------------------------------------
        grid = _brand_host("xiaomi")
        self.firmware_hub_codename_input = QLineEdit(_saved("mi_codename"))
        self.firmware_hub_codename_input.setPlaceholderText(self.tr("e.g. raphael (device codename)"))
        self.firmware_hub_codename_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("mi_codename", self.firmware_hub_codename_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Codename:")), 0, 0)
        grid.addWidget(self.firmware_hub_codename_input, 0, 1)

        self.firmware_hub_kind_combo = _combo([
            (self.tr("Recovery"), "recovery"), (self.tr("Fastboot"), "fastboot")],
            _saved("mi_kind", "recovery"))
        self.firmware_hub_kind_combo.currentIndexChanged.connect(
            lambda _i: self._firmware_hub_remember("mi_kind", self.firmware_hub_kind_combo.currentData()))
        grid.addWidget(_field_label(self.tr("ROM Type:")), 0, 2)
        grid.addWidget(self.firmware_hub_kind_combo, 0, 3)

        self.firmware_hub_mi_region_combo = _combo([
            (self.tr("Global"), "global"), ("IN", "in"), ("EEA", "eea"),
            ("RU", "ru"), ("CN", "cn")], _saved("mi_region", "global"))
        self.firmware_hub_mi_region_combo.currentIndexChanged.connect(
            lambda _i: self._firmware_hub_remember("mi_region", self.firmware_hub_mi_region_combo.currentData()))
        grid.addWidget(_field_label(self.tr("Region:")), 1, 0)
        grid.addWidget(self.firmware_hub_mi_region_combo, 1, 1)

        self.firmware_hub_mi_branch_combo = _combo([
            (self.tr("Stable"), "stable"), (self.tr("Developer"), "developer")],
            _saved("mi_branch", "stable"))
        self.firmware_hub_mi_branch_combo.currentIndexChanged.connect(
            lambda _i: self._firmware_hub_remember("mi_branch", self.firmware_hub_mi_branch_combo.currentData()))
        grid.addWidget(_field_label(self.tr("Branch:")), 1, 2)
        grid.addWidget(self.firmware_hub_mi_branch_combo, 1, 3)

        self.firmware_hub_mi_phone_id_input = QLineEdit(_saved("mi_phone_id"))
        self.firmware_hub_mi_phone_id_input.setPlaceholderText(self.tr("Optional phone ID"))
        self.firmware_hub_mi_phone_id_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("mi_phone_id", self.firmware_hub_mi_phone_id_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Phone ID:")), 2, 0)
        grid.addWidget(self.firmware_hub_mi_phone_id_input, 2, 1)

        self.firmware_hub_mi_phone_name_input = QLineEdit(_saved("mi_phone_name"))
        self.firmware_hub_mi_phone_name_input.setPlaceholderText(self.tr("Optional phone name"))
        self.firmware_hub_mi_phone_name_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("mi_phone_name", self.firmware_hub_mi_phone_name_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Phone Name:")), 2, 2)
        grid.addWidget(self.firmware_hub_mi_phone_name_input, 2, 3)
        grid.setColumnStretch(1, 1)

        # --- Motorola ------------------------------------------------------
        grid = _brand_host("motorola")
        self.firmware_hub_moto_model_input = QLineEdit(_saved("moto_model"))
        self.firmware_hub_moto_model_input.setPlaceholderText(self.tr("e.g. XT2435-1"))
        self.firmware_hub_moto_model_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("moto_model", self.firmware_hub_moto_model_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Device Model:")), 0, 0)
        grid.addWidget(self.firmware_hub_moto_model_input, 0, 1)

        self.firmware_hub_moto_id_kind_combo = _combo([
            ("IMEI", "imei"), (self.tr("Serial"), "serial")], _saved("moto_id_kind", "imei"))
        self.firmware_hub_moto_id_kind_combo.currentIndexChanged.connect(
            lambda _i: self._firmware_hub_remember("moto_id_kind", self.firmware_hub_moto_id_kind_combo.currentData()))
        grid.addWidget(self.firmware_hub_moto_id_kind_combo, 0, 2)

        self.firmware_hub_moto_id_input = QLineEdit(_saved("moto_id"))
        self.firmware_hub_moto_id_input.setPlaceholderText(self.tr("Device IMEI or serial number"))
        self.firmware_hub_moto_id_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("moto_id", self.firmware_hub_moto_id_input.text().strip()))
        grid.addWidget(self.firmware_hub_moto_id_input, 0, 3)

        self.firmware_hub_moto_carrier_input = QLineEdit(_saved("moto_carrier", "retla") or "retla")
        self.firmware_hub_moto_carrier_input.setMaximumWidth(110)
        self.firmware_hub_moto_carrier_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("moto_carrier", self.firmware_hub_moto_carrier_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Carrier:")), 1, 0)
        grid.addWidget(self.firmware_hub_moto_carrier_input, 1, 1)

        self.firmware_hub_moto_token_input = QLineEdit(firmware_hub_prefill_token())
        self.firmware_hub_moto_token_input.setPlaceholderText(self.tr(
            "Paste your Lenovo/Motorola session token (softwareFix:// auth callback)"))
        self.firmware_hub_moto_token_input.editingFinished.connect(
            self._firmware_hub_store_moto_token)
        grid.addWidget(_field_label(self.tr("Account Token:")), 1, 2)
        grid.addWidget(self.firmware_hub_moto_token_input, 1, 3)
        grid.setColumnStretch(3, 1)

        # --- Apple ---------------------------------------------------------
        grid = _brand_host("apple")
        self.firmware_hub_identifier_input = QLineEdit(_saved("apple_identifier"))
        self.firmware_hub_identifier_input.setPlaceholderText(self.tr(
            "e.g. iPhone15,2 — auto-filled by Detect, or type it manually"))
        self.firmware_hub_identifier_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("apple_identifier", self.firmware_hub_identifier_input.text().strip()))
        grid.addWidget(_field_label(self.tr("Device Identifier:")), 0, 0)
        grid.addWidget(self.firmware_hub_identifier_input, 0, 1)

        self.firmware_hub_apple_signing_combo = _combo([
            (self.tr("All Signing States"), "all"),
            (self.tr("Signed Only"), "signed"),
            (self.tr("Unsigned Only"), "unsigned")],
            _saved("apple_signing", "all"))
        self.firmware_hub_apple_signing_combo.currentIndexChanged.connect(
            lambda _i: self._firmware_hub_remember("apple_signing", self.firmware_hub_apple_signing_combo.currentData()))
        grid.addWidget(_field_label(self.tr("Signing:")), 0, 2)
        grid.addWidget(self.firmware_hub_apple_signing_combo, 0, 3)
        grid.setColumnStretch(1, 1)

        # Query buttons (wrapping row: long translations drop to a second line)
        q_host, q_row = flow_row(spacing=8)
        self.firmware_hub_detect_btn = QPushButton(self.tr("🔍 Detect Connected Device"))
        self.firmware_hub_detect_btn.setStyleSheet(_btn_ghost())
        self.firmware_hub_detect_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.firmware_hub_detect_btn.clicked.connect(self._firmware_hub_detect_device)
        self._gate_button(self.firmware_hub_detect_btn, command="adb_shell")
        q_row.addWidget(self.firmware_hub_detect_btn)

        self.firmware_hub_check_btn = QPushButton(self.tr("Check Version"))
        self.firmware_hub_check_btn.setStyleSheet(_btn_primary())
        self.firmware_hub_check_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.firmware_hub_check_btn.clicked.connect(self._firmware_hub_check_version)
        q_row.addWidget(self.firmware_hub_check_btn)

        self.firmware_hub_list_btn = QPushButton(self.tr("List All Versions"))
        self.firmware_hub_list_btn.setStyleSheet(_btn_ghost())
        self.firmware_hub_list_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.firmware_hub_list_btn.clicked.connect(self._firmware_hub_list_versions)
        q_row.addWidget(self.firmware_hub_list_btn)
        form_lay.addWidget(q_host)

        # Output dir row (with Browse)
        default_out = os.path.join(os.path.expanduser("~/Downloads"), "SamsungFirmware")
        r3 = QHBoxLayout()
        lbl3 = QLabel(self.tr("Output Directory:"))
        lbl3.setStyleSheet(f"color:{C['text']}; font-size:{FONT_SIZE['small']}px; font-weight:600;")
        r3.addWidget(lbl3)
        self.firmware_hub_out_input = QLineEdit(_saved("out_dir", default_out) or default_out)
        self.firmware_hub_out_input.editingFinished.connect(
            lambda: self._firmware_hub_remember("out_dir", self.firmware_hub_out_input.text().strip()))
        r3.addWidget(self.firmware_hub_out_input, 1)
        self.firmware_hub_browse_btn = QPushButton(self.tr("Browse..."))
        self.firmware_hub_browse_btn.setStyleSheet(_btn_ghost())
        self.firmware_hub_browse_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.firmware_hub_browse_btn.clicked.connect(self._firmware_hub_browse_dir)
        r3.addWidget(self.firmware_hub_browse_btn)
        form_lay.addLayout(r3)

        lay.addWidget(form_card)

        # SamFW-style firmware details card: shows the exact firmware the
        # connected device needs. Auto-filled by Detect / Check Version.
        details_card = QFrame()
        details_card.setStyleSheet(
            f"QFrame {{ background: qlineargradient(x1:0,y1:0,x2:0,y2:1, stop:0 {C['card']}, stop:1 {C['inset']});"
            f" border: 1px solid {C['border']}; border-left: 3px solid {C['accent']};"
            f" border-radius: {RADIUS['lg']}px; }}"
        )
        details_lay = QVBoxLayout(details_card)
        details_lay.setContentsMargins(12, 12, 12, 12)
        details_lay.setSpacing(8)
        details_title = QLabel(self.tr("📋 FIRMWARE FOR THIS DEVICE"))
        details_title.setStyleSheet(f"color:{C['accent_hi']}; font-size:{FONT_SIZE['small']}px; font-weight:800; letter-spacing:1px;")
        details_lay.addWidget(details_title)
        details_grid = QGridLayout()
        details_grid.setContentsMargins(0, 0, 0, 0)
        details_grid.setHorizontalSpacing(12)
        details_grid.setVerticalSpacing(4)
        self.firmware_hub_detail_vals = {}
        # (key, label, samsung-only). samsung-only rows collapse for the
        # other providers; the URL row appears whenever a provider returns
        # a direct download link.
        self.firmware_hub_detail_rows = {}
        for _row, (_dkey, _dlabel, _samsung_only) in enumerate((
            ("model", "Model", False),
            ("region", "Region / CSC", False),
            ("version", "Version", False),
            ("pda", "PDA (AP)", True),
            ("csc_ver", "CSC", True),
            ("cp", "Modem (CP)", True),
            ("size", "Size", False),
            ("file", "File", False),
            ("signed", "Signing Status", False),
            ("url", "URL", False),
            ("md5", "MD5 Checksum", False),
            ("sha256", "SHA-256 Checksum", False),
        )):
            _k = QLabel(_dlabel + ":")
            _k.setStyleSheet(f"color:{C['dim']}; font-size:{FONT_SIZE['small']}px; font-weight:600;")
            _v = QLabel("—")
            _v.setStyleSheet(f"color:{C['text']}; font-size:{FONT_SIZE['small']}px; font-weight:700; font-family:{FONT_MONO};")
            _v.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
            _v.setWordWrap(True)
            details_grid.addWidget(_k, _row, 0)
            details_grid.addWidget(_v, _row, 1)
            self.firmware_hub_detail_vals[_dkey] = _v
            self.firmware_hub_detail_rows[_dkey] = _k
            if _dkey == "url":
                _k.setVisible(False)
                _v.setVisible(False)
        details_grid.setColumnStretch(1, 1)
        details_lay.addLayout(details_grid)
        lay.addWidget(details_card)

        # Actions row (wrapping)
        act_host, act_row = flow_row(spacing=8)
        self.firmware_hub_download_btn = QPushButton(self.tr("⬇ Download Firmware"))
        self.firmware_hub_download_btn.setStyleSheet(_btn_primary())
        self.firmware_hub_download_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.firmware_hub_download_btn.setFixedHeight(38)
        self.firmware_hub_download_btn.clicked.connect(self._firmware_hub_download)
        act_row.addWidget(self.firmware_hub_download_btn)

        self.firmware_hub_load_ap_btn = QPushButton(self.tr("📂 Load into AP Slot"))
        self.firmware_hub_load_ap_btn.setStyleSheet(_btn_ghost())
        self.firmware_hub_load_ap_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.firmware_hub_load_ap_btn.setFixedHeight(38)
        self.firmware_hub_load_ap_btn.clicked.connect(self._firmware_hub_load_into_ap)
        act_row.addWidget(self.firmware_hub_load_ap_btn)

        self.firmware_hub_cancel_btn = QPushButton(self.tr("⏹ Cancel Download"))
        self.firmware_hub_cancel_btn.setStyleSheet(_btn_ghost())
        self.firmware_hub_cancel_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.firmware_hub_cancel_btn.setFixedHeight(38)
        self.firmware_hub_cancel_btn.setEnabled(False)
        self.firmware_hub_cancel_btn.clicked.connect(self._firmware_hub_cancel)
        act_row.addWidget(self.firmware_hub_cancel_btn)

        self.firmware_hub_copy_hash_btn = QPushButton(self.tr("📋 Copy Checksum"))
        self.firmware_hub_copy_hash_btn.setStyleSheet(_btn_ghost())
        self.firmware_hub_copy_hash_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.firmware_hub_copy_hash_btn.setFixedHeight(38)
        self.firmware_hub_copy_hash_btn.setEnabled(False)
        self.firmware_hub_copy_hash_btn.clicked.connect(self._firmware_hub_copy_checksum)
        act_row.addWidget(self.firmware_hub_copy_hash_btn)
        lay.addWidget(act_host)

        # Progress bar
        self.firmware_hub_progress = QProgressBar()
        self.firmware_hub_progress.setRange(0, 100)
        self.firmware_hub_progress.setValue(0)
        self.firmware_hub_progress.setStyleSheet(f"QProgressBar {{ background:{C['inset']}; border:1px solid {C['border']}; border-radius:{RADIUS['sm']}px; text-align:center; color:{C['text']}; }} QProgressBar::chunk {{ background:{C['accent']}; border-radius:{RADIUS['sm']}px; }}")
        lay.addWidget(self.firmware_hub_progress)

        # Status label
        self.firmware_hub_status_lbl = QLabel(self.tr("Ready."))
        self.firmware_hub_status_lbl.setStyleSheet(f"color:{C['dim']}; font-size:{FONT_SIZE['base']}px; font-weight:600;")
        lay.addWidget(self.firmware_hub_status_lbl)

        # Apply the persisted (or default Samsung) brand selection.
        saved_brand = _saved("brand", "samsung") or "samsung"
        chip = self.firmware_hub_brand_chips.get(saved_brand)
        if chip is None:
            saved_brand, chip = "samsung", self.firmware_hub_brand_chips["samsung"]
        # Block the toggled signal during init: _firmware_hub_select_brand
        # would persist + re-apply redundantly; apply once below instead.
        chip.blockSignals(True)
        chip.setChecked(True)
        chip.blockSignals(False)
        self.firmware_hub_brand = saved_brand
        self._firmware_hub_apply_brand()

        host.setLayout(lay)
        page_scroll.setWidget(host)
        panel_lay.addWidget(page_scroll)
        return panel

    # ----------------------------- brand selection -----------------------
    def _firmware_hub_select_brand(self, key):
        """Chip handler: switch the form to the selected brand."""
        if key not in self.firmware_hub_brand_chips:
            return
        self.firmware_hub_brand = key
        for bkey, chip in self.firmware_hub_brand_chips.items():
            if bkey != key:
                chip.blockSignals(True)
                chip.setChecked(False)
                chip.blockSignals(False)
        chip = self.firmware_hub_brand_chips[key]
        chip.blockSignals(True)
        chip.setChecked(True)
        chip.blockSignals(False)
        self._firmware_hub_remember("brand", key)
        # Transsion chips preset the OEM combo to the clicked brand.
        for _key, _label, provider, oem in _BRAND_CHIPS:
            if _key == key and oem:
                idx = self.firmware_hub_oem_combo.findText(oem)
                if idx >= 0:
                    self.firmware_hub_oem_combo.setCurrentIndex(idx)
        self._firmware_hub_apply_brand()

    def _firmware_hub_apply_brand(self):
        """Show only the selected provider's field rows; adapt the details
        card and the Samsung-only actions. Runs on the GUI thread."""
        provider = self._firmware_hub_provider()
        for prov, hostw in (getattr(self, "_firmware_hub_brand_hosts", None) or {}).items():
            hostw.setVisible(prov == provider)
        source = _SOURCE_TEXTS.get(provider, "")
        self.firmware_hub_source_lbl.setText(self.tr(source) if source else "")
        # Version history (FUS) and the Odin AP slot are Samsung-only.
        self.firmware_hub_list_btn.setVisible(provider == "samsung")
        samsung = provider == "samsung"
        self.firmware_hub_load_ap_btn.setEnabled(samsung)
        self.firmware_hub_load_ap_btn.setToolTip(
            self.tr("Samsung only — loads the decrypted .tar.md5 into the Odin AP slot.")
            if not samsung else self.tr("Load the decrypted firmware into the Odin AP slot."))
        # Samsung-only detail rows collapse for the other providers.
        rows = getattr(self, "firmware_hub_detail_rows", None) or {}
        vals = getattr(self, "firmware_hub_detail_vals", None) or {}
        for key in ("pda", "csc_ver", "cp"):
            lbl = rows.get(key)
            val = vals.get(key)
            if lbl is not None:
                lbl.setVisible(samsung)
            if val is not None:
                val.setVisible(samsung)

    def _firmware_hub_store_moto_token(self):
        """Persist the Motorola token field to the OS keyring (never logged)."""
        from ..core import firmware_hub as _fh

        token = self.firmware_hub_moto_token_input.text().strip()
        try:
            if token:
                _fh.store_moto_token(token)
                self.show_toast(self.tr("Motorola token saved to the system keyring"), "success")
            else:
                _fh.remove_moto_token()
        except Exception as e:
            self.show_toast(self.tr("Could not store the Motorola token: {err}").format(err=e), "error")


def _brand_chip_qss():
    """Checkable chip style for the brand selector (design-system tokens)."""
    return (
        f"QPushButton {{ color:{C['dim']}; background:transparent;"
        f" border:1px solid {C['border']}; border-radius:13px; padding:2px 12px;"
        f" font-size:{FONT_SIZE['small']}px; font-weight:600; }}"
        f"QPushButton:hover {{ border:1px solid {C['accent']}; color:{C['text']}; }}"
        f"QPushButton:checked {{ background:{C['accent']}; color:#04121a;"
        f" border:1px solid {C['accent']}; font-weight:800; }}"
        f"QPushButton:focus {{ outline:none; border:1px solid {C['border']}; }}"
        f"QPushButton:checked:focus {{ border:1px solid {C['accent']}; outline:none; }}"
    )


def firmware_hub_prefill_token():
    """The stored Motorola token for the settings field (empty when none)."""
    try:
        from ..core import firmware_hub as _fh

        return _fh.get_moto_token() or ""
    except Exception:
        return ""
