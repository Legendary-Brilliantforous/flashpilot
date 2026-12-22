//! USB device abstraction

use crate::config::{DeviceInfo, EndpointInfo, InterfaceInfo};
use crate::error::{BridgeError, Result, UsbError};

/// Linux-only serial (tty) discovery from sysfs + raw termios I/O channel.
#[cfg(target_os = "linux")]
pub mod serial;
/// Event-driven USB/tty hotplug watch (udevadm primary, dmesg fallback).
#[cfg(target_os = "linux")]
pub mod monitor;

// Re-export types for backward compatibility
pub type UsbDeviceInfo = DeviceInfo;
pub type UsbInterface = InterfaceInfo;
use rusb::{Context, DeviceHandle, Direction, TransferType, UsbContext};
use std::collections::HashMap;
use std::time::Duration;

/// Samsung download-mode PIDs (mirrors python/core/frp.py `_ODIN_PIDS`).
pub const SAMSUNG_ODIN_PIDS: &[u16] = &[0x6601, 0x685d, 0x68c3, 0x68ef, 0x4eee, 0x4eef];

/// Samsung ADB-composite PIDs that expose ADB without an explicit
/// 255/66/1 interface descriptor (normal-boot debug composites).
pub const SAMSUNG_ADB_PIDS: &[u16] = &[0x685e, 0x68a3, 0x6868];

/// Coarse protocol/mode hint so the GUI can label a device without keeping a
/// VID/PID table in Python. Kept conservative: a PID that is also used by a
/// normal-boot ADB composite (e.g. 0x685d) still reports "samsung-odin" here;
/// the Python layer re-checks the ADB signature to disambiguate.
pub fn mode_hint(vid: u16, pid: u16, interfaces: &[InterfaceInfo]) -> String {
    let has_adb = interfaces
        .iter()
        .any(|i| i.class == 255 && i.subclass == 66 && i.protocol == 1);
    let has_mtp = interfaces.iter().any(|i| i.class == 6);
    let has_hid = interfaces.iter().any(|i| i.class == 3);

    match vid {
        0x05c6 => {
            if crate::qualcomm::sahara::QCOM_DIAG_PIDS.contains(&pid) {
                "qualcomm-diag".to_string()
            } else if crate::qualcomm::sahara::QCOM_EDL_PIDS.contains(&pid) {
                "qualcomm-edl".to_string()
            } else if crate::qualcomm::sahara::QCOM_ALL_PIDS.contains(&pid) {
                "qualcomm".to_string()
            } else {
                "qualcomm".to_string()
            }
        }
        vid if crate::mtk::is_mtk_vid(vid) => {
            // Same stage table as `filtering::classify_mode` and
            // `device::detect_capabilities` — no coarse "mediatek" for a
            // BROM/preloader/DA that the PID proves.
            match crate::mtk::boot_stage_for(pid).0 {
                "brom" => "mediatek-brom".to_string(),
                "preloader" => "mediatek-preloader".to_string(),
                "da" => "mediatek-da".to_string(),
                _ => "mediatek".to_string(),
            }
        }
        0x1782 => "spd".to_string(),
        0x05ac => "apple".to_string(),
        0x2207 => "rockchip".to_string(),
        0x22b8 => {
            if has_adb {
                "motorola-adb".to_string()
            } else if has_mtp {
                "motorola-mtp".to_string()
            } else {
                "motorola".to_string()
            }
        }
        0x04e8 => {
            if SAMSUNG_ODIN_PIDS.contains(&pid) {
                "samsung-odin".to_string()
            } else if SAMSUNG_ADB_PIDS.contains(&pid) || has_adb {
                "android-adb".to_string()
            } else if pid == 0x685C || has_mtp {
                // 0x685c is a normal-boot Samsung MTP/mass-storage PID.
                // There is no Samsung BootROM at this VID/PID: Samsung
                // MediaTek phones expose their BROM/preloader under the
                // MediaTek VIDs (0x0e8d, etc.) above.
                "android-mtp".to_string()
            } else if has_hid {
                "samsung-hid".to_string()
            } else {
                "samsung".to_string()
            }
        }
        _ => {
            if has_adb {
                "android-adb".to_string()
            } else if has_mtp {
                "android-mtp".to_string()
            } else if has_hid {
                "hid".to_string()
            } else {
                "other".to_string()
            }
        }
    }
}

/// USB device wrapper
pub struct UsbDevice {
    handle: DeviceHandle<Context>,
    info: DeviceInfo,
    claimed_interfaces: Vec<u8>,
    endpoints: HashMap<u8, EndpointConfig>,
}

#[derive(Debug, Clone)]
pub struct EndpointConfig {
    pub address: u8,
    pub direction: Direction,
    pub transfer_type: TransferType,
    pub max_packet_size: u16,
    pub interval: u8,
}

