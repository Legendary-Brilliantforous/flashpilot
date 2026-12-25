//! Device row composition for GUI: USB + ADB merged rows (filtering lives in usb::filtering)
#![allow(dead_code)] // list_devices_filtered is Python-facing API surface

use crate::config::DeviceInfo;
use crate::error::Result;
use crate::usb::filtering::{
    adb_extra_field, brand_from_vid, brand_hint, classify_mode, compute_transports, device_key,
    device_label, normalize_serial, parse_adb_rows, AdbDevice,
};
use serde::Serialize;

/// Unified device row for GUI: USB + ADB merged
#[derive(Debug, Clone, Serialize)]
pub struct DeviceRow {
    pub key: String,
    pub label: String,
    pub transports: Vec<String>,
    pub vid: u16,
    pub pid: u16,
    pub bus: u8,
    pub address: u8,
    pub serial: Option<String>,
    pub is_adb: bool,
    pub adb_state: Option<String>,
    /// USB string descriptors so the GUI can show model/manufacturer without
    /// re-enumerating from Python (Rust core owns enumeration).
    pub usb_product: Option<String>,
    pub usb_manufacturer: Option<String>,
    /// Real model from `adb devices -l` (`model:` extra) when the phone is
    /// authorized. No probe is opened for this — the server row is free.
    pub model: Option<String>,
    /// Best-effort brand family from USB/ADB strings (SAMSUNG/TECNO/ITEL/…).
    pub brand: Option<String>,
    /// Form factor (phone/tablet/watch/tv/…). Only a live ADB
    /// `ro.build.characteristics` probe can fill this, so the zero-touch
    /// USB poll leaves it `None` rather than guessing.
    pub device_type: Option<String>,
    /// Rust mode classification (`classify_mode`): the single source of
    /// truth Python groups on (mtp.py/mtk.py/device_info.py/GUI buckets).
    /// `android-adb` for ADB-only rows (no USB leg to classify).
    pub mode: String,
}

/// Identity fields shared by USB and ADB-only rows: model from the ADB
/// `model:` extra, brand from every available string.
fn row_identity(
    usb: Option<&crate::config::DeviceInfo>,
    adb: Option<&AdbDevice>,
) -> (Option<String>, Option<String>) {
    let model = adb.and_then(|a| adb_extra_field(&a.extra, "model"));
    let mut text = String::new();
    // ADB extras also carry `product:`/`device:` — include them so a brand
    // spelled into the product string (common for OEM VID stages) is found.
    if let Some(a) = adb {
        for key in ["product", "device"] {
            if let Some(v) = adb_extra_field(&a.extra, key) {
                text.push_str(&v);
                text.push(' ');
            }
        }
    }
    if let Some(u) = usb {
        if let Some(m) = &u.manufacturer {
            text.push_str(m);
            text.push(' ');
        }
        if let Some(p) = &u.product {
            text.push_str(p);
            text.push(' ');
        }
    }
    if let Some(m) = &model {
        text.push_str(m);
        text.push(' ');
    }
    // Strings first, then the vendor ID (a bare Samsung Odin stage has no
    // product string but the VID is still Samsung).
    let brand = brand_hint(text.trim())
        .or_else(|| usb.and_then(|u| brand_from_vid(u.vid)));
    (model, brand)
}

/// Merge USB + ADB into GUI rows.
pub fn list_devices_filtered() -> Result<String> {
    list_devices_filtered_vid(None)
}

