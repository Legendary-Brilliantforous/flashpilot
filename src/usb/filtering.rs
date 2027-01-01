//! USB device filtering and USB↔ADB merging.
//!
//! Moves the Python device filtering/merging logic (from `python/core/devices.py`)
//! into Rust for deterministic, efficient classification of phones vs. peripherals
//! and stable device identity generation.
//!
//! This is a library-style API module: several `pub` items (`classify_mode`,
//! `detect_merged`, `merge_devices`, `FilterCriteria`, ...) are the Python-facing
//! surface and are not all referenced from the bridge binary's CLI path yet.
#![allow(dead_code)]

use crate::config::{DeviceInfo, InterfaceInfo};
use crate::error::{BridgeError, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Known phone vendor IDs (mirrors python/core/devices.py `KNOWN_PHONE_VIDS`)
const KNOWN_PHONE_VIDS: &[u16] = &[
    0x04E8, // Samsung
    0x05C6, // Qualcomm
    0x0E8D, // MediaTek
    0x1782, // Spreadtrum/UNISOC
    0x18D1, // Google
    0x05AC, // Apple
];

/// MTK vendor IDs: the main 0x0E8D plus the OEM VIDs under which an MTK
/// preloader/BROM re-enumerates. Defined once in `crate::mtk::MTK_OEM_VIDS`
/// so filtering, classification and transport mapping cannot drift apart.

/// Generic Android vendor IDs (mirrors `ANDROID_GENERIC_VIDS`)
const ANDROID_GENERIC_VIDS: &[u16] = &[
    0x18D1, // Google
    0x0BB4, // HTC
    0x2717, // Xiaomi
    0x2A70, // Xiaomi
    0x12D1, // Huawei
    0x22D9, // ZTE
    0x2AE5, // OnePlus
    0x22B8, // Motorola
];

/// Keywords in product/manufacturer that indicate a phone
const PHONE_NAME_KEYWORDS: &[&str] = &[
    "android",
    "phone",
    "tecno",
    "infinix",
    "itel",
    "xiaomi",
    "redmi",
    "oppo",
    "vivo",
    "oneplus",
    "realme",
    "pixel",
    "nexus",
    "motorola",
    "lenovo",
    "huawei",
    "honor",
    "asus",
    "transsion",
    "spark",
    "smartphone",
];

/// ADB device info (from `adb devices -l` output)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    #[serde(default)]
    pub extra: String,
}

/// Parse one `SERIAL\tstate extras` row (the `adb-devices` line contract)
/// into an `AdbDevice`. Returns None for blank/malformed rows.
///
/// NOTE: `devices_json` emits a JSON array of these STRINGS, not objects —
/// deserializing that array as `Vec<AdbDevice>` fails and silently yields
/// an empty vec (killing the USB↔ADB merge, row `adb_state`, and standalone
/// ADB rows). Always parse through here.
pub fn parse_adb_line(line: &str) -> Option<AdbDevice> {
    let mut parts = line.split_whitespace();
    let serial = parts.next()?;
    let state = parts.next()?;
    if serial.is_empty() || state.is_empty() {
        return None;
    }
    let extra: Vec<&str> = parts.collect();
    Some(AdbDevice {
        serial: serial.to_string(),
        state: state.to_string(),
        extra: extra.join(" "),
    })
}