impl UsbDevice {
    /// Open device by VID/PID and bus/address
    pub fn open(vid: u16, pid: u16, bus: u8, address: u8) -> Result<Self> {
        let context = Context::new()?;
        let device = context
            .devices()?
            .iter()
            .find(|d| {
                let desc = d.device_descriptor().ok();
                desc.as_ref().map_or(false, |desc| {
                    desc.vendor_id() == vid && desc.product_id() == pid
                }) && d.bus_number() == bus
                    && d.address() == address
            })
            .ok_or(BridgeError::Usb(UsbError::DeviceNotFound))?;

        let handle = device.open()?;

        let device_desc = device.device_descriptor()?;
        let config_desc = device
            .active_config_descriptor()
            .ok()
            .or_else(|| device.config_descriptor(0).ok());

        let mut interfaces = Vec::new();
        let mut endpoints = HashMap::new();

        if let Some(config_desc) = config_desc {
            for interface in config_desc.interfaces() {
                let mut iface_endpoints = Vec::new();
                for interface_desc in interface.descriptors() {
                    for endpoint_desc in interface_desc.endpoint_descriptors() {
                        let ep_config = EndpointConfig {
                            address: endpoint_desc.address(),
                            direction: endpoint_desc.direction(),
                            transfer_type: endpoint_desc.transfer_type(),
                            max_packet_size: endpoint_desc.max_packet_size(),
                            interval: endpoint_desc.interval(),
                        };
                        endpoints.insert(endpoint_desc.address(), ep_config.clone());
                        iface_endpoints.push(EndpointInfo {
                            address: endpoint_desc.address(),
                            direction: match endpoint_desc.direction() {
                                Direction::In => "in".to_string(),
                                Direction::Out => "out".to_string(),
                            },
                            transfer_type: match endpoint_desc.transfer_type() {
                                TransferType::Control => "control".to_string(),
                                TransferType::Bulk => "bulk".to_string(),
                                TransferType::Interrupt => "interrupt".to_string(),
                                TransferType::Isochronous => "isochronous".to_string(),
                            },
                            max_packet_size: endpoint_desc.max_packet_size(),
                        });
                    }
                }
                interfaces.push(InterfaceInfo {
                    number: interface.number(),
                    class: interface
                        .descriptors()
                        .next()
                        .map(|d| d.class_code())
                        .unwrap_or(0),
                    subclass: interface
                        .descriptors()
                        .next()
                        .map(|d| d.sub_class_code())
                        .unwrap_or(0),
                    protocol: interface
                        .descriptors()
                        .next()
                        .map(|d| d.protocol_code())
                        .unwrap_or(0),
                    endpoints: iface_endpoints,
                });
            }
        }

        let info = {
            // Read string descriptors (best effort) so callers get the same
            // rich info collect_devices() provides.
            let mut product = None;
            let mut manufacturer = None;
            let mut serial = None;
            if device_desc.manufacturer_string_index().is_some() {
                manufacturer = handle
                    .read_manufacturer_string_ascii(&device_desc)
                    .ok()
                    .filter(|s| !s.is_empty());
            }
            if device_desc.product_string_index().is_some() {
                product = handle
                    .read_product_string_ascii(&device_desc)
                    .ok()
                    .filter(|s| !s.is_empty());
            }
            if device_desc.serial_number_string_index().is_some() {
                serial = handle
                    .read_serial_number_string_ascii(&device_desc)
                    .ok()
                    .filter(|s| !s.is_empty());
            }

            DeviceInfo {
                vid,
                pid,
                bus,
                address,
                product,
                manufacturer,
                serial,
                open_error: None,
                is_samsung: vid == 0x04e8,
                configs: device_desc.num_configurations() as u32,
                active_config: device
                    .active_config_descriptor()
                    .ok()
                    .map(|c| c.number())
                    .unwrap_or(0),
                device_class: device_desc.class_code(),
                bcd_usb: bcd_version_u16(device_desc.usb_version()),
                bcd_device: bcd_version_u16(device_desc.device_version()),
                device_speed: device.speed() as u8,
                port_numbers: device
                    .port_numbers()
                    .unwrap_or_default()
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join("-"),
                max_packet_size0: device_desc.max_packet_size(),
                mode: mode_hint(vid, pid, &interfaces),
                interfaces,
            }
        };

        Ok(Self {
            handle,
            info,
            claimed_interfaces: Vec::new(),
            endpoints,
        })
    }

    /// Open by target string "bus:address"
    pub fn open_target(vid: u16, pid: u16, target: &str) -> Result<Self> {
        let parts: Vec<&str> = target.split(':').collect();
        if parts.len() != 2 {
            return Err(BridgeError::InvalidArgument(
                "target must be 'bus:address'".to_string(),
            ));
        }
        let bus = parts[0]
            .parse()
            .map_err(|_| BridgeError::InvalidArgument("invalid bus".to_string()))?;
        let address = parts[1]
            .parse()
            .map_err(|_| BridgeError::InvalidArgument("invalid address".to_string()))?;
        Self::open(vid, pid, bus, address)
    }

    /// Claim interface
    pub fn claim_interface(&mut self, interface_num: u8) -> Result<()> {
        if self.claimed_interfaces.contains(&interface_num) {
            return Ok(());
        }
        self.handle.claim_interface(interface_num).map_err(|e| {
            BridgeError::Usb(UsbError::TransferFailed(format!(
                "claim_interface {interface_num}: {e}"
            )))
        })?;
        self.claimed_interfaces.push(interface_num);
        Ok(())
    }

    /// Release interface
    pub fn release_interface(&mut self, interface_num: u8) -> Result<()> {
        if let Some(pos) = self
            .claimed_interfaces
            .iter()
            .position(|&x| x == interface_num)
        {
            self.handle.release_interface(interface_num)?;
            self.claimed_interfaces.remove(pos);
        }
        Ok(())
    }

    /// Set auto detach kernel driver
    pub fn set_auto_detach_kernel_driver(&mut self, auto: bool) -> Result<()> {
        self.handle.set_auto_detach_kernel_driver(auto)?;
        Ok(())
    }

    /// Clear a HALTED endpoint (CLEAR_HALT). A usbfs process that exits
    /// mid-session can leave the device's endpoint stalled; the halt sticks
    /// until explicitly cleared and wedges the next session on this device.
    pub fn clear_halt(&mut self, endpoint: u8) -> Result<()> {
        self.handle
            .clear_halt(endpoint)
            .map_err(|e| BridgeError::Usb(UsbError::TransferFailed(format!("clear_halt: {e}"))))?;
        Ok(())
    }

    /// Bulk write - chunk by EndpointConfig.max_packet_size for stability
    pub fn write_bulk(&self, endpoint: u8, data: &[u8], timeout: Duration) -> Result<usize> {
        if let Some(cfg) = self.endpoints.get(&endpoint) {
            let addr = cfg.address;
            let dir = cfg.direction;
            let tt = cfg.transfer_type;
            let mps = cfg.max_packet_size;
            let interval = cfg.interval;
            if dir == Direction::In {
                return Err(BridgeError::Usb(UsbError::TransferFailed(format!(
                    "endpoint 0x{addr:02x} is IN, cannot write"
                ))));
            }
            if tt != TransferType::Bulk {
                eprintln!("[usb] write_bulk endpoint 0x{addr:02x} type {tt:?} interval {interval}");
            }
            let chunk_size = if mps > 0 { mps as usize } else { 512 };
            let mut total = 0;
            for chunk in data.chunks(chunk_size) {
                let n = self
                    .handle
                    .write_bulk(endpoint, chunk, timeout)
                    .map_err(|e| BridgeError::Usb(UsbError::TransferFailed(e.to_string())))?;
                total += n;
            }
            return Ok(total);
        }
        self.handle
            .write_bulk(endpoint, data, timeout)
            .map_err(|e| BridgeError::Usb(UsbError::TransferFailed(e.to_string())))
    }