/// Merge USB + ADB into GUI rows, optionally restricted to a vendor ID.
///
/// Uses the zero-touch presence listing (`devices_json_no_probe`): row
/// rebuilds fire on change-detection — i.e. precisely during USB
/// re-enumeration — which is the worst moment to claim interfaces and
/// handshake. States come from the system server when it runs; otherwise
/// rows report presence with `unknown` state (honest, never guessed).
pub fn list_devices_filtered_vid(vid_filter: Option<u16>) -> Result<String> {
    let usb_devices = crate::usb::collect_devices(vid_filter)?;
    let phones = crate::usb::filtering::filter_phones(&usb_devices);

    let adb_json = crate::adb::devices_json_no_probe().unwrap_or_else(|_| "[]".to_string());
    let adb_devices: Vec<AdbDevice> = parse_adb_rows(&adb_json);

    let adb_serials: std::collections::HashSet<String> = adb_devices
        .iter()
        .map(|a| normalize_serial(Some(&a.serial)))
        .filter(|s| !s.is_empty())
        .collect();

    let mut claimed: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut rows = Vec::new();

    for usb in phones {
        let serial = normalize_serial(usb.serial.as_deref());
        let adb_match = if serial.is_empty() {
            None
        } else {
            adb_devices
                .iter()
                .find(|a| normalize_serial(Some(&a.serial)) == serial)
                .cloned()
        };
        if let Some(a) = &adb_match {
            claimed.insert(normalize_serial(Some(&a.serial)));
        }
        let (model, brand) = row_identity(Some(&usb), adb_match.as_ref());
        rows.push(DeviceRow {
            key: device_key(Some(&usb), adb_match.as_ref()),
            label: device_label(&usb, &adb_serials),
            transports: compute_transports(&usb, &adb_serials),
            vid: usb.vid,
            pid: usb.pid,
            bus: usb.bus,
            address: usb.address,
            serial: usb.serial.clone(),
            is_adb: false,
            adb_state: adb_match.as_ref().map(|a| a.state.clone()),
            usb_product: usb.product.clone(),
            usb_manufacturer: usb.manufacturer.clone(),
            model,
            brand,
            // No live probe in the zero-touch poll: never guess a form factor.
            device_type: None,
            mode: classify_mode(usb.vid, usb.pid, &usb.interfaces),
        });
    }

    for adb in adb_devices {
        let serial = normalize_serial(Some(&adb.serial));
        if serial.is_empty() || claimed.contains(&serial) {
            continue;
        }
        let (model, brand) = row_identity(None, Some(&adb));
        rows.push(DeviceRow {
            key: format!("adb:{}", serial),
            label: format!("{} [{}]", adb.serial, adb.state),
            transports: vec!["ADB".to_string()],
            vid: 0,
            pid: 0,
            bus: 0,
            address: 0,
            serial: Some(adb.serial.clone()),
            is_adb: true,
            adb_state: Some(adb.state.clone()),
            usb_product: None,
            usb_manufacturer: None,
            model,
            brand,
            device_type: None,
            mode: "android-adb".to_string(),
        });
    }

    serde_json::to_string_pretty(&rows).map_err(|e| crate::error::BridgeError::Io(e.to_string()))
}

// ---------------------------------------------------------------------------
// Samsung download-mode device selection
// ---------------------------------------------------------------------------

/// Samsung USB vendor ID.
const SAMSUNG_VID: u16 = 0x04E8;

/// ADB interface signature (class 255 / subclass 66 / protocol 1). PID
/// 0x685d is also a normal-boot ADB composite on A14/A06-class phones, so a
/// PID match alone never proves download mode.
fn has_adb_interface(d: &DeviceInfo) -> bool {
    d.interfaces
        .iter()
        .any(|i| i.class == 255 && i.subclass == 66 && i.protocol == 1)
}

/// True only for a Samsung USB device genuinely in Odin/download mode:
/// Samsung VID, one of the known Odin PIDs, and no ADB interface.
pub fn is_download_mode_device(d: &DeviceInfo) -> bool {
    d.vid == SAMSUNG_VID
        && crate::usb::SAMSUNG_ODIN_PIDS.contains(&d.pid)
        && !has_adb_interface(d)
}