/// Parse a JSON array of `adb-devices` row strings (tolerates a JSON array
/// of objects too, for forward compatibility).
pub fn parse_adb_rows(json: &str) -> Vec<AdbDevice> {
    let value: serde_json::Value = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    match value {
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                serde_json::Value::String(s) => parse_adb_line(s),
                serde_json::Value::Object(_) => serde_json::from_value(item.clone()).ok(),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Merged USB + ADB device entry with stable key and transports
#[derive(Debug, Clone, Serialize)]
pub struct MergedDeviceInfo {
    pub key: String,
    pub label: String,
    pub transports: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usb: Option<DeviceInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adb: Option<AdbDevice>,
}

/// Parse a `key:value` field from an `adb devices -l` extras string, e.g.
/// `... product:beyond1 model:SM_G973F device:beyond1 transport_id:1`.
/// Values are returned verbatim; `unknown`/empty is treated as absent.
pub fn adb_extra_field(extra: &str, key: &str) -> Option<String> {
    let needle = format!("{key}:");
    extra
        .split_whitespace()
        .find_map(|token| token.strip_prefix(&needle))
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("unknown"))
        .map(str::to_string)
}

/// Brand tokens derived from USB/ADB strings. Order matters (first match wins).
pub const BRAND_TOKENS: &[(&str, &str)] = &[
    ("samsung", "SAMSUNG"),
    ("tecno", "TECNO"),
    ("infinix", "INFINIX"),
    ("itel", "ITEL"),
    ("oppo", "OPPO"),
    ("vivo", "VIVO"),
    ("redmi", "REDMI"),
    ("xiaomi", "XIAOMI"),
    ("realme", "REALME"),
    ("oneplus", "ONEPLUS"),
    ("motorola", "MOTOROLA"),
    ("nokia", "NOKIA"),
    ("honor", "HONOR"),
    ("huawei", "HUAWEI"),
    ("google", "GOOGLE"),
    ("pixel", "GOOGLE"),
    ("lg electronics", "LG"),
    ("lge", "LG"),
    ("sony", "SONY"),
    ("transsion", "TRANSSION"),
];

/// Best-effort brand family from USB manufacturer/product or an ADB model
/// string. Returns an uppercase display token, never a guessed model.
pub fn brand_hint(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    BRAND_TOKENS
        .iter()
        .find(|(needle, _)| lower.contains(needle))
        .map(|(_, brand)| (*brand).to_string())
}

/// OEM vendor IDs that ARE the brand (no chip vendor here): Samsung's VID
/// is always Samsung hardware, Apple's is always Apple hardware. Chip
/// vendors (MediaTek/Qualcomm) are deliberately absent — their VIDs say
/// nothing about the phone brand.
pub const VID_BRANDS: &[(u16, &str)] = &[(0x04E8, "SAMSUNG"), (0x05AC, "APPLE")];

/// Brand family from the USB vendor ID — used when the device exposes no
/// usable strings (a bare Samsung Odin/BROM stage).
pub fn brand_from_vid(vid: u16) -> Option<String> {
    VID_BRANDS
        .iter()
        .find(|(known, _)| *known == vid)
        .map(|(_, brand)| (*brand).to_string())
}

/// Normalize a serial number string (filter noise like "null", "?", etc.)
pub fn normalize_serial(s: Option<&str>) -> String {
    let s = (s.unwrap_or("")).trim();
    if s.is_empty() || matches!(s.to_lowercase().as_str(), "null" | "none" | "unknown" | "?") {
        return String::new();
    }
    s.to_string()
}

/// Test if a USB device is plausibly a phone/tablet (not a hub, keyboard, etc.)
pub fn is_phone(d: &DeviceInfo) -> bool {
    if KNOWN_PHONE_VIDS.contains(&d.vid) {
        return true;
    }

    // MTK OEM VIDs (plus the main 0x0E8D): a bare preloader/BROM stage
    // (no interfaces, no strings) is still captured.
    if crate::mtk::is_mtk_vid(d.vid) {
        return true;
    }

    if d.interfaces
        .iter()
        .any(|i| i.class == 255 && i.subclass == 66)
    {
        return true;
    }

    if d.interfaces.iter().any(|i| i.class == 6) {
        return true;
    }

    if ANDROID_GENERIC_VIDS.contains(&d.vid) {
        return true;
    }

    let prod_lower = d
        .product
        .as_ref()
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    let mfr_lower = d
        .manufacturer
        .as_ref()
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    for keyword in PHONE_NAME_KEYWORDS {
        if prod_lower.contains(keyword) || mfr_lower.contains(keyword) {
            return true;
        }
    }

    false
}

/// Generate a stable device key from USB and/or ADB info
///
/// Priority: ADB serial > USB serial > USB port numbers > volatile bus:addr.
pub fn device_key(usb: Option<&DeviceInfo>, adb: Option<&AdbDevice>) -> String {
    if let Some(adb) = adb {
        let serial = normalize_serial(Some(&adb.serial));
        if !serial.is_empty() {
            return format!("adb:{}", serial);
        }
    }

    if let Some(usb) = usb {
        if let Some(serial) = &usb.serial {
            let normalized = normalize_serial(Some(serial));
            if !normalized.is_empty() {
                return format!("adb:{}", normalized);
            }
        }

        if !usb.port_numbers.is_empty() {
            return format!("usb:{}", usb.port_numbers);
        }

        return format!(
            "usb:{:04x}:{:04x}@{}:{}",
            usb.vid, usb.pid, usb.bus, usb.address
        );
    }

    String::new()
}

/// Compute transport modes for a device (job modes the UI can use)
pub fn compute_transports(usb: &DeviceInfo, adb_serials: &HashSet<String>) -> Vec<String> {
    let mut transports = Vec::new();
    let vid = usb.vid;
    let pid = usb.pid;

    // vendor(66) subclass 66: protocol 1 = ADB, protocol 3 = FASTBOOT. The
    // blanket check conflated them — a fastboot composite (255/66/3) was
    // labeled ADB, and the fastboot transports never surfaced.
    let has_adb_iface = usb
        .interfaces
        .iter()
        .any(|i| i.class == 255 && i.subclass == 66 && i.protocol == 1);
    let has_fastboot_iface = usb
        .interfaces
        .iter()
        .any(|i| i.class == 255 && i.subclass == 66 && i.protocol == 3);

    // Apple devices use their own USB/usbmuxd/lockdown protocol. Never treat
    // an Apple still-image/interface descriptor (or an accidental vendor
    // interface) as Android ADB, MTP, or fastboot.
    if vid == 0x05AC {
        transports.push("USB".to_string());
    } else {
        if has_fastboot_iface {
            transports.push("FASTBOOT".to_string());
        }
        if has_adb_iface {
            transports.push("ADB".to_string());
        }
    }

    if vid == 0x05AC {
        // handled above; no Android transport inference below
    } else if vid == 0x04E8 {
        if crate::usb::SAMSUNG_ODIN_PIDS.contains(&pid) && !has_adb_iface {
            transports.push("Download mode".to_string());
        } else if crate::usb::SAMSUNG_ADB_PIDS.contains(&pid) && !has_adb_iface {
            // ADB composites that don't expose the 255/66/1 descriptor.
            transports.push("ADB".to_string());
        } else if pid == 0x6860 || transports.is_empty() {
            transports.push("MTP".to_string());
        }

        if let Some(serial) = &usb.serial {
            let normalized = normalize_serial(Some(serial));
            if !normalized.is_empty() && adb_serials.contains(&normalized) && !has_adb_iface {
                transports.push("ADB".to_string());
            }
        }
    } else if crate::mtk::is_mtk_vid(vid) {
        // Stage comes from the MTK PID table (BROM / preloader / DA /
        // mtk-adb), not from a hardcoded pid list — one source of truth in
        // `crate::mtk::boot_stage_for`, which also covers the preloader VCOM
        // and OEM-variant family. OEM VIDs (0x0FCE/0x1004/0x22D9/0x9BB5)
        // are treated exactly like 0x0E8D here.
        let stage = crate::mtk::boot_stage_for(pid).0;
        if stage == "brom" {
            transports.push("MTK BROM".to_string());
        } else if stage == "preloader" || stage == "da" {
            transports.push("MTK".to_string());
        }
    } else if vid == 0x05C6 && crate::qualcomm::sahara::QCOM_DIAG_PIDS.contains(&pid) {
        // Documented/observed DIAG composites (9006, 9026) - DIAG flows,
        // never a Sahara hello.
        transports.push("DIAG".to_string());
    } else if vid == 0x05C6 && crate::qualcomm::sahara::QCOM_EDL_PIDS.contains(&pid) {
        // The Sahara/EDL family: 0x9008 (EDL), 0x900E, 0x901D, ... — one
        // entry per mode table.
        transports.push("EDL".to_string());
    } else if vid == 0x05C6 && crate::qualcomm::sahara::QCOM_ALL_PIDS.contains(&pid) {
        // Qualcomm diag/modem PIDs outside the EDL family (0x9091 DIAG ...).
        transports.push("DIAG".to_string());
    } else if vid == 0x18D1 {
        // FASTBOOT only when the gadget proves it: known fastboot PIDs
        // (the 255/66/3 interface is already pushed above). An ADB-mode
        // Pixel must not also offer FASTBOOT; MTP-only falls through to
        // the MTP/USB bottom logic below.
        if (pid == 0x4EE0 || pid == 0xD00D) && !has_adb_iface {
            let fb = "FASTBOOT".to_string();
            if !transports.contains(&fb) {
                transports.push(fb);
            }
        }
    } else if vid == 0x1782 {
        transports.push("SPD".to_string());
    }

    if transports.is_empty() {
        // A non-Apple device with an actual MTP/still-image interface (class
        // 6) IS a media-transfer phone (e.g. a Tecno in normal boot
        // 0e8d:2008). Apple devices are handled before this fallback and use
        // usbmuxd/lockdown, never Android MTP.
        if vid != 0x05AC && usb.interfaces.iter().any(|i| i.class == 6) {
            transports.push("MTP".to_string());
        } else {
            transports.push("USB".to_string());
        }
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for t in transports {
        if !seen.contains(&t) {
            seen.insert(t.clone());
            out.push(t);
        }
    }

    out
}

/// Compute a short human-readable label: product + serial + VID:PID
pub fn compute_label(usb: &DeviceInfo, _adb_state_by_serial: &HashSet<String>) -> String {
    let mfr = usb.manufacturer.as_ref().map(|s| s.trim()).unwrap_or("");
    let prod = usb.product.as_ref().map(|s| s.trim()).unwrap_or("");
    let name = if !prod.is_empty() {
        prod
    } else if !mfr.is_empty() {
        mfr
    } else {
        "USB device"
    };

    let mut bits = vec![name.to_string()];

    if let Some(serial) = &usb.serial {
        let normalized = normalize_serial(Some(serial));
        if !normalized.is_empty() {
            bits.push(normalized);
        }
    }

    bits.push(format!("{:04x}:{:04x}", usb.vid, usb.pid));

    bits.join(" · ")
}

/// Alias kept for callers that used `device_label` naming.
pub fn device_label(usb: &DeviceInfo, adb_state_by_serial: &HashSet<String>) -> String {
    compute_label(usb, adb_state_by_serial)
}

/// Check if a PID is in the Samsung Odin download-mode list
fn is_samsung_odin_pid(pid: u16) -> bool {
    matches!(pid, 0x6601 | 0x685d | 0x68c3 | 0x68ef | 0x4eee | 0x4eef)
}

/// Filter USB devices to only phones (rejects hubs, keyboards, etc.)
pub fn filter_phones(devices: &[DeviceInfo]) -> Vec<DeviceInfo> {
    devices.iter().filter(|d| is_phone(d)).cloned().collect()
}

/// Merge USB device list and ADB device list into unified rows
pub fn merge_devices(
    usb_devices: &[DeviceInfo],
    adb_devices: &[AdbDevice],
) -> Vec<MergedDeviceInfo> {
    let mut rows = Vec::new();
    let mut claimed_adb = HashSet::new();

    let mut adb_by_serial = std::collections::HashMap::new();
    for adb in adb_devices {
        let serial = normalize_serial(Some(&adb.serial));
        if !serial.is_empty() {
            adb_by_serial.insert(serial, adb.clone());
        }
    }

    let adb_serials: HashSet<String> = adb_by_serial.keys().cloned().collect();

    for usb in usb_devices {
        if !is_phone(usb) {
            continue;
        }

        let usb_serial = usb.serial.as_ref().and_then(|s| {
            let norm = normalize_serial(Some(s));
            if norm.is_empty() {
                None
            } else {
                Some(norm)
            }
        });

        let adb_match = usb_serial
            .as_ref()
            .and_then(|s| adb_by_serial.get(s).cloned());

        if let Some(ref serial) = usb_serial {
            if adb_by_serial.contains_key(serial) {
                claimed_adb.insert(serial.clone());
            }
        }

        let key = device_key(Some(usb), adb_match.as_ref());
        let transports = compute_transports(usb, &adb_serials);
        let label = compute_label(usb, &adb_serials);

        rows.push(MergedDeviceInfo {
            key,
            label,
            transports,
            usb: Some(usb.clone()),
            adb: adb_match,
        });
    }

    for adb in adb_devices {
        let serial = normalize_serial(Some(&adb.serial));
        if serial.is_empty() || claimed_adb.contains(&serial) {
            continue;
        }

        let key = format!("adb:{}", serial);
        rows.push(MergedDeviceInfo {
            key,
            label: format!("{} [{}]", serial, adb.state),
            transports: vec!["ADB".to_string()],
            usb: None,
            adb: Some(adb.clone()),
        });
    }

    rows
}

/// Filter criteria for device detection
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FilterCriteria {
    pub require_serial: bool,
    pub min_interfaces: usize,
    pub vendor_ids: Option<Vec<u16>>,
}

/// Classify device mode from VID/PID and interfaces (Python-compatible mode strings)
pub fn classify_mode(vid: u16, pid: u16, interfaces: &[InterfaceInfo]) -> String {
    let has_adb_iface = interfaces
        .iter()
        .any(|i| i.class == 255 && i.subclass == 66 && i.protocol == 1);

    match vid {
        0x04E8 => {
            if crate::usb::SAMSUNG_ODIN_PIDS.contains(&pid) && !has_adb_iface {
                return "samsung-odin".to_string();
            }
            // 0x685c is a normal-boot Samsung MTP/mass-storage PID, not a
            // BootROM. Samsung MediaTek BROMs enumerate under MediaTek VIDs
            // (0x0e8d:0003 / 0x0e8d:2000), handled by the MTK arms below.
            if pid == 0x6860 || pid == 0x685C {
                return "android-mtp".to_string();
            }
            if has_adb_iface {
                return "android-adb".to_string();
            }
            if interfaces.iter().any(|i| i.class == 3) {
                return "samsung-hid".to_string();
            }
            "samsung".to_string()
        }
        vid if vid != crate::mtk::MTK_VID
            && crate::mtk::is_mtk_vid(vid)
            && crate::mtk::boot_stage_for(pid).0 != "other" =>
        {
            // OEM-VID MediaTek stage (0x0FCE / 0x1004 / 0x22D9 / 0x9BB5):
            // classify via the same PID table as 0x0E8D, but only claim MTK
            // when the PID proves a stage — an OEM VID in normal Android mode
            // must still fall through to the generic ADB/MTP arms below.
            match crate::mtk::boot_stage_for(pid).0 {
                "brom" => "mediatek-brom".to_string(),
                "preloader" => "mediatek-preloader".to_string(),
                "da" => "mediatek-da".to_string(),
                _ => "mediatek".to_string(),
            }
        }
        0x0E8D => {
            // Stage-aware MTK classification via the single PID table in
            // `crate::mtk::boot_stage_for` (BROM / preloader / DA / mtk-adb).
            let stage = crate::mtk::boot_stage_for(pid).0;
            if stage == "brom" {
                "mediatek-brom".to_string()
            } else if stage == "preloader" {
                "mediatek-preloader".to_string()
            } else if stage == "da" {
                "mediatek-da".to_string()
            } else {
                // mtk-adb composites and unknown MTK PIDs stay coarse
                // ("mediatek") — the GUI re-checks interfaces for the rest.
                "mediatek".to_string()
            }
        }
        0x05C6 if crate::qualcomm::sahara::QCOM_DIAG_PIDS.contains(&pid) => {
            "qualcomm-diag".to_string()
        }
        0x05C6 if crate::qualcomm::sahara::QCOM_EDL_PIDS.contains(&pid) => {
            "qualcomm-edl".to_string()
        }
        0x05C6 if crate::qualcomm::sahara::QCOM_ALL_PIDS.contains(&pid) => {
            "qualcomm-diag".to_string()
        }
        0x18D1 if pid == 0x4EE0 || pid == 0xD00D => "fastboot".to_string(),
        0x18D1 => {
            // ADB-mode Pixels must not read as fastboot (mirrors the
            // compute_transports FASTBOOT PID gate above).
            if has_adb_iface {
                return "android-adb".to_string();
            }
            if interfaces.iter().any(|i| i.class == 6) {
                return "android-mtp".to_string();
            }
            "google".to_string()
        }
        0x1782 => "spd".to_string(),
        0x2207 => "rockchip".to_string(),
        0x05AC => "apple".to_string(),
        0x22B8 => {
            if has_adb_iface {
                return "motorola-adb".to_string();
            }
            if interfaces.iter().any(|i| i.class == 6) {
                return "motorola-mtp".to_string();
            }
            "motorola".to_string()
        }
        _ if has_adb_iface => "android-adb".to_string(),
        _ if interfaces.iter().any(|i| i.class == 6) => "android-mtp".to_string(),
        _ => "other".to_string(),
    }
}

/// Detect and merge USB + ADB devices in one call, emitting JSON rows.
pub fn detect_merged(criteria: Option<&FilterCriteria>) -> Result<String> {
    let vid_filter = criteria
        .and_then(|c| c.vendor_ids.as_ref())
        .and_then(|v| v.first().copied());

    let usb_devices = crate::usb::collect_devices(vid_filter)?;
    let phones = filter_phones(&usb_devices);

    let adb_json = crate::adb::devices_json_no_probe().unwrap_or_else(|_| "[]".to_string());
    let adb_devices: Vec<AdbDevice> = parse_adb_rows(&adb_json);

    let rows = merge_devices(&phones, &adb_devices);

    serde_json::to_string_pretty(&rows).map_err(|e| BridgeError::Io(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(
        vid: u16,
        pid: u16,
        product: Option<&str>,
        interfaces: Vec<InterfaceInfo>,
    ) -> DeviceInfo {
        DeviceInfo {
            vid,
            pid,
            bus: 1,
            address: 3,
            product: product.map(|s| s.to_string()),
            manufacturer: None,
            serial: None,
            open_error: None,
            interfaces,
            is_samsung: vid == 0x04E8,
            configs: 1,
            active_config: 0,
            device_class: 0,
            bcd_usb: 0x0200,
            bcd_device: 0x0100,
            device_speed: 3,
            port_numbers: String::new(),
            max_packet_size0: 64,
            mode: "other".to_string(),
        }
    }

    #[test]
    fn normalize_serial_noise_and_valid() {
        assert_eq!(normalize_serial(None), "");
        assert_eq!(normalize_serial(Some("null")), "");
        assert_eq!(normalize_serial(Some("  ABC123  ")), "ABC123");
    }

    #[test]
    fn is_phone_rejects_hub_accepts_samsung() {
        assert!(is_phone(&dev(0x04E8, 0x685D, None, vec![])));
        assert!(!is_phone(&dev(0x9999, 0x9999, Some("USB Hub"), vec![])));
    }

    #[test]
    fn device_key_prefers_serial_then_ports() {
        let mut d = dev(0x04E8, 0x685D, None, vec![]);
        d.serial = Some("ABC123".to_string());
        assert_eq!(device_key(Some(&d), None), "adb:ABC123");

        let mut d2 = dev(0x04E8, 0x685D, None, vec![]);
        d2.port_numbers = "1-2-3".to_string();
        assert_eq!(device_key(Some(&d2), None), "usb:1-2-3");
    }

    #[test]
    fn compute_transports_apple_never_infers_android_mtp_or_adb() {
        let ipod = dev(
            0x05AC,
            0x1222,
            Some("iPod"),
            vec![InterfaceInfo {
                number: 0,
                class: 6,
                subclass: 1,
                protocol: 1,
                endpoints: vec![],
            }],
        );
        let serials = HashSet::new();
        assert_eq!(compute_transports(&ipod, &serials), vec!["USB"]);
        assert_eq!(classify_mode(0x05AC, 0x1222, &ipod.interfaces), "apple");

        let iphone_adb_shape = dev(
            0x05AC,
            0x1222,
            Some("iPhone"),
            vec![InterfaceInfo {
                number: 0,
                class: 255,
                subclass: 66,
                protocol: 1,
                endpoints: vec![],
            }],
        );
        assert_eq!(compute_transports(&iphone_adb_shape, &serials), vec!["USB"]);
    }

    #[test]
    fn classify_mode_samsung_odin_and_mtk_brom() {
        assert_eq!(classify_mode(0x04E8, 0x685D, &[]), "samsung-odin");
        // 0x685c is normal-boot MTP, never a Samsung BootROM. Samsung MTK
        // BROM/preloader phones enumerate under the MediaTek VIDs.
        assert_eq!(classify_mode(0x04E8, 0x685C, &[]), "android-mtp");
        assert_eq!(classify_mode(0x0E8D, 0x0003, &[]), "mediatek-brom");
        assert_eq!(classify_mode(0x0E8D, 0x2000, &[]), "mediatek-preloader");
        // Preloader USB-VCOM variant + OEM preloader family are preloader.
        assert_eq!(classify_mode(0x0E8D, 0x2001, &[]), "mediatek-preloader");
        assert_eq!(classify_mode(0x0E8D, 0xf200, &[]), "mediatek-preloader");
        // Normal-boot MTK ADB composites stay coarse mediatek.
        assert_eq!(classify_mode(0x0E8D, 0x0a0a, &[]), "mediatek");
        assert_eq!(classify_mode(0x05C6, 0x9008, &[]), "qualcomm-edl");
    }

    #[test]
    fn classify_mode_oem_vid_mtk_stages() {
        // OEM VIDs classify through the same MTK PID table as 0x0E8D.
        assert_eq!(classify_mode(0x1004, 0x0003, &[]), "mediatek-brom");
        assert_eq!(classify_mode(0x0FCE, 0x2000, &[]), "mediatek-preloader");
        assert_eq!(classify_mode(0x22D9, 0x0004, &[]), "mediatek-da");
        assert_eq!(classify_mode(0x9BB5, 0x2001, &[]), "mediatek-preloader");
        // An OEM VID in normal Android mode must not be claimed as MTK:
        // it falls through to the generic classifier.
        assert_eq!(classify_mode(0x22D9, 0x1234, &[]), "other");
    }

    #[test]
    fn classify_mode_qualcomm_edl_family_and_diag() {
        // True EDL (Sahara): 9008 + 900E.
        assert_eq!(classify_mode(0x05C6, 0x9008, &[]), "qualcomm-edl");
        assert_eq!(classify_mode(0x05C6, 0x900E, &[]), "qualcomm-edl");
        // Documented/observed DIAG composites stay diag, never EDL:
        // 9006 is "HS-USB Diagnostics 9006", 9026 enumerates diag+modem+MS.
        assert_eq!(classify_mode(0x05C6, 0x9006, &[]), "qualcomm-diag");
        assert_eq!(classify_mode(0x05C6, 0x9026, &[]), "qualcomm-diag");
        // Diag PIDs outside the EDL family stay diag, not edl.
        assert_eq!(classify_mode(0x05C6, 0x9091, &[]), "qualcomm-diag");
        // Unknown Qualcomm PIDs fall to classify_mode's generic "other".
        assert_eq!(classify_mode(0x05C6, 0x1234, &[]), "other");
    }

    #[test]
    fn compute_transports_qualcomm_edl_and_diag() {
        // 9008/900E → EDL; 9006/9026 (Diag family) → DIAG so the DIAG
        // flows are offered and no Sahara hello is attempted; plain DIAG
        // pids → DIAG.
        let adb: HashSet<String> = HashSet::new();
        assert_eq!(
            compute_transports(&dev(0x05C6, 0x9008, None, vec![]), &adb),
            vec!["EDL".to_string()]
        );
        assert_eq!(
            compute_transports(&dev(0x05C6, 0x900E, None, vec![]), &adb),
            vec!["EDL".to_string()]
        );
        assert_eq!(
            compute_transports(&dev(0x05C6, 0x9006, None, vec![]), &adb),
            vec!["DIAG".to_string()]
        );
        assert_eq!(
            compute_transports(&dev(0x05C6, 0x9026, None, vec![]), &adb),
            vec!["DIAG".to_string()]
        );
        assert_eq!(
            compute_transports(&dev(0x05C6, 0x9091, None, vec![]), &adb),
            vec!["DIAG".to_string()]
        );
    }

    #[test]
    fn compute_transports_pixel_adb_has_no_fastboot() {
        // A Pixel in normal ADB mode must not offer FASTBOOT (the old
        // blanket 18D1 arm lit fastboot actions on ADB-mode phones).
        let adb: HashSet<String> = HashSet::new();
        let pixel_adb = dev(
            0x18D1,
            0x4EE7,
            None,
            vec![InterfaceInfo {
                number: 0,
                class: 255,
                subclass: 66,
                protocol: 1,
                endpoints: vec![],
            }],
        );
        let t = compute_transports(&pixel_adb, &adb);
        assert!(t.contains(&"ADB".to_string()));
        assert!(!t.contains(&"FASTBOOT".to_string()));
        // Real fastboot gadget (PID + 255/66/3) still offers FASTBOOT.
        let pixel_fb = dev(
            0x18D1,
            0x4EE0,
            None,
            vec![InterfaceInfo {
                number: 0,
                class: 255,
                subclass: 66,
                protocol: 3,
                endpoints: vec![],
            }],
        );
        assert_eq!(
            compute_transports(&pixel_fb, &adb),
            vec!["FASTBOOT".to_string()]
        );
    }

    #[test]
    fn compute_transports_samsung_adb_composite_without_iface() {
        // Samsung debug composites (685E/68A3/6868) expose ADB even when
        // the 255/66/1 descriptor is absent.
        let adb: HashSet<String> = HashSet::new();
        for pid in [0x685Eu16, 0x68A3, 0x6868] {
            let t = compute_transports(&dev(0x04E8, pid, None, vec![]), &adb);
            assert!(t.contains(&"ADB".to_string()), "pid {pid:04x}: {t:?}");
        }
    }

    #[test]
    fn compute_transports_samsung_685c_is_normal_mtp_not_brom() {
        // 0x685c is a normal-boot Samsung MTP/mass-storage PID. It must
        // never offer a fake "Samsung BROM" transport; with an ADB
        // descriptor it is ADB, otherwise MTP.
        let adb: HashSet<String> = HashSet::new();
        assert_eq!(
            compute_transports(&dev(0x04E8, 0x685C, None, vec![]), &adb),
            vec!["MTP".to_string()]
        );
        let with_adb = dev(
            0x04E8,
            0x685C,
            None,
            vec![InterfaceInfo {
                number: 0,
                class: 255,
                subclass: 66,
                protocol: 1,
                endpoints: vec![],
            }],
        );
        assert_eq!(
            compute_transports(&with_adb, &adb),
            vec!["ADB".to_string()]
        );
    }

    #[test]
    fn is_phone_captures_bare_flashing_stages() {
        // Parity with commercial suites: a bare preloader/BROM/diag stage
        // (no interfaces, no strings) on phone-chip silicon is captured,
        // never dropped.
        assert!(is_phone(&dev(0x0E8D, 0x2000, None, vec![]))); // MTK preloader
        assert!(is_phone(&dev(0x0E8D, 0x0003, None, vec![]))); // MTK BROM
        assert!(is_phone(&dev(0x1004, 0x2000, None, vec![]))); // LG MTK preloader (OEM VID)
        assert!(is_phone(&dev(0x22B8, 0x2E80, None, vec![]))); // Motorola fastboot (bare)
        assert!(is_phone(&dev(0x05C6, 0x9008, None, vec![]))); // EDL
        assert!(is_phone(&dev(0x05C6, 0x9006, None, vec![]))); // Diag 9006
        assert!(is_phone(&dev(0x1782, 0x4D00, None, vec![]))); // SPD
                                                               // Non-phone hardware stays out: keyboard, touchpanel, hub.
        assert!(!is_phone(&dev(0x0461, 0x0010, None, vec![])));
        assert!(!is_phone(&dev(0x0EEF, 0x7356, None, vec![])));
        assert!(!is_phone(&dev(0x1D6B, 0x0002, None, vec![])));
    }

    #[test]
    fn classify_mode_motorola() {
        // Moto G6 `ali` MTP (no strings on some units): VID-based branch.
        assert_eq!(classify_mode(0x22B8, 0x2E2C, &[]), "motorola");
        // ADB composite (255/66/1).
        assert_eq!(
            classify_mode(
                0x22B8,
                0x2E80,
                &[InterfaceInfo {
                    number: 0,
                    class: 255,
                    subclass: 66,
                    protocol: 1,
                    endpoints: vec![]
                }]
            ),
            "motorola-adb"
        );
        // MTP (image class 6).
        assert_eq!(
            classify_mode(
                0x22B8,
                0x2E82,
                &[InterfaceInfo {
                    number: 0,
                    class: 6,
                    subclass: 1,
                    protocol: 1,
                    endpoints: vec![]
                }]
            ),
            "motorola-mtp"
        );
    }

    #[test]
    fn merge_usb_adb_by_serial() {
        let mut usb = dev(0x04E8, 0x685D, Some("Samsung Galaxy"), vec![]);
        usb.serial = Some("R9X".to_string());

        let adb = vec![AdbDevice {
            serial: "R9X".to_string(),
            state: "device".to_string(),
            extra: String::new(),
        }];

        let merged = merge_devices(&[usb], &adb);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].key, "adb:R9X");
        assert!(merged[0].usb.is_some());
        assert!(merged[0].adb.is_some());
    }

    #[test]
    fn compute_transports_mtk_image_iface_is_mtp_not_usb() {
        // Regression: a Tecno in normal boot (0e8d:2008, still-image/MTP
        // interface) matched no flashing PID and fell through to "USB".
        let serials: HashSet<String> = HashSet::new();
        let tecno = dev(
            0x0E8D,
            0x2008,
            Some("Android ADB Interface"),
            vec![InterfaceInfo {
                number: 0,
                class: 6,
                subclass: 1,
                protocol: 1,
                endpoints: vec![],
            }],
        );
        assert_eq!(
            compute_transports(&tecno, &serials),
            vec!["MTP".to_string()]
        );

        // Hardware with no MTP interface keeps the honest "USB" label.
        let modem = dev(0x413C, 0x818D, None, vec![]);
        assert_eq!(
            compute_transports(&modem, &serials),
            vec!["USB".to_string()]
        );

        // Flashing-mode PIDs keep their MTK transports.
        let brom = dev(0x0E8D, 0x0003, None, vec![]);
        assert_eq!(
            compute_transports(&brom, &serials),
            vec!["MTK BROM".to_string()]
        );

        // Preloader (USB VCOM) and the preloader VCOM variant both map to
        // the MTK flashing-stage transport - not BROM.
        let preloader = dev(0x0E8D, 0x2000, None, vec![]);
        assert_eq!(
            compute_transports(&preloader, &serials),
            vec!["MTK".to_string()]
        );
        let preloader_vcom = dev(0x0E8D, 0x2001, None, vec![]);
        assert_eq!(
            compute_transports(&preloader_vcom, &serials),
            vec!["MTK".to_string()]
        );

        // Preloader OEM family (mtkclient SYNC_NO_EXTRA_BYTE entries) too.
        let preloader_oem = dev(0x0E8D, 0xf200, None, vec![]);
        assert_eq!(
            compute_transports(&preloader_oem, &serials),
            vec!["MTK".to_string()]
        );
    }

    #[test]
    fn compute_transports_oem_vid_mtk_stage_matches_main_vid() {
        // An OEM-VID preloader/BROM must get the same MTK transport as the
        // main 0x0E8D table entry — otherwise the row is listed without the
        // MTK transport and the flashing UI never lights up.
        let serials: HashSet<String> = HashSet::new();
        for vid in [0x0FCE, 0x1004, 0x22D9, 0x9BB5] {
            let brom = dev(vid, 0x0003, None, vec![]);
            assert_eq!(
                compute_transports(&brom, &serials),
                vec!["MTK BROM".to_string()],
                "vid {vid:#06x} BROM"
            );
            let preloader = dev(vid, 0x2000, None, vec![]);
            assert_eq!(
                compute_transports(&preloader, &serials),
                vec!["MTK".to_string()],
                "vid {vid:#06x} preloader"
            );
        }

        // An OEM VID in normal Android mode stays a generic USB device.
        let normal = dev(0x22D9, 0x1234, None, vec![]);
        assert_eq!(
            compute_transports(&normal, &serials),
            vec!["USB".to_string()]
        );
    }

    #[test]
    fn adb_extra_field_reads_model_and_skips_unknown() {
        let extra = "product:beyond1 model:SM_G973F device:beyond1 transport_id:1";
        assert_eq!(
            adb_extra_field(extra, "model").as_deref(),
            Some("SM_G973F")
        );
        assert_eq!(adb_extra_field(extra, "product").as_deref(), Some("beyond1"));
        assert_eq!(adb_extra_field("model:unknown device:x", "model"), None);
        assert_eq!(adb_extra_field("model: device:x", "model"), None);
        assert_eq!(adb_extra_field(extra, "missing"), None);
    }

    #[test]
    fn brand_hint_matches_oem_families_not_just_the_main_vendor() {        // The reported gap: detection knew the chip (MTK) but not the brand,
        // so a Tecno MTK stage read as a bare "MEDIATEK".
        assert_eq!(
            brand_hint("TECNO Mobile MTK").as_deref(),
            Some("TECNO")
        );
        assert_eq!(
            brand_hint("Infinix Electronics").as_deref(),
            Some("INFINIX")
        );
        assert_eq!(
            brand_hint("LG Electronics Android Debug").as_deref(),
            Some("LG")
        );
        assert_eq!(
            brand_hint("SAMSUNG").as_deref(),
            Some("SAMSUNG")
        );
        // Unknown manufacturers must not get a brand guess.
        assert_eq!(brand_hint("Acme Electronics"), None);
        assert_eq!(brand_hint(""), None);
        // A Pixel is a Google phone, whatever the wording.
        assert_eq!(brand_hint("Google").as_deref(), Some("GOOGLE"));
    }

    #[test]
    fn brand_from_vid_only_covers_oem_brands() {
        // A bare Samsung Odin stage has no product string — the VID still
        // names the brand.
        assert_eq!(brand_from_vid(0x04E8).as_deref(), Some("SAMSUNG"));
        assert_eq!(brand_from_vid(0x05AC).as_deref(), Some("APPLE"));
        // Chip vendors are NOT brands: their VIDs say nothing about the OEM.
        assert_eq!(brand_from_vid(0x0E8D), None);
        assert_eq!(brand_from_vid(0x05C6), None);
        assert_eq!(brand_from_vid(0x1234), None);
    }
}
#[cfg(test)]
mod presence_parse_tests {
    use super::{parse_adb_line, parse_adb_rows};

    #[test]
    fn line_contract_parses() {
        let d = parse_adb_line("06977371AD102074\tdevice 2-1.2 product:KG6").unwrap();
        assert_eq!(d.serial, "06977371AD102074");
        assert_eq!(d.state, "device");
        assert!(d.extra.contains("product:KG6"));
        assert!(parse_adb_line("").is_none());
        assert!(parse_adb_line("onlyserial").is_none());
    }

    #[test]
    fn string_arrays_parse_objects_too() {
        // devices_json emits an array of STRINGS: this must not silently
        // become an empty vec (that killed the USB-ADB merge outright).
        let rows = parse_adb_rows("[\"AAA\\tdevice x\", \"BBB\\tunknown transport:usb\"]");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].serial, "AAA");
        assert_eq!(rows[1].state, "unknown");
        assert!(parse_adb_rows("not json").is_empty());
        assert!(parse_adb_rows("{}").is_empty());
    }
}