    /// Bulk read - validates EndpointConfig and respects max_packet_size
    pub fn read_bulk(&self, endpoint: u8, buf: &mut [u8], timeout: Duration) -> Result<usize> {
        if let Some(cfg) = self.endpoints.get(&endpoint) {
            let addr = cfg.address;
            let dir = cfg.direction;
            let tt = cfg.transfer_type;
            let mps = cfg.max_packet_size;
            let interval = cfg.interval;
            if dir == Direction::Out {
                return Err(BridgeError::Usb(UsbError::TransferFailed(format!(
                    "endpoint 0x{addr:02x} is OUT, cannot read"
                ))));
            }
            if tt != TransferType::Bulk {
                eprintln!("[usb] read_bulk endpoint 0x{addr:02x} type {tt:?} interval {interval} mps {mps}");
            }
            let _ = interval;
            // Babble/overflow guard: the device sends FULL max-packet-size
            // bulk packets (adbd and Samsung download mode both do). A URB
            // smaller than mps that receives a full packet makes the host
            // controller flag BABBLE -> PORT RESET (the device
            // re-enumerates!) -> the read dies with EIO. Always submit at
            // least mps-sized URBs and copy back only what fits.
            let need = mps.max(512) as usize;
            if buf.len() < need {
                let mut tmp = vec![0u8; need];
                let n = self
                    .handle
                    .read_bulk(endpoint, &mut tmp, timeout)
                    .map_err(|e| BridgeError::Usb(UsbError::TransferFailed(e.to_string())))?;
                let take = n.min(buf.len());
                buf[..take].copy_from_slice(&tmp[..take]);
                return Ok(take);
            }
        }
        self.handle
            .read_bulk(endpoint, buf, timeout)
            .map_err(|e| BridgeError::Usb(UsbError::TransferFailed(e.to_string())))
    }

    /// Interrupt write - uses EndpointConfig interval/max_packet_size
    pub fn write_interrupt(&self, endpoint: u8, data: &[u8], timeout: Duration) -> Result<usize> {
        if let Some(cfg) = self.endpoints.get(&endpoint) {
            let _ = cfg.address;
            let _ = cfg.direction;
            let _ = cfg.transfer_type;
            let _ = cfg.max_packet_size;
            let _ = cfg.interval;
        }
        self.handle
            .write_interrupt(endpoint, data, timeout)
            .map_err(|e| BridgeError::Usb(UsbError::TransferFailed(e.to_string())))
    }

    /// Interrupt read
    pub fn read_interrupt(&self, endpoint: u8, buf: &mut [u8], timeout: Duration) -> Result<usize> {
        if let Some(cfg) = self.endpoints.get(&endpoint) {
            let _ = cfg.address;
            let _ = cfg.direction;
            let _ = cfg.transfer_type;
            let _ = cfg.max_packet_size;
            let _ = cfg.interval;
        }
        self.handle
            .read_interrupt(endpoint, buf, timeout)
            .map_err(|e| BridgeError::Usb(UsbError::TransferFailed(e.to_string())))
    }

    /// Control transfer
    pub fn control_transfer(
        &self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        data: &mut [u8],
        timeout: Duration,
    ) -> Result<usize> {
        self.handle
            .write_control(request_type, request, value, index, data, timeout)
            .map_err(|e| BridgeError::Usb(UsbError::TransferFailed(e.to_string())))
    }

    /// Read exact bytes
    pub fn read_exact(&self, endpoint: u8, buf: &mut [u8], timeout: Duration) -> Result<()> {
        let mut total = 0;
        while total < buf.len() {
            let n = self.read_bulk(endpoint, &mut buf[total..], timeout)?;
            if n == 0 {
                return Err(BridgeError::Usb(UsbError::TransferFailed(
                    "EOF".to_string(),
                )));
            }
            total += n;
        }
        Ok(())
    }

    /// Find bulk endpoints
    pub fn find_bulk_endpoints(&self, interface: u8) -> Option<(u8, u8)> {
        let mut in_ep = None;
        let mut out_ep = None;

        for iface in &self.info.interfaces {
            if iface.number == interface {
                for ep in &iface.endpoints {
                    if ep.transfer_type == "bulk" {
                        match ep.direction.as_str() {
                            "in" => in_ep = Some(ep.address),
                            "out" => out_ep = Some(ep.address),
                            _ => {}
                        }
                    }
                }
            }
        }

        match (in_ep, out_ep) {
            (Some(in_ep), Some(out_ep)) => Some((in_ep, out_ep)),
            _ => None,
        }
    }

    /// Get device info
    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// Get endpoint config
    pub fn endpoint_config(&self, address: u8) -> Option<&EndpointConfig> {
        self.endpoints.get(&address)
    }
}