/// Does `d` match a stable device key? Accepts the canonical keys produced
/// by `filtering::device_key` (`adb:<serial>`, `usb:<port>`,
/// `usb:<vid>:<pid>@<bus>:<addr>`), raw serial strings, and the bare
/// `<vid>:<pid>@<bus>:<addr>` / `<bus>:<addr>` transport forms.
fn device_matches_key(d: &DeviceInfo, key: &str) -> bool {
    let key = key.trim();
    if key.is_empty() {
        return false;
    }
    if device_key(Some(d), None) == key {
        return true;
    }
    let serial = normalize_serial(d.serial.as_deref());
    if !serial.is_empty() && serial == key {
        return true;
    }
    match crate::device::StableDeviceIdentity::parse(key) {
        Some(crate::device::StableDeviceIdentity::Serial(want)) => {
            normalize_serial(d.serial.as_deref()) == want
        }
        Some(crate::device::StableDeviceIdentity::PortPath(want)) => d.port_numbers == want,
        Some(crate::device::StableDeviceIdentity::Volatile {
            vid,
            pid,
            bus,
            addr,
        }) => {
            (vid == 0 || d.vid == vid)
                && (pid == 0 || d.pid == pid)
                && d.bus == bus
                && d.address == addr
        }
        None => false,
    }
}

/// Pure selector behind `download-mode-device`: first Samsung device in
/// Odin/download mode (optionally pinned by stable device key).
pub fn select_download_mode_device<'a>(
    devices: &'a [DeviceInfo],
    key: Option<&str>,
) -> Option<&'a DeviceInfo> {
    let want = key.map(str::trim).filter(|k| !k.is_empty());
    devices.iter().find(|d| {
        is_download_mode_device(d) && want.map_or(true, |k| device_matches_key(d, k))
    })
}

/// `download-mode-device [key]` JSON body (`null` when none) from an
/// already-enumerated device list.
pub fn download_mode_device_from(devices: &[DeviceInfo], key: Option<&str>) -> Result<String> {
    let found = select_download_mode_device(devices, key);
    serde_json::to_string_pretty(&found)
        .map_err(|e| crate::error::BridgeError::Io(e.to_string()))
}

/// `download-mode-device [key]` — first Samsung USB device genuinely in
/// Odin/download mode as JSON, or `null`.
pub fn download_mode_device_cli(key: Option<&str>) -> Result<String> {
    let devices = crate::usb::collect_devices(Some(SAMSUNG_VID))?;
    download_mode_device_from(&devices, key)
}

// ---------------------------------------------------------------------------
// Samsung firmware filename model token + model comparison
// ---------------------------------------------------------------------------

/// Length of a `[A-Z]\d{3}[A-Z]` token at the start of `b` (5 ASCII bytes).
fn model_token_len(b: &[u8]) -> Option<usize> {
    if b.len() >= 5
        && b[0].is_ascii_uppercase()
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b[4].is_ascii_uppercase()
    {
        Some(5)
    } else {
        None
    }
}

/// Extract the Samsung model token (`(?:SM-)?[A-Z]\d{3}[A-Z]`) from a
/// firmware filename, or `""` when none is present.
///
/// Handles `AP_SM-A145P_...` -> `SM-A145P`, the no-SM-prefix archive form
/// `AP_A145PXXSCDZE3_...` -> `A145P`, `CSC_OJM_A145POJMCDZE3_...` -> `A145P`.
/// The token requires a trailing letter, so sloppy digit runs like `B1102`
/// (inside `MQB110285214`) never match.
pub fn firmware_model_from_name(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // Greedy optional `SM-` prefix, then the token; a failed prefixed
        // attempt still falls through to the bare token at `i` (regex
        // backtracking semantics).
        if bytes[i..].starts_with(b"SM-") {
            if let Some(len) = model_token_len(&bytes[i + 3..]) {
                return name[i..i + 3 + len].to_string();
            }
        }
        if let Some(len) = model_token_len(&bytes[i..]) {
            return name[i..i + len].to_string();
        }
        // Advance one UTF-8 character so slicing stays on a boundary.
        i += name[i..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
    }
    String::new()
}

/// Canonical model form: uppercase, strip `SM-`/`SM_`, drop everything that
/// is not ASCII A-Z/0-9. `SM-A145P` == `a145p` == `A145P`.
pub fn normalize_model(s: &str) -> String {
    let up = s.to_uppercase();
    let stripped = up.replace("SM-", "").replace("SM_", "");
    stripped
        .chars()
        .filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        .collect()
}