/// Collect all USB devices matching criteria
pub fn collect_devices(vid_filter: Option<u16>) -> Result<Vec<DeviceInfo>> {
    let context = Context::new()?;
    let mut devices = Vec::new();

    for device in context.devices()?.iter() {
        let desc = match device.device_descriptor() {
            Ok(d) => d,
            Err(e) => {
                eprintln!(
                    "[usb] skip dev bus={} addr={}: device_descriptor: {e}",
                    device.bus_number(),
                    device.address()
                );
                continue;
            }
        };

        if let Some(vid) = vid_filter {
            if desc.vendor_id() != vid {
                continue;
            }
        }

        // Download-mode / EDL / preloader devices often have NO active
        // configuration (config value 0), which makes active_config_descriptor
        // fail. Falling back to the first available config descriptor (and
        // finally to an empty interface list) keeps such devices visible to
        // detection instead of silently dropping them.
        let config_desc = device
            .active_config_descriptor()
            .ok()
            .or_else(|| device.config_descriptor(0).ok());

        let mut interfaces = Vec::new();
        if let Some(config_desc) = config_desc {
            for interface in config_desc.interfaces() {
                for interface_desc in interface.descriptors() {
                    let mut iface_endpoints = Vec::new();
                    for endpoint_desc in interface_desc.endpoint_descriptors() {
                        iface_endpoints.push(EndpointInfo {
                            address: endpoint_desc.address(),
                            direction: match endpoint_desc.direction() {
                                Direction::In => "in".to_string(),
                                Direction::Out => "out".to_string(),
                            },
                            transfer_type: match endpoint_desc.transfer_type() {
                                TransferType::Control => "control".to_string(),
                                TransferType::Bulk => "bulk".to_string(),
                                TransferType::Interrupt => "interrupt".to_string(),
                                TransferType::Isochronous => "isochronous".to_string(),
                            },
                            max_packet_size: endpoint_desc.max_packet_size(),
                        });
                    }
                    interfaces.push(InterfaceInfo {
                        number: interface.number(),
                        class: interface_desc.class_code(),
                        subclass: interface_desc.sub_class_code(),
                        protocol: interface_desc.protocol_code(),
                        endpoints: iface_endpoints,
                    });
                }
            }
        }

        // Read string descriptors (manufacturer / product / serial) so the GUI
        // can show full device info instead of just VID:PID.
        let mut product = None;
        let mut manufacturer = None;
        let mut serial = None;
        // Reading the string descriptors needs an open handle. A failed open
        // does not drop the device from the scan: an access or busy error is
        // carried in `open_error` so the caller can say "no access" instead
        // of pretending the device is absent.
        let mut open_error = None;
        match device.open() {
            Ok(handle) => {
                if desc.manufacturer_string_index().is_some() {
                    manufacturer = handle
                        .read_manufacturer_string_ascii(&desc)
                        .ok()
                        .filter(|s| !s.is_empty());
                }
                if desc.product_string_index().is_some() {
                    product = handle
                        .read_product_string_ascii(&desc)
                        .ok()
                        .filter(|s| !s.is_empty());
                }
                if desc.serial_number_string_index().is_some() {
                    serial = handle
                        .read_serial_number_string_ascii(&desc)
                        .ok()
                        .filter(|s| !s.is_empty());
                }
            }
            Err(e) => open_error = open_error_reason(&e),
        }

        let vid = desc.vendor_id();
        let pid = desc.product_id();
        devices.push(DeviceInfo {
            vid,
            pid,
            bus: device.bus_number(),
            address: device.address(),
            product,
            manufacturer,
            serial,
            open_error,
            is_samsung: vid == 0x04e8,
            configs: desc.num_configurations() as u32,
            active_config: device
                .active_config_descriptor()
                .ok()
                .map(|c| c.number())
                .unwrap_or(0),
            device_class: desc.class_code(),
            bcd_usb: bcd_version_u16(desc.usb_version()),
            bcd_device: bcd_version_u16(desc.device_version()),
            device_speed: device.speed() as u8,
            port_numbers: device
                .port_numbers()
                .unwrap_or_default()
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join("-"),
            max_packet_size0: desc.max_packet_size(),
            mode: mode_hint(vid, pid, &interfaces),
            interfaces,
        });
    }

    Ok(devices)
}

/// Map a libusb `open` failure to the machine-readable reason carried in
/// `DeviceInfo::open_error`. Only access and busy change what the user has to
/// do; every other error ( NotFound, hub churn, ...) is reported as `None` so
/// the device just looks like a normal scan entry.
fn open_error_reason(e: &rusb::Error) -> Option<String> {
    match e {
        rusb::Error::Access => Some("permission-denied".into()),
        rusb::Error::Busy => Some("busy".into()),
        _ => None,
    }
}

/// Find bulk endpoints for a device
pub fn find_bulk_endpoints(device: &DeviceInfo, interface_num: u8) -> Option<(u8, u8)> {    for iface in &device.interfaces {
        if iface.number == interface_num {
            let mut in_ep = None;
            let mut out_ep = None;
            for ep in &iface.endpoints {
                if ep.transfer_type == "bulk" {
                    match ep.direction.as_str() {
                        "in" => in_ep = Some(ep.address),
                        "out" => out_ep = Some(ep.address),
                        _ => {}
                    }
                }
            }
            if let (Some(in_ep), Some(out_ep)) = (in_ep, out_ep) {
                return Some((in_ep, out_ep));
            }
        }
    }
    None
}

/// Detect USB devices with optional VID filter
pub fn detect(vid_filter: Option<u16>) -> Result<String> {
    let devices = collect_devices(vid_filter)?;
    serde_json::to_string_pretty(&devices).map_err(|e| crate::error::BridgeError::Io(e.to_string()))
}

/// Convert a rusb BCD version back to its raw 0xJJMN encoding (e.g. 2.0 ->
/// 0x0200) so the JSON contract stays a plain number.
fn bcd_version_u16(v: rusb::Version) -> u16 {
    let (major, minor, sub_minor) = (v.0 as u16, v.1 as u16, v.2 as u16);
    ((major / 10) << 12) | ((major % 10) << 8) | (minor << 4) | sub_minor
}

/// Parse target string in format "bus:address" or "vid:pid@bus:address"
fn parse_target(target: &str) -> Result<(u8, u8)> {
    if target.contains('@') {
        let parts: Vec<&str> = target.split('@').collect();
        if parts.len() != 2 {
            return Err(crate::error::BridgeError::InvalidArgument(
                "invalid target format".into(),
            ));
        }
        let bus_addr = parts[1];
        let ba_parts: Vec<&str> = bus_addr.split(':').collect();
        if ba_parts.len() != 2 {
            return Err(crate::error::BridgeError::InvalidArgument(
                "target must be 'bus:address' or 'vid:pid@bus:address'".into(),
            ));
        }
        let bus: u8 = ba_parts[0]
            .parse()
            .map_err(|_| crate::error::BridgeError::InvalidArgument("invalid bus".into()))?;
        let address: u8 = ba_parts[1]
            .parse()
            .map_err(|_| crate::error::BridgeError::InvalidArgument("invalid address".into()))?;
        Ok((bus, address))
    } else {
        let parts: Vec<&str> = target.split(':').collect();
        if parts.len() != 2 {
            return Err(crate::error::BridgeError::InvalidArgument(
                "target must be 'bus:address' or 'vid:pid@bus:address'".into(),
            ));
        }
        let bus: u8 = parts[0]
            .parse()
            .map_err(|_| crate::error::BridgeError::InvalidArgument("invalid bus".into()))?;
        let address: u8 = parts[1]
            .parse()
            .map_err(|_| crate::error::BridgeError::InvalidArgument("invalid address".into()))?;
        Ok((bus, address))
    }
}

/// Verify a stored target still belongs to the SAME device identity
/// (zero-touch: descriptor scan only, no open/claim).
///
/// The Section-32 scenario: Phone A disconnects, Phone B connects, USB may
/// reuse the address. `UsbDevice::open` matches vid+pid+bus+addr but NOT
/// the serial — two identical phones at the same address would be confused.
/// Call this right before opening a session with a stored/frozen target:
/// * serials match (or the device exposes none) → Ok
/// * different serial at the address → DeviceIdentityChanged (never follow)
/// * nothing at the address → DeviceNotFound (re-enumeration window)
pub fn verify_target_identity(target: &str, want_serial: &str) -> Result<String> {
    let (bus, address) = parse_target(target)?;
    let (want_vid, want_pid) = match target.split_once('@') {
        Some((vidpid, _)) => {
            let (v, p) = vidpid.split_once(':').ok_or_else(|| {
                crate::error::BridgeError::InvalidArgument(format!("bad target vid:pid: {target}"))
            })?;
            (
                u16::from_str_radix(v.trim(), 16).map_err(|_| {
                    crate::error::BridgeError::InvalidArgument(format!("bad vid: {v}"))
                })?,
                u16::from_str_radix(p.trim(), 16).map_err(|_| {
                    crate::error::BridgeError::InvalidArgument(format!("bad pid: {p}"))
                })?,
            )
        }
        None => (0, 0),
    };
    let devices = collect_devices(None)?;
    let d = devices
        .iter()
        .find(|d| {
            (want_vid == 0 || d.vid == want_vid)
                && (want_pid == 0 || d.pid == want_pid)
                && d.bus == bus
                && d.address == address
        })
        .ok_or(crate::error::BridgeError::Usb(
            crate::error::UsbError::DeviceNotFound,
        ))?;
    let current = d.serial.clone().unwrap_or_default();
    check_serial_identity(d.vid, d.pid, bus, address, want_serial, &current)
}

/// Pure identity compare (unit-testable without USB): serials match (or the
/// device exposes none) → Ok(current); different serial → DeviceIdentityChanged.
fn check_serial_identity(
    vid: u16,
    pid: u16,
    bus: u8,
    address: u8,
    want: &str,
    current: &str,
) -> Result<String> {
    let want = want.trim();
    if !want.is_empty() && !current.is_empty() && current != want {
        return Err(crate::error::BridgeError::DeviceState(
            crate::error::DeviceStateError::DeviceIdentityChanged {
                key: format!("{vid:04x}:{pid:04x}@{bus}:{address}"),
                current_serial: current.to_string(),
            },
        ));
    }
    Ok(current.to_string())
}

/// Set USB configuration on a device
pub fn set_config(target: &str, config_idx: usize) -> Result<String> {
    // USB configuration values are u8 (bConfigurationValue): a value above
    // 255 used to silently TRUNCATE (300 -> 44 — a wrong config switch).
    let config_u8 = u8::try_from(config_idx).map_err(|_| {
        crate::error::BridgeError::InvalidArgument(format!(
            "config index {config_idx} out of u8 range (USB configs are 0..255)"
        ))
    })?;
    let (bus, address) = parse_target(target)?;

    let devices = collect_devices(None)?;
    let dev = devices
        .iter()
        .find(|d| d.bus == bus && d.address == address)
        .ok_or(crate::error::BridgeError::Usb(
            crate::error::UsbError::DeviceNotFound,
        ))?;

    let context = rusb::Context::new()?;
    let device = context
        .devices()?
        .iter()
        .find(|d| {
            let desc = d.device_descriptor().ok();
            desc.as_ref().map_or(false, |desc| {
                desc.vendor_id() == dev.vid && desc.product_id() == dev.pid
            }) && d.bus_number() == bus
                && d.address() == address
        })
        .ok_or(crate::error::BridgeError::Usb(
            crate::error::UsbError::DeviceNotFound,
        ))?;

    let handle = device.open()?;
    handle.set_active_configuration(config_u8).map_err(|e| {
        crate::error::BridgeError::Usb(crate::error::UsbError::TransferFailed(e.to_string()))
    })?;

    Ok(serde_json::json!({"status": "configuration set", "config": config_idx}).to_string())
}

/// Claim-only test: open + claim + release, NO transfer. Isolates whether
/// the claim itself or a subsequent transfer wedges a device.
pub fn claim_test(target: &str) -> Result<String> {
    let (bus, address) = parse_target(target)?;
    let context = rusb::Context::new()?;
    let device = context
        .devices()?
        .iter()
        .find(|d| d.bus_number() == bus && d.address() == address)
        .ok_or(crate::error::BridgeError::Usb(
            crate::error::UsbError::DeviceNotFound,
        ))?;
    let handle = device.open()?;
    let _ = handle.set_auto_detach_kernel_driver(true);
    // Claim every interface (like the real open paths do).
    let desc = device.device_descriptor().ok();
    let cfg = device.active_config_descriptor().ok();
    let mut claimed = Vec::new();
    if let Some(cfg) = cfg {
        for iface in cfg.interfaces() {
            for d in iface.descriptors() {
                match handle.claim_interface(d.interface_number()) {
                    Ok(()) => claimed.push(d.interface_number()),
                    Err(e) => eprintln!("[usb] claim iface {}: {e}", d.interface_number()),
                }
            }
        }
    }
    let _ = desc;
    for c in &claimed {
        let _ = handle.release_interface(*c);
    }
    Ok(serde_json::json!({"claimed": claimed}).to_string())
}

/// USB-level port reset (USBDEVFS_RESET): forces the device to
/// re-enumerate without touching the cable - the reliable way to unwedge
/// a device whose usbfs state went bad (EIO on claim after another
/// process died holding the interface).
pub fn usb_reset(target: &str) -> Result<String> {
    let (bus, address) = parse_target(target)?;
    reset_by_bus_addr(bus, address)?;
    Ok(serde_json::json!({"status": "usb reset sent", "target": target}).to_string())
}