/// True when the model string is a recognizable device model
/// (`^[A-Z]\d{3}[A-Z0-9]$` after normalization). Combo PIT labels like
/// `COM_TAR2MTK6765` are not device models.
pub fn is_device_model(s: &str) -> bool {
    let n = normalize_model(s);
    let b = n.as_bytes();
    b.len() == 5
        && b[0].is_ascii_uppercase()
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && (b[4].is_ascii_uppercase() || b[4].is_ascii_digit())
}

/// Compare two model strings. Returns `Some(true/false)` only when BOTH are
/// recognizable device models; `None` when either side is empty or
/// unverifiable (e.g. a combo PIT label).
pub fn models_match(a: &str, b: &str) -> Option<bool> {
    if a.is_empty() || b.is_empty() {
        return None;
    }
    let na = normalize_model(a);
    let nb = normalize_model(b);
    if !is_device_model(&na) || !is_device_model(&nb) {
        return None;
    }
    Some(na == nb)
}

/// `firmware-model <filename>` — JSON string token (empty when none).
pub fn firmware_model_cli(name: &str) -> Result<String> {
    serde_json::to_string(&firmware_model_from_name(name))
        .map_err(|e| crate::error::BridgeError::Io(e.to_string()))
}

/// `model-match <a> <b>` — JSON `true` / `false` / `null`.
pub fn model_match_cli(a: &str, b: &str) -> Result<String> {
    serde_json::to_string(&models_match(a, b))
        .map_err(|e| crate::error::BridgeError::Io(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InterfaceInfo;
    #[test]
    fn classify_samsung_odin() {
        assert_eq!(classify_mode(0x04E8, 0x685D, &[]), "samsung-odin");
    }

    #[test]
    fn device_row_carries_mode_for_python() {
        // Regression: detect-merged rows previously had no `mode` field, so
        // every Python consumer keying on it (mtp.py, mtk.py, device_info.py,
        // GUI buckets) silently saw "" and mis-bucketed every device.
        let row = DeviceRow {
            key: "usb:04e8:685d@1:3".into(),
            label: "SAMSUNG Mobile USB".into(),
            transports: vec!["Download mode".into()],
            vid: 0x04E8,
            pid: 0x685D,
            bus: 1,
            address: 3,
            serial: None,
            is_adb: false,
            adb_state: None,
            usb_product: Some("SAMSUNG Mobile USB".into()),
            usb_manufacturer: Some("SAMSUNG".into()),
            model: None,
            brand: Some("SAMSUNG".into()),
            device_type: None,
            mode: "samsung-odin".into(),
        };
        let json = serde_json::to_string(&row).unwrap();
        assert!(
            json.contains(r#""mode":"samsung-odin""#),
            "row JSON: {json}"
        );
    }

    #[test]
    fn adb_extra_field_reads_model_and_skips_unknown() {
        let extra = "product:beyond1 model:SM_G973F device:beyond1 transport_id:1";
        assert_eq!(
            adb_extra_field(extra, "model").as_deref(),
            Some("SM_G973F")
        );
        assert_eq!(
            adb_extra_field(extra, "product").as_deref(),
            Some("beyond1")
        );
        assert_eq!(adb_extra_field("model:unknown device:x", "model"), None);
        assert_eq!(adb_extra_field("model: device:x", "model"), None);
        assert_eq!(adb_extra_field(extra, "missing"), None);
    }

    #[test]
    fn row_identity_prefers_the_adb_model_and_finds_the_brand() {
        // ADB strings carry the brand in `product:` even when the model code
        // itself (SM_G973F / KG6-GL) has no family word.
        let adb = AdbDevice {
            serial: "R58M123456A".into(),
            state: "device".into(),
            extra: "product:SAMSUNG Galaxy S23 model:SM_G973F device:SM_G973F".into(),
        };
        let (model, brand) = row_identity(None, Some(&adb));
        assert_eq!(model.as_deref(), Some("SM_G973F"));
        assert_eq!(brand.as_deref(), Some("SAMSUNG"));

        let tecno = AdbDevice {
            serial: "T123456789".into(),
            state: "device".into(),
            extra: "product:TECNO KG6 model:KG6-GL".into(),
        };
        let (model, brand) = row_identity(None, Some(&tecno));
        assert_eq!(model.as_deref(), Some("KG6-GL"));
        assert_eq!(brand.as_deref(), Some("TECNO"));

        // USB strings alone still give the brand, but never invent a model.
        let usb = crate::config::DeviceInfo {
            vid: 0x0E8D,
            pid: 0x2000,
            bus: 1,
            address: 2,
            product: Some("TECNO Mobile".into()),
            manufacturer: Some("TECNO".into()),
            serial: None,
            open_error: None,
            interfaces: Vec::new(),
            is_samsung: false,
            configs: 1,
            active_config: 1,
            device_class: 0,
            bcd_usb: 0x0200,
            bcd_device: 0x0100,
            device_speed: 3,
            port_numbers: "1-2".into(),
            max_packet_size0: 64,
            mode: "mediatek".into(),
        };
        let (model, brand) = row_identity(Some(&usb), None);
        assert_eq!(model, None);
        assert_eq!(brand.as_deref(), Some("TECNO"));

        // A stringless Samsung stage still names its brand through the VID.
        let mut samsung = usb.clone();
        samsung.vid = 0x04E8;
        samsung.product = None;
        samsung.manufacturer = None;
        let (model, brand) = row_identity(Some(&samsung), None);
        assert_eq!(model, None);
        assert_eq!(brand.as_deref(), Some("SAMSUNG"));
    }

    // ---- download-mode-device --------------------------------------------

    fn usb_dev(
        vid: u16,
        pid: u16,
        bus: u8,
        address: u8,
        serial: Option<&str>,
        ports: &str,
        interfaces: Vec<InterfaceInfo>,
    ) -> DeviceInfo {
        DeviceInfo {
            vid,
            pid,
            bus,
            address,
            product: Some("SAMSUNG Mobile USB".into()),
            manufacturer: Some("SAMSUNG".into()),
            serial: serial.map(|s| s.to_string()),
            open_error: None,
            interfaces,
            is_samsung: vid == SAMSUNG_VID,
            configs: 1,
            active_config: 1,
            device_class: 0,
            bcd_usb: 0x0200,
            bcd_device: 0x0100,
            device_speed: 3,
            port_numbers: ports.into(),
            max_packet_size0: 64,
            mode: "samsung-odin".into(),
        }
    }

    fn adb_iface() -> InterfaceInfo {
        InterfaceInfo {
            number: 1,
            class: 255,
            subclass: 66,
            protocol: 1,
            endpoints: Vec::new(),
        }
    }

    fn mass_storage_iface() -> InterfaceInfo {
        InterfaceInfo {
            number: 0,
            class: 8,
            subclass: 6,
            protocol: 0x50,
            endpoints: Vec::new(),
        }
    }

    #[test]
    fn odin_pid_is_not_enough_when_the_adb_interface_is_present() {
        // 04e8:685d is the normal-boot ADB composite on A14/A06-class phones:
        // the ADB interface must be absent for download mode.
        let adb_composite = usb_dev(
            SAMSUNG_VID,
            0x685d,
            1,
            4,
            Some("R58M123456A"),
            "1-2",
            vec![adb_iface()],
        );
        assert!(!is_download_mode_device(&adb_composite));
        assert!(select_download_mode_device(&[adb_composite.clone()], None).is_none());
        // A pinned key cannot force the ADB composite through either.
        assert!(select_download_mode_device(&[adb_composite], Some("adb:R58M123456A")).is_none());

        // The same PID without the ADB interface is a genuine download-mode device.
        let odin = usb_dev(
            SAMSUNG_VID,
            0x685d,
            1,
            5,
            None,
            "1-2",
            vec![mass_storage_iface()],
        );
        assert!(is_download_mode_device(&odin));
        assert!(select_download_mode_device(&[odin], None).is_some());
    }

    #[test]
    fn all_odin_pids_are_accepted_and_other_devices_rejected() {
        for pid in [0x6601, 0x685d, 0x68c3, 0x68ef, 0x4eee, 0x4eef] {
            let d = usb_dev(SAMSUNG_VID, pid, 1, 2, None, "1-2", Vec::new());
            assert!(is_download_mode_device(&d), "pid {pid:#06x}");
        }
        // Samsung MTP / normal-boot PID is not download mode.
        let mtp = usb_dev(SAMSUNG_VID, 0x6860, 1, 2, None, "1-2", Vec::new());
        assert!(!is_download_mode_device(&mtp));
        // Same PID under another vendor (e.g. MediaTek BROM 0e8d:0003) is not Samsung.
        let mtk = usb_dev(0x0E8D, 0x0003, 1, 2, None, "1-2", Vec::new());
        assert!(!is_download_mode_device(&mtk));
    }

    #[test]
    fn download_mode_device_key_selection() {
        let first = usb_dev(
            SAMSUNG_VID,
            0x685d,
            1,
            3,
            Some("R58M000001A"),
            "1-2",
            vec![],
        );
        let second = usb_dev(SAMSUNG_VID, 0x68c3, 2, 7, None, "1-3.4", vec![]);
        let devices = vec![first, second];

        // Default = first match.
        assert_eq!(
            select_download_mode_device(&devices, None).unwrap().pid,
            0x68c3 ^ 0x68c3 ^ 0x685d
        );
        // Serial key, with or without the canonical `adb:` prefix.
        assert_eq!(
            select_download_mode_device(&devices, Some("adb:R58M000001A"))
                .unwrap()
                .pid,
            0x685d
        );
        assert_eq!(
            select_download_mode_device(&devices, Some("R58M000001A"))
                .unwrap()
                .pid,
            0x685d
        );
        // Stable USB port path.
        assert_eq!(
            select_download_mode_device(&devices, Some("usb:1-3.4"))
                .unwrap()
                .pid,
            0x68c3
        );
        // Volatile vid:pid@bus:addr (canonical and bare forms).
        assert_eq!(
            select_download_mode_device(&devices, Some("usb:04e8:68c3@2:7"))
                .unwrap()
                .bus,
            2
        );
        assert_eq!(
            select_download_mode_device(&devices, Some("04e8:68c3@2:7"))
                .unwrap()
                .address,
            7
        );
        // Unknown key never falls back to first-match.
        assert!(select_download_mode_device(&devices, Some("usb:9-9")).is_none());
        assert!(select_download_mode_device(&devices, Some("adb:NOPE")).is_none());
        // Blank key behaves like no key (first match).
        assert_eq!(
            select_download_mode_device(&devices, Some("  "))
                .unwrap()
                .pid,
            0x685d
        );
    }

    #[test]
    fn download_mode_device_cli_json_is_null_or_device() {
        let empty: Vec<DeviceInfo> = Vec::new();
        assert_eq!(download_mode_device_from(&empty, None).unwrap(), "null");

        let dev = usb_dev(SAMSUNG_VID, 0x685d, 1, 3, Some("R58M000001A"), "1-2", vec![]);
        let out = download_mode_device_from(&[dev], None).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["vid"], 0x04E8);
        assert_eq!(parsed["pid"], 0x685D);
        assert_eq!(parsed["bus"], 1);
        assert_eq!(parsed["address"], 3);
        assert_eq!(parsed["serial"], "R58M000001A");

        // An ADB composite serializes as null (excluded), never as a device.
        let composite = usb_dev(
            SAMSUNG_VID,
            0x685d,
            1,
            4,
            Some("R58M000001A"),
            "1-2",
            vec![adb_iface()],
        );
        assert_eq!(
            download_mode_device_from(&[composite], Some("adb:R58M000001A")).unwrap(),
            "null"
        );
    }

    // ---- firmware-model --------------------------------------------------

    #[test]
    fn firmware_model_extracts_samsung_tokens() {
        assert_eq!(
            firmware_model_from_name("AP_SM-A145P_AP_A145PXXU1CXG1_factory.tar.md5"),
            "SM-A145P"
        );
        assert_eq!(
            firmware_model_from_name("AP_A145PXXSCDZE3_AP_A145PXXSCDZE3_factory.tar"),
            "A145P"
        );
        assert_eq!(
            firmware_model_from_name("CSC_OJM_A145POJMCDZE3_factory.tar.md5"),
            "A145P"
        );
        assert_eq!(firmware_model_from_name("BL_SM-A145F_A145FXXU1CXG1.tar"), "SM-A145F");
        assert_eq!(firmware_model_from_name("SM-A145P"), "SM-A145P");
        assert_eq!(firmware_model_from_name("A145P"), "A145P");
        // Second `SM-` prefix: the first fails the token check, the next wins.
        assert_eq!(firmware_model_from_name("SM_SM-A145P_x"), "SM-A145P");
    }

    #[test]
    fn firmware_model_rejects_non_tokens() {
        // Trailing digit makes the token invalid.
        assert_eq!(firmware_model_from_name("MQB110285214"), "");
        assert_eq!(firmware_model_from_name("AP_B1102_x"), "");
        assert_eq!(firmware_model_from_name("AP_SM-A1450_x"), "");
        // Combo PIT labels and vendor names are not device models.
        assert_eq!(firmware_model_from_name("COM_TAR2MTK6765"), "");
        assert_eq!(firmware_model_from_name("GT-I9300_stock"), "");
        // Lowercase never matches `[A-Z]`.
        assert_eq!(firmware_model_from_name("ap_a145p_xx"), "");
        assert_eq!(firmware_model_from_name(""), "");
    }

    #[test]
    fn firmware_model_cli_emits_json_string() {
        assert_eq!(
            firmware_model_cli("AP_A145PXXSCDZE3_x").unwrap(),
            "\"A145P\""
        );
        assert_eq!(firmware_model_cli("generic.bin").unwrap(), "\"\"");
    }

    // ---- model-match -----------------------------------------------------

    #[test]
    fn normalize_model_strips_sm_prefix_and_punctuation() {
        assert_eq!(normalize_model("SM-A145P"), "A145P");
        assert_eq!(normalize_model("sm_a145p"), "A145P");
        assert_eq!(normalize_model(" SM-A145P "), "A145P");
        assert_eq!(normalize_model("COM_TAR2MTK6765"), "COMTAR2MTK6765");
    }

    #[test]
    fn models_match_comparison_and_unverifiable_rules() {
        assert_eq!(models_match("SM-A145P", "a145p"), Some(true));
        assert_eq!(models_match("SM-A145P", "SM-A145P"), Some(true));
        assert_eq!(models_match("SM-A145P", "SM-A145F"), Some(false));
        // Combo PIT labels / empty strings are unverifiable (None, not false).
        assert_eq!(models_match("COM_TAR2MTK6765", "A145P"), None);
        assert_eq!(models_match("SM-A145P", "COM_TAR2MTK6765"), None);
        assert_eq!(models_match("", "A145P"), None);
        assert_eq!(models_match("A145P", ""), None);
        // `[A-Z]\d{3}[A-Z0-9]` allows a trailing digit.
        assert_eq!(models_match("A1450", "a1450"), Some(true));
        // Too long / wrong shape is not a device model.
        assert_eq!(models_match("A145PX", "A145PX"), None);
    }

    #[test]
    fn model_match_cli_emits_json_bool_or_null() {
        assert_eq!(model_match_cli("SM-A145P", "A145P").unwrap(), "true");
        assert_eq!(model_match_cli("SM-A145P", "A145F").unwrap(), "false");
        assert_eq!(model_match_cli("COM_TAR2MTK6765", "A145P").unwrap(), "null");
    }
}