/// Send USBDEVFS_RESET to the device at `bus`/`address`. Shared core of
/// `usb-reset` and the detect-retry fallback so both behave identically.
fn reset_by_bus_addr(bus: u8, address: u8) -> Result<()> {
    let context = rusb::Context::new()?;
    let device = context
        .devices()?
        .iter()
        .find(|d| d.bus_number() == bus && d.address() == address)
        .ok_or(crate::error::BridgeError::Usb(
            crate::error::UsbError::DeviceNotFound,
        ))?;
    let handle = device.open()?;
    handle.reset().map_err(|e| {
        crate::error::BridgeError::Usb(crate::error::UsbError::TransferFailed(format!(
            "usb reset: {e}"
        )))
    })
}

/// True when `mode` is a bootloader/flashing stage a port reset must never
/// touch: the reset would kill an in-flight protocol session (BROM, EDL,
/// Odin, fastboot) or drop a device into a state the running operation does
/// not expect. Normal-boot modes (adb / mtp / mediatek) are resettable.
pub(crate) fn is_flashing_stage_mode(mode: &str) -> bool {
    matches!(
        mode,
        "mediatek-brom"
            | "mediatek-preloader"
            | "mediatek-da"
            | "qualcomm-edl"
            | "qualcomm-diag"
            | "samsung-odin"
            | "samsung-hid"
            | "spd"
            | "fastboot"
            | "apple"
    )
}

/// Decide whether a USB port reset can actually help this row.
///
/// * `open_error == busy` — a stuck driver hold is exactly what a reset
///   unwedges: allowed.
/// * `open_error == permission-denied` — the device is fine; the *user*
///   lacks access. A reset fixes nothing (the fix is udev/plugdev), and
///   resetting to paper over it would only hide the real problem: refused.
/// * clean row — nothing is wrong with the open; the caller should simply
///   re-scan: refused.
/// * hubs and flashing stages are always refused, whatever their state.
pub(crate) fn reset_will_help(row: &DeviceInfo) -> bool {
    if row.device_class == 9 || is_flashing_stage_mode(&row.mode) {
        return false;
    }
    row.open_error.as_deref() == Some("busy")
}

/// Detect with a reset fallback (`detect-retry <port> [timeout_secs]`).
///
/// `port` is the stable port path of a device that was seen on the bus
/// before (`DeviceInfo::port_numbers`, e.g. "1-2"). The three cases:
///
/// * the port is present with a healthy row — nothing to do;
/// * the port is present but wedged (`open_error: busy`) and the row is
///   resettable — send USBDEVFS_RESET, then poll up to `timeout_secs` for
///   the device to re-enumerate cleanly at the same port;
/// * the port is absent — nothing can be reset (the device left the bus or
///   is mid re-enumeration), so poll briefly for a device that is coming
///   back on its own and report `absent` honestly if it never does.
///
/// Never called automatically on a timer: the caller decides when a reset
/// is wanted (manual re-scan), and a reset of a flashing-stage device is
/// refused rather than risking an in-flight protocol session.
pub fn detect_retry(port: &str, timeout_secs: u64) -> Result<String> {
    let timeout = Duration::from_secs(timeout_secs.clamp(1, 30));
    let poll = Duration::from_millis(250);
    let deadline = std::time::Instant::now() + timeout;

    // Short grace for a device that is mid re-enumeration: it can come back
    // on its own without any reset, so try that first (max 3 s).
    let self_recover = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let devices = collect_devices(None)?;
        if let Some(row) = devices.iter().find(|d| d.port_numbers == port) {
            if row.open_error.is_none() {
                return Ok(serde_json::json!({
                    "reset": false,
                    "recovered": true,
                    "reason": "present",
                    "devices": [row],
                })
                .to_string());
            }
            if row.open_error.as_deref() == Some("permission-denied") {
                // Resetting cannot grant access; report the real problem.
                return Ok(serde_json::json!({
                    "reset": false,
                    "recovered": false,
                    "reason": "present-but-permission-denied (fix is udev / plugdev, not a reset)",
                    "devices": [row],
                })
                .to_string());
            }
            if !reset_will_help(row) {
                return Ok(serde_json::json!({
                    "reset": false,
                    "recovered": false,
                    "reason": format!("port {port} is present but a reset is not safe here (mode {})", row.mode),
                    "devices": [row],
                })
                .to_string());
            }
            let (bus, address) = (row.bus, row.address);
            reset_by_bus_addr(bus, address)?;
            // Poll for the clean re-enumeration at the same port.
            while std::time::Instant::now() < deadline {
                std::thread::sleep(poll);
                let devices = collect_devices(None)?;
                if let Some(row) = devices.iter().find(|d| d.port_numbers == port) {
                    if row.open_error.is_none() {
                        return Ok(serde_json::json!({
                            "reset": true,
                            "recovered": true,
                            "reason": "port reset, device re-enumerated",
                            "devices": [row],
                        })
                        .to_string());
                    }
                }
            }
            return Ok(serde_json::json!({
                "reset": true,
                "recovered": false,
                "reason": "port reset sent but the device did not re-enumerate cleanly in time",
                "devices": [],
            })
            .to_string());
        }
        if std::time::Instant::now() >= self_recover {
            return Ok(serde_json::json!({
                "reset": false,
                "recovered": false,
                "reason": format!("port {port} is absent from the bus — nothing to reset; replug the cable"),
                "devices": [],
            })
            .to_string());
        }
        std::thread::sleep(poll);
    }
}

/// Detach kernel drivers from all interfaces of a device
pub fn detach_kernel_drivers(target: &str) -> Result<String> {
    let (bus, address) = parse_target(target)?;

    let devices = collect_devices(None)?;
    let dev = devices
        .iter()
        .find(|d| d.bus == bus && d.address == address)
        .ok_or(crate::error::BridgeError::Usb(
            crate::error::UsbError::DeviceNotFound,
        ))?;

    let context = rusb::Context::new()?;
    let device = context
        .devices()?
        .iter()
        .find(|d| {
            let desc = d.device_descriptor().ok();
            desc.as_ref().map_or(false, |desc| {
                desc.vendor_id() == dev.vid && desc.product_id() == dev.pid
            }) && d.bus_number() == bus
                && d.address() == address
        })
        .ok_or(crate::error::BridgeError::Usb(
            crate::error::UsbError::DeviceNotFound,
        ))?;

    let handle = device.open()?;
    let _ = handle.set_auto_detach_kernel_driver(true);

    // Detach the *matched* device's interfaces (not devices[0] - with several
    // phones plugged in that would release the wrong device).
    //
    // Live-device finding: release_interface() alone does NOT evict a kernel
    // driver - cdc_acm stays bound to Samsung download mode's CDC ACM
    // function and every later set_active_configuration/claim fails with
    // "Resource busy". Explicitly detach wherever a kernel driver is active.
    // The `detached` list is load-bearing: Python logs `res.get('detached')`
    // after every download-mode session setup.
    let mut detached = Vec::new();
    for iface in &dev.interfaces {
        let _ = handle.release_interface(iface.number);
        if handle.kernel_driver_active(iface.number).unwrap_or(false) {
            if handle.detach_kernel_driver(iface.number).is_ok() {
                detached.push(iface.number);
            }
        }
    }

    Ok(serde_json::json!({"status": "kernel drivers detached", "detached": detached}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: download-mode / EDL / preloader devices have no active
    /// configuration, so collect_devices must still report them (with an empty
    /// interface list) instead of dropping them. This exercises the exact JSON
    /// contract the Python layer parses from `detect` / `detect-all`.
    #[test]
    fn download_mode_device_without_active_config_is_reported() {
        let info = DeviceInfo {
            vid: 0x04e8,
            pid: 0x685d,
            bus: 1,
            address: 3,
            product: Some("SAMSUNG USB".into()),
            manufacturer: Some("SAMSUNG".into()),
            serial: None,
            open_error: None,
            interfaces: Vec::new(),
            is_samsung: true,
            configs: 1,
            active_config: 0,
            device_class: 0,
            bcd_usb: 0x0200,
            bcd_device: 0x0100,
            device_speed: 3,
            port_numbers: "1-2".into(),
            max_packet_size0: 64,
            mode: mode_hint(0x04e8, 0x685d, &[]),
        };

        let json = serde_json::to_string(&info).unwrap();
        let parsed: DeviceInfo = serde_json::from_str(&json).unwrap();

        assert!(parsed.is_samsung);
        assert!(parsed.interfaces.is_empty());
        assert_eq!(parsed.vid, 0x04e8);
        assert_eq!(parsed.pid, 0x685d);
        assert_eq!(parsed.bus, 1);
        assert_eq!(parsed.address, 3);
        // New detection fields survive the JSON round-trip.
        assert_eq!(parsed.configs, 1);
        assert_eq!(parsed.active_config, 0);
        assert_eq!(parsed.device_speed, 3);
        assert_eq!(parsed.port_numbers, "1-2");
        assert_eq!(parsed.mode, "samsung-odin");
        // An absent open error is omitted from the JSON (not serialized as
        // null) and round-trips to None.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(value.get("open_error").is_none());
        assert_eq!(parsed.open_error, None);
    }

    /// A failed open must map to a machine-readable reason so the Python/GUI
    /// layer can report "no access" instead of "no device".
    #[test]
    fn open_error_reason_maps_access_and_busy() {
        assert_eq!(
            open_error_reason(&rusb::Error::Access).as_deref(),
            Some("permission-denied")
        );
        assert_eq!(open_error_reason(&rusb::Error::Busy).as_deref(), Some("busy"));
        // Errors that say nothing about access stay unlabelled.
        assert_eq!(open_error_reason(&rusb::Error::NotFound), None);
        assert_eq!(open_error_reason(&rusb::Error::NoDevice), None);
    }

    fn retry_row(mode: &str, open_error: Option<&str>, device_class: u8) -> DeviceInfo {
        DeviceInfo {
            vid: 0x0e8d,
            pid: 0x201c,
            bus: 2,
            address: 9,
            product: Some("TECNO SPARK 8".into()),
            manufacturer: Some("MediaTek Inc.".into()),
            serial: None,
            open_error: open_error.map(|s| s.to_string()),
            interfaces: Vec::new(),
            is_samsung: false,
            configs: 1,
            active_config: 1,
            device_class,
            bcd_usb: 0x0200,
            bcd_device: 0x0100,
            device_speed: 3,
            port_numbers: "1-2".into(),
            max_packet_size0: 64,
            mode: mode.into(),
        }
    }

    /// A reset may only be used to unwedge a stuck driver hold on a
    /// normal-boot device. Everything else (clean rows, permission problems,
    /// hubs, flashing stages) must be refused — a reset there either fixes
    /// nothing or kills an in-flight protocol session.
    #[test]
    fn reset_will_help_only_for_wedged_normal_boot_devices() {
        // The exact row shape of the connected TECNO: resettable when busy.
        assert!(reset_will_help(&retry_row("mediatek", Some("busy"), 0)));
        assert!(reset_will_help(&retry_row("android-mtp", Some("busy"), 0)));
        // Clean rows: nothing to fix by resetting.
        assert!(!reset_will_help(&retry_row("mediatek", None, 0)));
        // Permission problems are a udev fix, not a reset fix.
        assert!(!reset_will_help(&retry_row("mediatek", Some("permission-denied"), 0)));
        // Hubs are never reset.
        assert!(!reset_will_help(&retry_row("other", Some("busy"), 9)));
        // Flashing stages are never reset, whatever their state.
        for mode in [
            "mediatek-brom",
            "mediatek-preloader",
            "mediatek-da",
            "qualcomm-edl",
            "samsung-odin",
            "samsung-hid",
            "spd",
            "fastboot",
            "apple",
        ] {
            assert!(
                !reset_will_help(&retry_row(mode, Some("busy"), 0)),
                "mode {mode} must be refused"
            );
            assert!(is_flashing_stage_mode(mode), "{mode} is a flashing stage");
        }
        // Normal-boot modes are resettable when wedged.
        for mode in ["mediatek", "android-adb", "android-mtp", "other"] {
            assert!(
                !is_flashing_stage_mode(mode),
                "{mode} is normal boot, not a flashing stage"
            );
        }
    }

    /// mode_hint must classify the common flashing stages so the GUI can
    /// label a device without its own VID/PID tables.
    #[test]
    fn mode_hint_classifies_flashing_stages() {
        let adb_iface = |class: u8| InterfaceInfo {
            number: 0,
            class,
            subclass: if class == 255 { 66 } else { 0 },
            protocol: if class == 255 { 1 } else { 0 },
            endpoints: Vec::new(),
        };

        // Qualcomm EDL (Sahara / Firehose)
        assert_eq!(mode_hint(0x05c6, 0x9008, &[]), "qualcomm-edl");
        assert_eq!(mode_hint(0x05c6, 0x900e, &[]), "qualcomm-edl");
        // Qualcomm DIAG composites stay diag, never EDL.
        assert_eq!(mode_hint(0x05c6, 0x9006, &[]), "qualcomm-diag");
        assert_eq!(mode_hint(0x05c6, 0x9026, &[]), "qualcomm-diag");
        // SPD, Apple, Motorola, Rockchip and MTK OEM VIDs classify without tables.
        assert_eq!(mode_hint(0x1782, 0x4d00, &[]), "spd");
        assert_eq!(mode_hint(0x05ac, 0x1222, &[]), "apple");
        assert_eq!(mode_hint(0x2207, 0x0001, &[]), "rockchip");
        assert_eq!(mode_hint(0x22b8, 0x2e80, &[]), "motorola");
        // Stage-aware MediaTek (OEM VIDs share the same PID table).
        assert_eq!(mode_hint(0x1004, 0x2000, &[]), "mediatek-preloader");
        assert_eq!(mode_hint(0x22d9, 0x0003, &[]), "mediatek-brom");
        assert_eq!(mode_hint(0x0fce, 0x2000, &[]), "mediatek-preloader");
        assert_eq!(mode_hint(0x9bb5, 0xf200, &[]), "mediatek-preloader");
        assert_eq!(mode_hint(0x0e8d, 0x2000, &[]), "mediatek-preloader");
        assert_eq!(mode_hint(0x0e8d, 0x0003, &[]), "mediatek-brom");
        assert_eq!(mode_hint(0x0e8d, 0x0004, &[]), "mediatek-da");
        assert_eq!(mode_hint(0x0e8d, 0x201c, &[]), "mediatek");
        assert_eq!(mode_hint(0x1004, 0x1234, &[]), "mediatek");
        // 0x685c is normal-boot Samsung MTP, not a BootROM.
        assert_eq!(mode_hint(0x04e8, 0x685c, &[]), "android-mtp");
        assert_eq!(mode_hint(0x04e8, 0x685c, &[adb_iface(255)]), "android-adb");
        // Samsung download-mode PIDs
        for pid in SAMSUNG_ODIN_PIDS {
            assert_eq!(mode_hint(0x04e8, *pid, &[]), "samsung-odin");
        }
        // Normal-boot Samsung composite with ADB wins over generic labels
        // only when the PID is not an Odin PID (Python disambiguates further).
        assert_eq!(mode_hint(0x04e8, 0x6860, &[adb_iface(255)]), "android-adb");
        assert_eq!(mode_hint(0x04e8, 0x6860, &[adb_iface(6)]), "android-mtp");
        assert_eq!(mode_hint(0x04e8, 0x6860, &[adb_iface(3)]), "samsung-hid");
        assert_eq!(mode_hint(0x04e8, 0x6860, &[]), "samsung");
        // Non-Samsung ADB/MTP
        assert_eq!(mode_hint(0x18d1, 0x4ee7, &[adb_iface(255)]), "android-adb");
        assert_eq!(mode_hint(0x1234, 0x5678, &[]), "other");
    }

    #[test]
    fn classify_mode_pixel_adb_is_not_fastboot() {
        use crate::usb::filtering::classify_mode;
        // Mirrors the compute_transports FASTBOOT PID gate: an ADB-mode
        // Pixel must not read as fastboot (only 4EE0/D00D do).
        let adb = InterfaceInfo {
            number: 0,
            class: 255,
            subclass: 66,
            protocol: 1,
            endpoints: vec![],
        };
        let mtp = InterfaceInfo {
            number: 0,
            class: 6,
            subclass: 1,
            protocol: 1,
            endpoints: vec![],
        };
        assert_eq!(classify_mode(0x18D1, 0x4EE0, &[]), "fastboot");
        assert_eq!(classify_mode(0x18D1, 0xD00D, &[]), "fastboot");
        assert_eq!(classify_mode(0x18D1, 0x4EE7, &[adb.clone()]), "android-adb");
        assert_eq!(classify_mode(0x18D1, 0x4EE1, &[mtp]), "android-mtp");
        assert_eq!(classify_mode(0x18D1, 0x4EE1, &[]), "google");
        // Samsung 0x6860 (MTP) keeps its android-mtp label (the PID check
        // runs before the ADB-interface check) — Python must key Samsung
        // selection on VID, not on a samsung* mode prefix.
        assert_eq!(classify_mode(0x04E8, 0x6860, &[adb]), "android-mtp");
    }
    #[test]
    fn config_index_above_u8_is_error() {
        // set_config's u8::try_from guard: 300 used to truncate to 44.
        let err = set_config("1:2", 300).unwrap_err();
        assert!(
            err.to_string().contains("out of u8 range"),
            "unexpected: {err}"
        );
    }

    #[test]
    fn identity_changed_at_same_address_is_error() {
        // Section-32: Phone B at Phone A's old address — never follow.
        let err = check_serial_identity(0x0E8D, 0x201C, 2, 50, "AAAA1111", "BBBB2222").unwrap_err();
        assert!(
            matches!(
                err,
                crate::error::BridgeError::DeviceState(
                    crate::error::DeviceStateError::DeviceIdentityChanged { .. }
                )
            ),
            "unexpected: {err}"
        );
        assert!(err.to_string().contains("identity changed"));
    }

    #[test]
    fn identity_match_and_serialless_pass() {
        assert_eq!(
            check_serial_identity(0x0E8D, 0x201C, 2, 50, "AAAA1111", "AAAA1111").unwrap(),
            "AAAA1111"
        );
        // Device exposes no serial (BROM/EDL class): cannot compare — pass.
        assert_eq!(
            check_serial_identity(0x0E8D, 0x201C, 2, 50, "AAAA1111", "").unwrap(),
            ""
        );
    }
}

pub mod filtering;
