//! Samsung Download mode ("Odin" protocol) engine — native Rust.
//!
//! This module is the complete, self-contained replacement for Samsung's
//! proprietary `odin4` Linux binary. The odin4 bugs and failure modes it
//! corrects (each verified on live devices):
//!
//! 1. One-session-per-plug: odin4 burns the single Loke session and goes
//!    deaf until replug. We rescue with blind EndSession + USB port reset.
//! 2. Stale `-d /dev/bus/usb` path on re-enumeration ("usb device Fail").
//!    We re-resolve targets by stable port path instead of pinning.
//! 3. cdc_acm / ModemManager holding the CDC ACM port ("Resource busy").
//!    We detach kernel drivers BEFORE set_config and retry claims.
//! 4. Small buffer reads -> LIBUSB_ERROR_OVERFLOW (full-size bulk packets).
//! 5. md5 trailer mis-parse (two-space/newline variant) -> aborted flash.
//!    Native fwtar:: verifies the trailer with a real digest round-trip.
//! 6. Per-file total-byte declarations make the 4th+ commit fail -5
//!    (running received-byte counter). We declare the GRAND total once.
//! 7. up_param commit poisons the next write. We force it last.
//! 8. is_last=1 closes the flash context -> next commit fails -5. We send
//!    it only on the session's true final partition.
//! 9. "Secure check fail" at boot without boot_update in EndSequence.
//!    We always set boot_update for bootloader/firmware partitions.
//! 10. EndSequence -5 while the device validates async md5hdr. We retry
//!     with exponential backoff instead of failing.
//! 11. ZLP (zero-length packet) expectations changed across successive
//!     firmware releases. We send the explicit ZLP odin4 sent with the
//!     EndSequence empty transfer, keeping packet-boundary semantics exact.
//!
//! Naming: module file is sam_download.rs (Rust forbids dashes in module
//! names); the protocol and CLI names keep the odin-* prefixes for
//! compatibility with the Python bridge and existing scripts.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde_json::json;

use crate::error::{BridgeError, Result};
use crate::usb;

// Protocol reference: the Heimdall project (MIT) - the reverse-engineered
// Samsung download protocol.

const CTRL_SESSION: u32 = 0x64;
const CTRL_PIT_FILE: u32 = 0x65;
#[allow(dead_code)]
const CTRL_FILE_TRANSFER: u32 = 0x66;
const CTRL_END_SESSION: u32 = 0x67;
const CTRL_DEVINFO: u32 = 0x69;
const CTRL_DDP: u32 = 0x6a;

// Session subcommands (0x64) beyond Begin/TotalBytes/PacketSize.
const SESSION_NAND_ERASE: u32 = 0x07;
const SESSION_T_FLASH: u32 = 0x08;
const SESSION_SALES_CODE: u32 = 0x09;
// Close-connection subcommands (0x67).
const CLOSE_END_SESSION: u32 = 0x00;
const CLOSE_REBOOT: u32 = 0x01;
const CLOSE_REBOOT_TO_DOWNLOAD: u32 = 0x02;
// Transmit subcommands (0x66).
const TRANSMIT_FLASH: u32 = 0x00;
const TRANSMIT_SEQUENCE_FLASH: u32 = 0x02;
const TRANSMIT_END_SEQUENCE_FLASH: u32 = 0x03;
const TRANSMIT_FLASH_COMPRESSED: u32 = 0x05;
const TRANSMIT_SEQUENCE_COMPRESSED: u32 = 0x06;
const TRANSMIT_END_SEQUENCE_COMPRESSED: u32 = 0x07;
// Dynamic-partition (DDP) subcommands (0x6a).
const DDP_CHECK_SUPER_SIZE: u32 = 0x00;

const RESP_SESSION: u32 = 0x64;
const RESP_PIT_FILE: u32 = 0x65;

#[allow(dead_code)]
const PIT_REQUEST_FLASH: u32 = 0x00;
const PIT_REQUEST_DUMP: u32 = 0x01;
const PIT_REQUEST_PART: u32 = 0x02;
const PIT_REQUEST_END: u32 = 0x03;

#[allow(dead_code)]
const FILE_REQUEST_FLASH: u32 = 0x00;

const PACKET_SIZE: usize = 1024;
const RECV_PART_SIZE: usize = 512;

/// Sanity ceiling for a PIT dump: 512 entries * 132 B + header is ~67.8 KiB.
/// Anything above this from the size query means the firmware sent garbage
/// (or an ack code) instead of a byte count.
const PIT_MAX_BYTES: usize =
    crate::pit::HEADER_SIZE + crate::pit::MAX_SANE_ENTRIES as usize * crate::pit::ENTRY_SIZE;

#[derive(Debug)]
struct OdinError(String);

impl std::fmt::Display for OdinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<std::io::Error> for OdinError {
    fn from(e: std::io::Error) -> Self {
        OdinError(e.to_string())
    }
}

impl From<String> for OdinError {
    fn from(e: String) -> Self {
        OdinError(e)
    }
}

impl From<crate::error::BridgeError> for OdinError {
    fn from(e: crate::error::BridgeError) -> Self {
        OdinError(e.to_string())
    }
}

impl From<rusb::Error> for OdinError {
    fn from(e: rusb::Error) -> Self {
        OdinError(e.to_string())
    }
}

type OdinResult<T> = std::result::Result<T, OdinError>;

fn err<T>(msg: impl Into<String>) -> OdinResult<T> {
    Err(OdinError(msg.into()))
}

struct Device {
    handle: rusb::DeviceHandle<rusb::Context>,
    in_ep: u8,
    out_ep: u8,
    /// Stable USB root-port path ("1-2-3") of the physical port the device
    /// sits on. bus:addr changes when the device re-enumerates after a reset
    /// or hub renumbering; the port path does not, so recovery can find the
    /// same device again without asking the user to replug.
    port_path: Option<String>,
}

impl Device {
    /// USB-level port reset. Forces the bootloader to re-enumerate without
    /// touching the cable - the only reliable way to unwedge a Loke that
    /// stopped answering after a desynced session.
    fn reset_port(&self) -> bool {
        self.handle.reset().is_ok()
    }

    /// Clear a halted bulk endpoint pair. A single EPIPE stall leaves the
    /// endpoint toggle wedged and makes every later bulk transfer fail with
    /// "pipe error" until the halt is cleared.
    fn clear_halt_pair(&self) {
        let _ = self.handle.clear_halt(self.in_ep);
        let _ = self.handle.clear_halt(self.out_ep);
    }

    /// Raw USB control write (LOKE handshake path). Interface index is
    /// always 0; the error surfaces as the plain libusb error string.
    fn control_write(
        &self,
        rt: u8,
        req: u8,
        value: u16,
        data: &[u8],
        timeout: Duration,
    ) -> OdinResult<()> {
        self.handle
            .write_control(rt, req, value, 0, data, timeout)
            .map(|_| ())
            .map_err(OdinError::from)
    }

    /// Raw USB control read (LOKE handshake path). Interface index is
    /// always 0; returns the first `n` transferred bytes.
    fn control_read(
        &self,
        rt: u8,
        req: u8,
        value: u16,
        len: usize,
        timeout: Duration,
    ) -> OdinResult<Vec<u8>> {
        let mut buf = vec![0u8; len];
        let n = self
            .handle
            .read_control(rt, req, value, 0, &mut buf, timeout)
            .map_err(OdinError::from)?;
        buf.truncate(n);
        Ok(buf)
    }

    /// Direct endpoint bulk read (MTK download-agent raw PIT path). Fills
    /// up to `buf.len()` bytes and returns how many arrived.
    fn read_bulk_ep(&self, buf: &mut [u8], timeout: Duration) -> OdinResult<usize> {
        self.handle
            .read_bulk(self.in_ep, buf, timeout)
            .map_err(OdinError::from)
    }
}

/// Transport seam between the Odin framing/session layer and the USB device.
/// `Device` is the real implementation; tests script a mock so the protocol
/// ladder, session negotiation, flash geometry and PIT transfer are all
/// verifiable without hardware. Monomorphized generics only - the hot path
/// keeps zero runtime overhead.
trait OdinTransport {
    fn send_raw(&self, data: &[u8]) -> OdinResult<()>;
    fn send_raw_fast(&self, data: &[u8]) -> OdinResult<()>;
    fn recv_raw(&self, len: usize, timeout: u64) -> OdinResult<Vec<u8>>;
    /// Only the concrete `open_and_handshake` recovery ladder resets the port
    /// (on the real `Device`, via the inherent method); the trait keeps the
    /// seam so mocks can record resets symmetrically with `clear_halt_pair`.
    #[allow(dead_code)]
    fn reset_port(&self) -> bool;
    fn clear_halt_pair(&self);
    /// Raw USB control transfer (used only by the LOKE control handshake).
    fn control_write(
        &self,
        rt: u8,
        req: u8,
        value: u16,
        data: &[u8],
        timeout: Duration,
    ) -> OdinResult<()>;
    fn control_read(
        &self,
        rt: u8,
        req: u8,
        value: u16,
        len: usize,
        timeout: Duration,
    ) -> OdinResult<Vec<u8>>;
    /// Direct endpoint bulk read (used only by the MTK download-agent raw PIT read).
    fn read_bulk_ep(&self, buf: &mut [u8], timeout: Duration) -> OdinResult<usize>;
}

/// The real transport delegates to the inherent `Device` methods - the
/// single source of wire logic, no duplication.
impl OdinTransport for Device {
    fn send_raw(&self, data: &[u8]) -> OdinResult<()> {
        Device::send_raw(self, data)
    }
    fn send_raw_fast(&self, data: &[u8]) -> OdinResult<()> {
        Device::send_raw_fast(self, data)
    }
    fn recv_raw(&self, len: usize, timeout: u64) -> OdinResult<Vec<u8>> {
        Device::recv_raw(self, len, timeout)
    }
    fn reset_port(&self) -> bool {
        Device::reset_port(self)
    }
    fn clear_halt_pair(&self) {
        Device::clear_halt_pair(self)
    }
    fn control_write(
        &self,
        rt: u8,
        req: u8,
        value: u16,
        data: &[u8],
        timeout: Duration,
    ) -> OdinResult<()> {
        Device::control_write(self, rt, req, value, data, timeout)
    }
    fn control_read(
        &self,
        rt: u8,
        req: u8,
        value: u16,
        len: usize,
        timeout: Duration,
    ) -> OdinResult<Vec<u8>> {
        Device::control_read(self, rt, req, value, len, timeout)
    }
    fn read_bulk_ep(&self, buf: &mut [u8], timeout: Duration) -> OdinResult<usize> {
        Device::read_bulk_ep(self, buf, timeout)
    }
}

/// One structured recovery-ladder event, emitted as a JSON line so the
/// GUI/bench can record every reset/claim/handshake step (alongside the
/// human-readable lines).
fn recovery_event(step: &str, ok: bool, detail: &str) {
    let detail = detail.replace('\\', "\\\\").replace('"', "\\\"");
    eprintln!("[recovery] {{\"step\":\"{step}\",\"ok\":{ok},\"detail\":\"{detail}\"}}");
}

/// Open the device and reach LOKE handshake, resilient to wedged sessions.
///
/// Escalation ladder on failure:
///   1. blind EndSession rescue (inside handshake()) - unwedges sessions
///      left open by a previous process;
///   2. USB port reset + reopen - forces fresh enumeration without replug.
fn open_and_handshake(target: &str) -> OdinResult<Device> {
    let mut last_err = String::from("unknown");
    let mut port_path: Option<String> = None;
    for attempt in 0..3 {
        // Re-resolve by the captured physical port path: after a reset the
        // device re-enumerates at a new bus:addr and the caller's target
        // string would otherwise read as "device not found".
        match open_device_with_port(target, port_path.as_deref()) {
            Ok(dev) => {
                port_path = dev.port_path.clone();
                recovery_event("open", true, &format!("attempt {attempt}"));
                match handshake(&dev) {
                    Ok(()) => return Ok(dev),
                    Err(e) => {
                        last_err = e.to_string();
                        eprintln!("[open] handshake failed (attempt {attempt}): {e}");
                        // Clear any halted endpoints before escalating: one
                        // EPIPE otherwise makes every later bulk write fail.
                        dev.clear_halt_pair();
                        if !crate::error::cancel_requested() && attempt < 2 {
                            if dev.reset_port() {
                                recovery_event(
                                    "port_reset",
                                    true,
                                    "USB port reset issued; waiting for re-enumeration",
                                );
                                eprintln!(
                                    "[open] USB port reset issued; waiting for re-enumeration..."
                                );
                                std::thread::sleep(Duration::from_millis(1800));
                            } else {
                                recovery_event("port_reset", false, "USB port reset failed");
                            }
                        }
                        // dev dropped here -> handle closed before reopen
                    }
                }
            }
            Err(e) => {
                // Device may be re-enumerating after our own reset: wait+retry.
                last_err = e.to_string();
                eprintln!("[open] device not found (attempt {attempt}): {e}");
                recovery_event("open", false, &format!("attempt {attempt}"));
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(1200));
                }
            }
        }
    }
    err(format!("{last_err} (rescue incl. USB reset attempted)"))
}

/// Parse `vid:pid@bus:addr` into the vendor id and USB location.
fn parse_target_loc(target: &str) -> OdinResult<(u16, u8, u8)> {
    let wanted: Vec<&str> = target.split('@').collect();
    if wanted.len() != 2 {
        return err("target must be vid:pid@bus:addr");
    }
    let vid = u16::from_str_radix(wanted[0].split(':').next().unwrap_or(""), 16)
        .map_err(|_| OdinError("bad vid".into()))?;
    let loc: Vec<&str> = wanted[1].split(':').collect();
    if loc.len() != 2 {
        return err("target must be vid:pid@bus:addr");
    }
    let bus: u8 = loc[0].parse().map_err(|_| OdinError("bad bus".into()))?;
    let addr: u8 = loc[1].parse().map_err(|_| OdinError("bad addr".into()))?;
    Ok((vid, bus, addr))
}

/// Resolve the device to operate on. `bus:addr` is the caller's handle, but
/// a port reset re-enumerates the device at a new address while the physical
/// USB port path ("1-2-3") stays the same - so recovery passes the captured
/// path and we find the same port again instead of reporting "device not
/// found". Prefers an entry with interfaces (configured) when several match.
fn locate_device<'a>(
    devices: &'a [crate::config::DeviceInfo],
    vid: u16,
    bus: u8,
    addr: u8,
    port_path: Option<&str>,
) -> Option<&'a crate::config::DeviceInfo> {
    // A captured physical port path is authoritative: after a reset the old
    // bus:addr may be gone (or reassigned to a different device), while the
    // port path still points at the device we were servicing.
    if let Some(path) = port_path.filter(|p| !p.is_empty()) {
        if let Some(d) = devices
            .iter()
            .filter(|d| d.vid == vid && d.port_numbers == path)
            .max_by_key(|d| (!d.interfaces.is_empty()) as u8)
        {
            return Some(d);
        }
    }
    devices
        .iter()
        .find(|d| d.vid == vid && d.bus == bus && d.address == addr)
}

fn open_device(target: &str) -> OdinResult<Device> {
    open_device_with_port(target, None)
}

fn open_device_with_port(target: &str, port_path: Option<&str>) -> OdinResult<Device> {
    let (vid, bus, addr) = parse_target_loc(target)?;
    let devices = usb::collect_devices(Some(0x04e8))?;
    let mut target_dev = locate_device(&devices, vid, bus, addr, port_path)
        .cloned()
        .ok_or_else(|| OdinError("device not found (is it in download mode?)".into()))?;
    let port_path: Option<String> =
        Some(target_dev.port_numbers.clone()).filter(|p| !p.is_empty());

    // Some download-mode enumerations come up unconfigured (config value 0,
    // no interfaces). libusb refuses to claim interfaces until a
    // configuration is active, so set config 1 and re-enumerate. Windows'
    // usbccgp does this automatically; on Linux it takes an explicit call.
    if target_dev.interfaces.is_empty() {
        let bus = target_dev.bus;
        let addr = target_dev.address;
        let ctx2 = rusb::Context::new().map_err(|e| OdinError(format!("libusb: {e}")))?;
        if let Some(d) = ctx2
            .devices()
            .map_err(|e| OdinError(format!("libusb: {e}")))?
            .iter()
            .find(|d| d.bus_number() == bus && d.address() == addr)
        {
            if let Ok(h) = d.open() {
                recovery_event(
                    "set_config_1",
                    true,
                    "unconfigured device: issuing set_config(1)",
                );
                let _ = h.set_active_configuration(1);
                std::thread::sleep(std::time::Duration::from_millis(600));
            }
        }
        let devices2 = usb::collect_devices(Some(0x04e8))?;
        // The device can re-enumerate with a new address after set_config:
        // resolve by physical port path as well.
        let reenumerated =
            locate_device(&devices2, vid, bus, addr, port_path.as_deref()).cloned();
        recovery_event(
            "reenumerate",
            reenumerated.is_some(),
            "device lookup after set_config(1) on unconfigured device",
        );
        target_dev = reenumerated
            .ok_or_else(|| {
                OdinError(
                    "device still unconfigured after set_config(1) - replug cable, re-enter Download Mode"
                        .into(),
                )
            })?;
        if target_dev.interfaces.is_empty() {
            return Err(OdinError(
                "no CDC data interface (device returned no endpoints after config)".into(),
            ));
        }
    }

    let iface = target_dev
        .interfaces
        .iter()
        .find(|i| i.class == 10)
        .or_else(|| {
            target_dev.interfaces.iter().find(|i| {
                i.endpoints
                    .iter()
                    .any(|e| e.transfer_type == "bulk" && e.direction == "out")
                    && i.endpoints
                        .iter()
                        .any(|e| e.transfer_type == "bulk" && e.direction == "in")
            })
        })
        .ok_or(OdinError("no CDC data interface".into()))?;
    let in_ep = iface
        .endpoints
        .iter()
        .find(|e| e.direction == "in" && e.transfer_type == "bulk")
        .map(|e| e.address)
        .ok_or(OdinError("no bulk IN".into()))?;
    let out_ep = iface
        .endpoints
        .iter()
        .find(|e| e.direction == "out" && e.transfer_type == "bulk")
        .map(|e| e.address)
        .ok_or(OdinError("no bulk OUT".into()))?;

    let context = rusb::Context::new().map_err(|e| OdinError(format!("libusb: {e}")))?;
    use rusb::UsbContext;
    let handle = context
        .devices()?
        .iter()
        .find(|d| {
            let desc = d.device_descriptor().ok();
            desc.as_ref().map_or(false, |desc| {
                desc.vendor_id() == vid && desc.product_id() == target_dev.pid
            }) && d.bus_number() == target_dev.bus
                && d.address() == target_dev.address
        })
        .ok_or(OdinError("device not found".into()))?
        .open()?;

    handle
        .set_auto_detach_kernel_driver(true)
        .map_err(|e| OdinError(format!("auto detach: {e}")))?;
    // Evict kernel drivers BEFORE touching configuration: cdc_acm (and
    // ModemManager probes) bind Samsung download mode's CDC ACM function,
    // and set_active_configuration fails with EBUSY ("Resource busy") while
    // any driver is bound. auto-detach only applies at claim time, which is
    // too late for the set_config call below.
    let mut detached = 0usize;
    for i in &target_dev.interfaces {
        if handle.kernel_driver_active(i.number).unwrap_or(false) {
            let _ = handle.detach_kernel_driver(i.number);
            detached += 1;
        }
    }
    recovery_event(
        "detach_drivers",
        true,
        &format!("{detached} kernel driver(s) detached before set_config"),
    );
    // Some download-mode enumerations come up unconfigured (config value 0);
    // libusb refuses to claim interfaces until a configuration is active.
    // Setting configuration 1 before claiming mirrors what Windows' usbccgp
    // does automatically and un-breaks those devices. Skip the call when
    // config 1 is already active - a redundant set_config can itself return
    // EBUSY on some kernels.
    let need_config = handle
        .active_configuration()
        .map(|c| c != 1)
        .unwrap_or(true);
    if need_config {
        match handle.set_active_configuration(1) {
            Ok(()) => recovery_event("set_config_1", true, "configuration 1 activated"),
            Err(e) => {
                recovery_event("set_config_1", false, &format!("set_config(1): {e}"));
                eprintln!("[odin] set_active_configuration(1): {e}");
            }
        }
    }
    // Claim with retries: cdc_acm/ModemManager can re-bind the CDC ACM
    // function between our detach and the claim (the classic "Resource busy"
    // race on Samsung download mode). Re-evict before every attempt instead
    // of failing on the first EBUSY.
    let mut last_err = String::from("claim iface: unknown");
    for attempt in 0..4 {
        let mut detached = 0usize;
        for i in &target_dev.interfaces {
            if handle.kernel_driver_active(i.number).unwrap_or(false) {
                let _ = handle.detach_kernel_driver(i.number);
                detached += 1;
            }
        }
        if detached > 0 {
            recovery_event(
                "detach_drivers",
                true,
                &format!("claim retry {attempt}: {detached} kernel driver(s) detached"),
            );
        }
        match handle.claim_interface(iface.number) {
            Ok(()) => {
                recovery_event("claim_interface", true, &format!("attempt {attempt}"));
                return Ok(Device {
                    handle,
                    in_ep,
                    out_ep,
                    port_path,
                });
            }
            Err(e) => {
                recovery_event(
                    "claim_interface",
                    false,
                    &format!("attempt {attempt}: {e}"),
                );
                last_err = format!("claim iface: {e}");
                if attempt < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            }
        }
    }
    Err(OdinError(last_err))
}

impl Device {
    fn send_raw(&self, data: &[u8]) -> OdinResult<()> {
        const WRITE_RETRIES: u32 = 3;
        let mut last_err: Option<String> = None;
        for attempt in 0..WRITE_RETRIES {
            let res = self
                .handle
                .write_bulk(self.out_ep, data, Duration::from_secs(10))
                .map_err(|e| OdinError(format!("bulk write: {e}")));
            match res {
                Ok(_) => return Ok(()),
                Err(e) => {
                    last_err = Some(e.to_string());
                    if is_transient_usb_error(&e.to_string()) {
                        eprintln!("[flash]   write retry {attempt}: {}", e.to_string().trim());
                        std::thread::sleep(std::time::Duration::from_millis(
                            50 * (attempt as u64 + 1),
                        ));
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(OdinError(
            last_err.unwrap_or_else(|| "bulk write failed".into()),
        ))
    }

    /// Single-shot write with a short timeout - used by the handshake probe
    /// so a stalled OUT endpoint costs 2s instead of 30s of retries.
    fn send_raw_fast(&self, data: &[u8]) -> OdinResult<()> {
        self.handle
            .write_bulk(self.out_ep, data, Duration::from_secs(2))
            .map(|_| ())
            .map_err(|e| OdinError(format!("bulk write: {e}")))
    }

    fn recv_raw(&self, len: usize, timeout: u64) -> OdinResult<Vec<u8>> {
        // Always read into at least a 512-byte buffer: Samsung download mode
        // (and MediaTek variants like the A14/A06) send full max-packet-size
        // bulk packets. Reading a smaller buffer makes libusb return
        // LIBUSB_ERROR_OVERFLOW even though the transfer succeeded.
        let buflen = len.max(512);
        let mut buf = vec![0u8; buflen];
        let n = self
            .handle
            .read_bulk(self.in_ep, &mut buf, Duration::from_secs(timeout))
            .map_err(|e| OdinError(format!("bulk read: {e}")))?;
        buf.truncate(n);
        Ok(buf)
    }

}

/// Handshake: send "ODIN", expect "LOKE".
///
/// Real-device finding: a process that exits mid-session (or a desynced
/// probe) leaves Loke believing a session is still active - it then
/// IGNORES the next "ODIN" until the USB device re-enumerates. Recovery
/// used to require unplug/replug. We instead send a blind EndSession
/// (0x67/0x00) between retry rounds, which unwedges the bootloader
/// without touching the cable.
fn handshake<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    // Ladder (cheap, non-destructive steps first):
    //   1. classic bulk "ODIN" probe (with one blind EndSession rescue);
    //   2. clear a halted endpoint pair (EPIPE) - one stall otherwise
    //      makes every later bulk call fail;
    //   3. the LOKE control-transfer handshake (0x40/0x01 wValue 0x0200
    //      "ODIN", 0xC0/0x01 read 4 bytes) some bootloaders answer when
    //      their bulk path is deaf;
    //   4. blind EndSession + RebootToDownload (0x67/0x00, 0x67/0x02) to
    //      force a fresh download-mode epoch, then a final bulk probe.
    let bulk_ok = handshake_bulk(dev, 2).is_ok();
    recovery_event("bulk_probe", bulk_ok, "ODIN bulk probe (2 rounds)");
    if bulk_ok {
        return Ok(());
    }
    eprintln!("[handshake] bulk probe failed; clearing endpoint halt and retrying");
    dev.clear_halt_pair();
    recovery_event("clear_halt", true, "bulk endpoint halt cleared");
    std::thread::sleep(Duration::from_millis(120));
    if handshake_bulk(dev, 1).is_ok() {
        return Ok(());
    }
    eprintln!("[handshake] bulk still silent; trying LOKE control handshake");
    let control_ok = handshake_control(dev, ).is_ok();
    recovery_event("control_handshake", control_ok, "LOKE control-transfer handshake");
    if control_ok {
        return Ok(());
    }
    eprintln!("[handshake] control handshake failed; issuing blind EndSession + reboot-to-download");
    let _ = send_control(dev, CTRL_END_SESSION, &CLOSE_END_SESSION.to_le_bytes());
    std::thread::sleep(Duration::from_millis(300));
    let _ = send_control(dev, CTRL_END_SESSION, &CLOSE_REBOOT_TO_DOWNLOAD.to_le_bytes());
    recovery_event("reboot_rescue", true, "blind EndSession + RebootToDownload sent");
    std::thread::sleep(Duration::from_millis(600));
    for _ in 0..4 {
        if dev.recv_raw(512, 1).is_err() {
            break;
        }
    }
    let final_ok = handshake_bulk(dev, 2).is_ok();
    recovery_event("final_probe", final_ok, "bulk probe after reboot rescue");
    if final_ok {
        return Ok(());
    }
    err(
        "Loke is not responding (handshake silent). Unplug the cable, wait 3 seconds, \
re-enter Download Mode (Vol Down + Vol Up + cable, then HOLD Volume Up on the Warning \
screen until the blue 'Downloading...' screen appears - a long press on recent models), \
then press Flash again - the flash resumes automatically. Knox Guard / MDM-locked units \
may show an extra lock screen before Download mode completes.",
    )
}

/// Bulk "ODIN" -> "LOKE" probe. `rounds` > 1 inserts a blind EndSession
/// rescue before the second round to unwedge a session left open by a
/// previous process.
fn handshake_bulk<T: OdinTransport>(dev: &T, rounds: usize) -> OdinResult<()> {
    for round in 0..rounds {
        if round > 0 {
            eprintln!("[handshake] rescue: sending blind EndSession");
            recovery_event("end_session_rescue", true, "blind EndSession sent between rounds");
            let _ = send_control(dev, CTRL_END_SESSION, &CLOSE_END_SESSION.to_le_bytes());
            std::thread::sleep(Duration::from_millis(300));
            // Drain any stale frames the rescue shook loose.
            for _ in 0..4 {
                if dev.recv_raw(512, 1).is_err() {
                    break;
                }
            }
        }
        // Drain any leftover frames from a previous session before ODIN.
        for _ in 0..4 {
            let r = dev.recv_raw(512, 1);
            match r {
                Ok(_) => continue,
                Err(_) => break, // no pending data
            }
        }
        let mut last_recv_err: Option<String> = None;
        let mut write_failed = false;
        for attempt in 0..2 {
            match dev.send_raw_fast(b"ODIN") {
                Ok(_) => {}
                Err(e) => {
                    // A stalled OUT endpoint means the firmware is deaf:
                    // retrying is pointless - escalate to port reset.
                    eprintln!("[handshake] send error attempt {attempt}: {e}");
                    write_failed = true;
                    break;
                }
            }
            match dev.recv_raw(7, 3) {
                Ok(resp) if resp.get(..4) == Some(b"LOKE") => return Ok(()),
                Ok(resp) => {
                    eprintln!(
                        "[handshake] attempt {attempt}: got {:?}, retrying",
                        resp.iter()
                            .map(|b| format!("{:02x}", b))
                            .collect::<Vec<_>>()
                            .join(" ")
                    );
                }
                Err(e) => {
                    last_recv_err = Some(e.to_string());
                    eprintln!("[handshake] recv error attempt {attempt}: {e}");
                }
            }
            std::thread::sleep(Duration::from_millis(80 * (attempt as u64 + 1)));
        }
        if write_failed {
            return err("handshake: OUT endpoint stalled (device needs reset)");
        }
        if round == 0 && last_recv_err.is_some() {
            continue; // one rescue round before giving up
        }
    }
    err("handshake: no LOKE response")
}

/// LOKE control-transfer handshake: control write 0x40/0x01 wValue 0x0200
/// with "ODIN", then control read 0xC0/0x01 expecting "LOKE". Some
/// bootloaders answer this path when their bulk endpoint stays silent.
fn handshake_control<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    let mut last: Option<String> = None;
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(120));
        }
        if let Err(e) = dev.control_write(0x40, 0x01, 0x0200, b"ODIN", Duration::from_secs(2)) {
            last = Some(format!("control write: {e}"));
            continue;
        }
        match dev.control_read(0xC0, 0x01, 0, 4, Duration::from_secs(3)) {
            Ok(resp) if resp.len() >= 4 && &resp[..4] == b"LOKE" => return Ok(()),
            Ok(resp) => last = Some(format!("control read: {} byte(s), not LOKE", resp.len())),
            Err(e) => last = Some(format!("control read: {e}")),
        }
    }
    err(format!(
        "control handshake failed: {}",
        last.unwrap_or_else(|| "unknown".into())
    ))
}

/// Pack a little-endian u32 control frame of the given type + payload.
fn control_frame(control_type: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0u8; PACKET_SIZE];
    frame[0..4].copy_from_slice(&control_type.to_le_bytes());
    for (i, chunk) in payload.chunks(4).enumerate() {
        let mut u = [0u8; 4];
        u.copy_from_slice(chunk);
        frame[4 + i * 4..8 + i * 4].copy_from_slice(&u);
    }
    frame
}

fn send_control<T: OdinTransport>(dev: &T, control_type: u32, payload: &[u8]) -> OdinResult<()> {
    let frame = control_frame(control_type, payload);
    dev.send_raw(&frame)
}

fn recv_response<T: OdinTransport>(dev: &T, expected_type: u32, timeout: u64) -> OdinResult<Vec<u8>> {
    let resp = dev.recv_raw(8, timeout)?;
    if resp.len() < 4 {
        return err("short response");
    }
    let rtype = u32::from_le_bytes([resp[0], resp[1], resp[2], resp[3]]);
    if rtype != expected_type {
        return err(format!("unexpected response type 0x{:x}", rtype));
    }
    Ok(resp)
}

fn begin_session<T: OdinTransport>(dev: &T) -> OdinResult<u32> {
    send_control(dev, CTRL_SESSION, &0u32.to_le_bytes())?;
    let resp = recv_response(dev, RESP_SESSION, 15)?;
    Ok(u32::from_le_bytes([resp[4], resp[5], resp[6], resp[7]]))
}

fn end_session<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    // kRequestEndSession = 0 (EndSessionPacket) - send end session control
    send_control(dev, CTRL_END_SESSION, &0u32.to_le_bytes())?;
    Ok(())
}

fn request_pit_dump<T: OdinTransport>(dev: &T) -> OdinResult<u32> {
    send_control(dev, CTRL_PIT_FILE, &PIT_REQUEST_DUMP.to_le_bytes())?;
    let resp = recv_response(dev, RESP_PIT_FILE, 15)?;
    let size = u32::from_le_bytes([resp[4], resp[5], resp[6], resp[7]]);
    Ok(size)
}

fn request_pit_part<T: OdinTransport>(dev: &T, index: u32) -> OdinResult<Vec<u8>> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&PIT_REQUEST_PART.to_le_bytes());
    payload.extend_from_slice(&index.to_le_bytes());
    send_control(dev, CTRL_PIT_FILE, &payload)?;
    dev.recv_raw(RECV_PART_SIZE, 15)
}

fn end_pit_transfer<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    send_control(dev, CTRL_PIT_FILE, &PIT_REQUEST_END.to_le_bytes())?;
    // Read the device's end-transfer verification response. Leaving it
    // queued poisons the NEXT operation in the same session: the stale
    // {0x65,...} frame gets consumed as PIT data (live-device finding -
    // second pit-dump came back 16 KB of shifted garbage).
    let _ = dev.recv_raw(512, 5)?;
    Ok(())
}

fn dump_pit<T: OdinTransport>(dev: &T) -> OdinResult<Vec<u8>> {
    let mut size = request_pit_dump(dev, )? as usize;
    if size > PIT_MAX_BYTES {
        // Implausible size: some firmwares return a raw ack instead of a
        // byte count. Ignore it and fall through to the streaming path,
        // which stops once the header magic + entry count are satisfied.
        eprintln!("[pit] implausible PIT size {size}, switching to streaming read");
        size = 0;
    }
    let mut pit = Vec::with_capacity(size.max(4096));
    if size == 0 {
        // Fallback for bootloaders that ACK the dump request without a
        // size: stream chunks until we can validate magic + entry count
        // or the device goes quiet.
        let mut idle = 0u32;
        while idle < 3 {
            match request_pit_part(dev, pit.len().div_ceil(RECV_PART_SIZE) as u32) {
                Ok(part) if !part.is_empty() => {
                    idle = 0;
                    pit.extend_from_slice(&part);
                    if pit.len() >= 8
                        && u32::from_le_bytes([pit[0], pit[1], pit[2], pit[3]]) == 0x12349876
                    {
                        let count =
                            u32::from_le_bytes([pit[4], pit[5], pit[6], pit[7]]) as usize;
                        let need =
                            crate::pit::HEADER_SIZE + count * crate::pit::ENTRY_SIZE;
                        if count > 0 && count <= 512 && pit.len() >= need.min(PIT_MAX_BYTES) {
                            break;
                        }
                    }
                }
                Ok(_) => idle += 1,
                Err(e) => {
                    eprintln!("[pit] streaming read stopped: {e}");
                    break;
                }
            }
        }
    } else {
        let transfer_count = size.div_ceil(RECV_PART_SIZE);
        for i in 0..transfer_count {
            let part = request_pit_part(dev, i as u32)?;
            pit.extend_from_slice(&part);
            if pit.len() >= size {
                break;
            }
        }
    }
    if pit.is_empty() {
        return err("PIT dump refused (size 0, no streamed data)");
    }
    // Trim to the exact PIT length when the header is valid; otherwise
    // keep whatever arrived (caller-side parsers re-validate).
    if pit.len() >= 8 && u32::from_le_bytes([pit[0], pit[1], pit[2], pit[3]]) == 0x12349876 {
        let count = u32::from_le_bytes([pit[4], pit[5], pit[6], pit[7]]) as usize;
        let need = crate::pit::HEADER_SIZE + count * crate::pit::ENTRY_SIZE;
        if count <= 512 && pit.len() > need {
            pit.truncate(need);
        }
    } else if size > 0 && pit.len() > size {
        pit.truncate(size);
    }
    end_pit_transfer(dev, )?;
    Ok(pit)
}

/// Device info extraction (cmd 0x69): dump model/serial/region/carrier.
/// 0x69/0x00 -> size, 0x69/0x01 + index -> 500-byte block, 0x69/0x02 -> end.
fn dump_device_info<T: OdinTransport>(dev: &T) -> OdinResult<Vec<u8>> {
    send_control(dev, CTRL_DEVINFO, &0u32.to_le_bytes())?;
    let resp = dev.recv_raw(8, 15)?;
    if resp.len() < 8 {
        return err("short device-info response");
    }
    let rtype = u32::from_le_bytes([resp[0], resp[1], resp[2], resp[3]]);
    let size = u32::from_le_bytes([resp[4], resp[5], resp[6], resp[7]]);
    if rtype != CTRL_DEVINFO {
        return err(format!("unexpected 0x69 response type 0x{:x}", rtype));
    }
    let size = size as usize;
    if size == 0 || size > 0x100000 {
        return err(format!("unexpected device-info size {size}"));
    }
    let mut data = Vec::with_capacity(size);
    let transfer_count = size.div_ceil(RECV_PART_SIZE);
    for i in 0..transfer_count {
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&(i as u32).to_le_bytes());
        send_control(dev, CTRL_DEVINFO, &payload)?;
        let part = dev.recv_raw(RECV_PART_SIZE, 15)?;
        data.extend_from_slice(&part);
        if data.len() >= size {
            break;
        }
    }
    data.truncate(size);
    send_control(dev, CTRL_DEVINFO, &2u32.to_le_bytes())?;
    Ok(data)
}

/// Device type query (0x64/0x01): returns the model string.
fn request_device_type<T: OdinTransport>(dev: &T) -> OdinResult<Vec<u8>> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_le_bytes());
    send_control(dev, CTRL_SESSION, &payload)?;
    dev.recv_raw(1024, 15)
}

/// Keep only printable ASCII, then pick the token that looks like a Samsung
/// model (SM-/GT-/SC-... or a compact alphanumeric string with a digit).
fn pick_model(clean: &str) -> String {
    for tok in clean.split_whitespace() {
        let t = tok.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        if t.starts_with("SM-") || t.starts_with("GT-") || t.starts_with("SC-") {
            return t.to_string();
        }
    }
    for tok in clean.split_whitespace() {
        let t = tok.trim_matches(|c: char| c == '\0');
        let n = t.chars().count();
        if n >= 4
            && t.chars().any(|c| c.is_ascii_digit())
            && t.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return t.to_string();
        }
    }
    clean.trim().to_string()
}

/// Read the device model string over the Odin protocol the same way the
/// desktop Odin shows it (session probe 0x64/0x01), falling back to the
/// 0x69 device-info dump. Runs in its own session so a probe that desyncs
/// one session (e.g. on old J3 firmware) does not affect other commands.
pub fn odin_model(target: &str) -> Result<String> {
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    begin_session(&dev).map_err(|e| e.to_string())?;

    let mut model = String::new();
    let mut info_bytes: Option<usize> = None;
    if let Ok(data) = request_device_type(&dev) {
        let ascii: String = data
            .iter()
            .map(|&b| {
                if (0x20..0x7f).contains(&b) {
                    b as char
                } else {
                    ' '
                }
            })
            .collect();
        model = pick_model(&ascii);
    }
    if model.is_empty() {
        match dump_device_info(&dev) {
            Ok(data) => {
                info_bytes = Some(data.len());
                let ascii: String = data
                    .iter()
                    .map(|&b| {
                        if (0x20..0x7f).contains(&b) {
                            b as char
                        } else {
                            ' '
                        }
                    })
                    .collect();
                model = pick_model(&ascii);
            }
            Err(e) => model = format!("(device info probe failed: {e})"),
        }
    }
    end_session(&dev).ok();

    Ok(serde_json::json!({
        "model": model,
        "info_bytes": info_bytes,
    })
    .to_string())
}

#[derive(Serialize)]
pub struct OdinSessionInfo {
    pub handshake: bool,
    pub session: bool,
    pub packet_size: u32,
}

pub fn odin_connect(target: &str) -> Result<String> {
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    let packet_size = begin_session(&dev).map_err(|e| e.to_string())?;
    // Close the session - a process that exits with an active session wedges
    // the bootloader until re-enumeration (real-device finding).
    if let Err(e) = end_session_v2(&dev) {
        eprintln!("[connect] end_session warning (non-fatal): {e}");
    }
    let info = OdinSessionInfo {
        handshake: true,
        session: true,
        packet_size,
    };
    let json = serde_json::to_string(&info).map_err(|e| e.to_string())?;
    Ok(json)
}

pub fn odin_pit(target: &str, out_file: Option<&str>) -> Result<String> {
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    begin_session(&dev).map_err(|e| e.to_string())?;
    let pit = dump_pit(&dev).map_err(|e| e.to_string())?;
    end_session(&dev).ok();

    if let Some(path) = out_file {
        std::fs::write(path, &pit).map_err(|e| e.to_string())?;
        return Ok(format!(
            "{{\"size\": {}, \"file\": \"{}\"}}",
            pit.len(),
            path
        ));
    }

    let full = pit
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<Vec<_>>()
        .join("");
    Ok(format!(
        "{{\"size\": {}, \"hex\": \"{}\"}}",
        pit.len(),
        full
    ))
}

/// MediaTek download-agent PIT dump. Samsung MTK devices (A14/A06 class)
/// answer the "ODIN" probe with the raw PIT bytes instead of "LOKE" - no
/// session control, no LOKE handshake. Stream the response until we have the
/// full PIT (28-byte header + count*132 bytes).
pub fn odin_pit_mtk(target: &str, out_file: Option<&str>) -> Result<String> {
    let dev = open_device(target).map_err(|e| e.to_string())?;
    let (count, pit) = odin_pit_mtk_dump(&dev).map_err(|e| e.to_string())?;
    odin_pit_mtk_output(&pit, count, out_file)
}

/// MTK download-agent raw PIT read, generic over the transport so the
/// probe-and-stream ladder is unit-testable against a scripted mock. Sends
/// the "ODIN" probe, streams raw bytes until the PIT is complete or the DA
/// goes quiet, validates the magic and truncates to header + count*entry.
/// Returns the entry count alongside the PIT bytes.
fn odin_pit_mtk_dump<T: OdinTransport>(dev: &T) -> OdinResult<(u32, Vec<u8>)> {
    dev.send_raw(b"ODIN")?;

    let mut pit = Vec::new();
    let mut buf = vec![0u8; 512];
    let mut cap = 0u32;
    let mut idle = 0u32;
    // Read until we have the full PIT or the DA goes quiet for a few packets.
    while idle < 3
        && pit.len() < (crate::pit::HEADER_SIZE + cap as usize * crate::pit::ENTRY_SIZE).min(64 * 1024)
    {
        match dev.read_bulk_ep(&mut buf, Duration::from_secs(2)) {
            Ok(n) => {
                if n == 0 {
                    idle += 1;
                    continue;
                }
                idle = 0;
                pit.extend_from_slice(&buf[..n]);
                if cap == 0 && pit.len() >= 8 {
                    cap = u32::from_le_bytes([pit[4], pit[5], pit[6], pit[7]]);
                }
            }
            Err(_) => idle += 1,
        }
    }

    if pit.len() < 8 || u32::from_le_bytes([pit[0], pit[1], pit[2], pit[3]]) != 0x12349876 {
        let preview = pit
            .iter()
            .take(32)
            .map(|b| format!("{:02x}", b))
            .collect::<Vec<_>>()
            .join(" ");
        return err(format!(
            "MTK PIT dump: bad response ({} bytes, no PIT magic: {preview}",
            pit.len()
        ));
    }

    let count = u32::from_le_bytes([pit[4], pit[5], pit[6], pit[7]]);
    let need = crate::pit::HEADER_SIZE + count as usize * crate::pit::ENTRY_SIZE;
    if pit.len() > need {
        pit.truncate(need);
    }
    Ok((count, pit))
}

/// Format the MTK download-agent PIT result: optional file write plus the
/// JSON summary (the model comes from the PIT header's project field).
fn odin_pit_mtk_output(pit: &[u8], count: u32, out_file: Option<&str>) -> Result<String> {
    if let Some(path) = out_file {
        std::fs::write(path, pit).map_err(|e| e.to_string())?;
        return Ok(format!(
            "{{\"size\": {}, \"entries\": {}, \"model\": \"{}\", \"file\": \"{}\"}}",
            pit.len(),
            count,
            String::from_utf8_lossy(&pit[8..24]).trim_matches('\0'),
            path
        ));
    }

    let full = pit
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<Vec<_>>()
        .join("");
    Ok(format!(
        "{{\"size\": {}, \"entries\": {}, \"hex\": \"{}\"}}",
        pit.len(),
        count,
        full
    ))
}

/// Full recon in a single session: handshake, session, PIT dump.
/// The 0x64/0x01 and 0x69 probes are intentionally skipped - they desync
/// the session stream on older devices like the J3.
pub fn odin_info(target: &str, pit_file: &str) -> Result<String> {
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    let packet_size = begin_session(&dev).map_err(|e| e.to_string())?;
    let pit = dump_pit(&dev).map_err(|e| e.to_string())?;
    std::fs::write(pit_file, &pit).map_err(|e| e.to_string())?;
    end_session(&dev).ok();

    let json = serde_json::json!({
        "device_type": "unknown (probes skipped, J3 is old-protocol)",
        "packet_size": packet_size,
        "pit_size": pit.len(),
        "pit_file": pit_file,
    });
    Ok(serde_json::to_string_pretty(&json).map_err(|e| e.to_string())?)
}

/// Odin command: send a 1024-byte request frame with type/subtype/payload,
/// read a response (at least 8 bytes: id + ack), and validate the id.
///
/// Retries on transient USB errors (timeout/stall/overflow) with a short
/// backoff. Control commands are idempotent enough to resend: the bootloader
/// either replies to the first copy or has gone quiet and needs the command
/// re-issued (odin4 retries these the same way).
fn odin_command<T: OdinTransport>(
    dev: &T,
    cmd: u32,
    sub: u32,
    payload: &[u8],
    timeout: u64,
) -> OdinResult<Vec<u8>> {
    const CMD_RETRIES: u32 = 4;
    let mut buf = vec![0u8; PACKET_SIZE];
    buf[0..4].copy_from_slice(&cmd.to_le_bytes());
    buf[4..8].copy_from_slice(&sub.to_le_bytes());
    if payload.len() + 8 > PACKET_SIZE {
        return err("odin command payload too large");
    }
    buf[8..8 + payload.len()].copy_from_slice(payload);

    let mut last_err: Option<String> = None;
    for attempt in 0..CMD_RETRIES {
        if attempt > 0 {
            eprintln!(
                "[odin] command 0x{cmd:02x}/0x{sub:02x} retry {attempt}: {last}",
                last = last_err.as_deref().unwrap_or("unknown")
            );
            std::thread::sleep(Duration::from_millis(100 * (attempt as u64)));
        }
        if let Err(e) = dev.send_raw(&buf) {
            last_err = Some(e.to_string());
            if !is_transient_usb_error(&e.to_string()) {
                return Err(e);
            }
            continue;
        }
        match dev.recv_raw(512, timeout) {
            Ok(rsp) if rsp.len() >= 8 => return Ok(rsp),
            Ok(rsp) => {
                last_err = Some(format!("odin response too short: {} bytes", rsp.len()));
                continue;
            }
            Err(e) => {
                last_err = Some(e.to_string());
                if !is_transient_usb_error(&e.to_string()) {
                    return Err(e);
                }
                continue;
            }
        }
    }
    Err(OdinError(last_err.unwrap_or_else(|| {
        format!("odin command 0x{cmd:02x}/0x{sub:02x} failed")
    })))
}

/// True when the user asked for strict error handling (ODIN_STRICT=1).
/// In strict mode, progress-like ack codes and end-session failures are
/// treated as fatal instead of being tolerated, so a partially written
/// bootloader is never reported as a success.
fn strict_mode() -> bool {
    std::env::var("ODIN_STRICT")
        .map(|v| {
            matches!(
                v.trim().to_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// True when the pre-write partition capacity check is disabled
/// (ODIN_SKIP_SIZE_CHECK=1).
fn skip_size_check() -> bool {
    std::env::var("ODIN_SKIP_SIZE_CHECK")
        .map(|v| {
            matches!(
                v.trim().to_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// True when the archive flash planner is asked to print its plan without
/// writing anything (ODIN_DRY_RUN=1).
fn dry_run_mode() -> bool {
    std::env::var("ODIN_DRY_RUN")
        .map(|v| {
            matches!(
                v.trim().to_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// Read an integer env override (used for ODIN_BOOT_UPDATE / ODIN_EFS_CLEAR).
fn env_override(name: &str) -> Option<u32> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
}

/// True when the partition belongs to the bootloader (BL) tar. These are the
/// partitions whose end-sequence commit must set `boot_update`, which tells LK
/// to regenerate the `md5hdr` secure-check hash table after writing.
fn is_bootloader_partition(partition: &str) -> bool {
    matches!(
        partition,
        "bootloader"
            | "lk"
            | "param"
            | "up_param"
            | "efuse"
            | "vbmeta"
            | "spmfw"
            | "scp1"
            | "sspm_1"
            | "tee1"
            | "tzar"
            | "gz1"
    )
}

/// [`odin_fail_check`] with the strictness policy explicit, so tests can
/// exercise every branch without touching the ODIN_STRICT environment.
fn odin_fail_check_strict(
    rsp: &[u8],
    context: &str,
    allow_progress: bool,
    strict: bool,
) -> OdinResult<()> {
    let rid = u32::from_le_bytes([rsp[0], rsp[1], rsp[2], rsp[3]]);
    let ack = u32::from_le_bytes([rsp[4], rsp[5], rsp[6], rsp[7]]);
    let rid_i32 = rid as i32;
    let ack_i32 = ack as i32;

    if rid_i32 == -1 {
        // BOOTLOADER_FAIL (0xFFFFFFFF) - check if it's actually a progress code.
        // Only codes that are pure transfer progress markers (-2 WP, -3 Erase,
        // -4 Write, -7 Ext4) may ever be treated as success. -5 (Auth) and
        // -6 (Size) are real validation failures: the device rejected the data
        // (bad signature / wrong size), so treating them as "progress" would
        // report a rejected bootloader write as complete. They are fatal
        // regardless of allow_progress / strict mode.
        if allow_progress
            && ack_i32 >= -7
            && ack_i32 <= -2
            && ack_i32 != -5
            && ack_i32 != -6
            && !strict
        {
            // Progress codes: -2 WP, -3 Erase, -4 Write, -5 Auth, -6 Size, -7 Ext4
            eprintln!("[debug] {context}: progress code {ack_i32}");
            return Ok(());
        }
        if allow_progress && ack_i32 >= -7 && ack_i32 <= -2 {
            let reason = if ack_i32 == -5 || ack_i32 == -6 {
                " (Auth/Size: always fatal)"
            } else {
                " (ODIN_STRICT=1)"
            };
            eprintln!("[warn] {context}: code {ack_i32} treated as FAILURE{reason}");
        }
        eprintln!(
            "[debug] cmd: BOOTLOADER_FAIL rid=0x{:08x} ack=0x{:08x}",
            rid, ack
        );
        return err(format!("{context}: bootloader fail response"));
    }
    if ack_i32 == -1 {
        eprintln!(
            "[debug] cmd: BOOTLOADER_FAIL ack=0x{:08x} rid=0x{:08x}",
            ack, rid
        );
        return err(format!("{context}: bootloader fail in ack"));
    }
    Ok(())
}

/// Check response like odin4's odin_fail_check.
/// If allow_progress is true, codes -2..-7 are treated as progress (success) -
/// unless ODIN_STRICT=1, in which case they are treated as failures.
fn odin_fail_check(rsp: &[u8], context: &str, allow_progress: bool) -> OdinResult<()> {
    odin_fail_check_strict(rsp, context, allow_progress, strict_mode())
}

/// Negotiated session capabilities: `compressed` is the bootloader's
/// advertisement that it can decompress LZ4 block slices itself.
#[derive(Debug, Clone, Copy)]
struct SessionCaps {
    packet_size: u32,
    legacy: bool,
    compressed: bool,
    version: u16,
}

/// Begin session with protocol negotiation (0x64/0x00).
/// Begin session with protocol negotiation (0x64/0x00). `force_legacy` pins
/// the legacy 128KiB framing regardless of the advertised protocol version.
fn begin_session_with<T: OdinTransport>(dev: &T, force_legacy: bool) -> OdinResult<SessionCaps> {
    let rsp = odin_command(dev, 0x64, 0x00, &0x7FFFFFFFu32.to_le_bytes(), 15)?;
    odin_fail_check(&rsp, "BeginSession", false)?;
    let ack = u32::from_le_bytes([rsp[4], rsp[5], rsp[6], rsp[7]]);
    let ack_upper = ((ack >> 16) & 0xFFFF) as u16;
    let version = ack_upper & 0x7FFF;
    let compressed = (ack_upper & 0x8000) != 0;
    eprintln!(
        "[flash] begin_session ack=0x{ack:08x} version={version} compressed={compressed} force_legacy={force_legacy}"
    );

    let (packet_size, legacy) = if version <= 1 || force_legacy {
        // Legacy protocol: 128KiB packets, no packet-size negotiation.
        let rsp = odin_command(dev, 0x64, 0x05, &131072u32.to_le_bytes(), 15)?;
        odin_fail_check(&rsp, "SendFilePartSize", false)?;
        (131072, true)
    } else {
        // Modern protocol: 1MiB packets negotiated via 0x64/0x05.
        let rsp = odin_command(dev, 0x64, 0x05, &1048576u32.to_le_bytes(), 15)?;
        odin_fail_check(&rsp, "SendFilePartSize", false)?;
        (1048576, false)
    };
    Ok(SessionCaps {
        packet_size,
        legacy,
        compressed,
        version,
    })
}

/// [`begin_session_with`] with `force_legacy` read from the ODIN_LEGACY
/// environment override (the escape hatch for MTK download agents that
/// advertise protocol v2 but hard-reject 1MiB framing at EndSequence).
fn begin_session_v2<T: OdinTransport>(dev: &T) -> OdinResult<SessionCaps> {
    let force_legacy = std::env::var("ODIN_LEGACY")
        .map(|v| {
            matches!(
                v.trim().to_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    begin_session_with(dev, force_legacy)
}

/// Set the total number of bytes about to be flashed (0x64/0x02).
fn set_total_bytes<T: OdinTransport>(dev: &T, total: u64) -> OdinResult<()> {
    let rsp = odin_command(dev, 0x64, 0x02, &total.to_le_bytes(), 15)?;
    odin_fail_check(&rsp, "SetTotalBytes", false)
}

/// Request file flash (0x66/0x00) - begin a partition write.
fn request_file_flash<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    let rsp = odin_command(dev, CTRL_FILE_TRANSFER, TRANSMIT_FLASH, &[], 15)?;
    odin_fail_check(&rsp, "RequestFileFlash", false)
}

/// Request a sequence flash (0x66/0x02) with an aligned size.
fn request_sequence_flash<T: OdinTransport>(dev: &T, aligned_size: u32) -> OdinResult<()> {
    let rsp = odin_command(dev, CTRL_FILE_TRANSFER, TRANSMIT_SEQUENCE_FLASH, &aligned_size.to_le_bytes(), 15)?;
    odin_fail_check(&rsp, "RequestSequenceFlash", false)
}

/// Start a compressed slice (0x66/0x06): the payload announces the stored
/// byte count and the decompressed size of the LZ4 blocks that follow.
fn request_sequence_flash_compressed<T: OdinTransport>(
    dev: &T,
    compressed_size: u32,
    decompressed_size: u32,
) -> OdinResult<()> {
    let mut payload = [0u8; 8];
    payload[0..4].copy_from_slice(&compressed_size.to_le_bytes());
    payload[4..8].copy_from_slice(&decompressed_size.to_le_bytes());
    let rsp = odin_command(
        dev,
        CTRL_FILE_TRANSFER,
        TRANSMIT_SEQUENCE_COMPRESSED,
        &payload,
        15,
    )?;
    odin_fail_check(&rsp, "RequestSequenceFlashCompressed", false)
}

/// Begin a compressed (LZ4 block) partition transfer (0x66/0x05).
fn request_file_flash_compressed<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    let rsp = odin_command(dev, CTRL_FILE_TRANSFER, TRANSMIT_FLASH_COMPRESSED, &[], 15)?;
    odin_fail_check(&rsp, "RequestFileFlashCompressed", false)
}

/// Validate a CSC / sales code: exactly three ASCII alphanumerics, returned
/// uppercased. The bootloader takes the three characters as three u32s.
pub(crate) fn normalize_sales_code(code: &str) -> std::result::Result<[u8; 3], String> {
    let trimmed = code.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 3 || !bytes.iter().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!(
            "sales code must be 3 ASCII alphanumeric characters, got {trimmed:?}"
        ));
    }
    Ok([
        bytes[0].to_ascii_uppercase(),
        bytes[1].to_ascii_uppercase(),
        bytes[2].to_ascii_uppercase(),
    ])
}

/// Set the device sales / CSC code (0x64/0x09).
fn set_sales_code<T: OdinTransport>(dev: &T, code: &str) -> OdinResult<()> {
    let c = normalize_sales_code(code).map_err(OdinError)?;
    let mut payload = [0u8; 12];
    payload[0..4].copy_from_slice(&(c[0] as u32).to_le_bytes());
    payload[4..8].copy_from_slice(&(c[1] as u32).to_le_bytes());
    payload[8..12].copy_from_slice(&(c[2] as u32).to_le_bytes());
    let rsp = odin_command(dev, CTRL_SESSION, SESSION_SALES_CODE, &payload, 15)?;
    odin_fail_check(&rsp, "SalesCode", false)
}

/// Hardware-erase the userdata partition (0x64/0x07). The response value is
/// the number of sectors erased. Long timeout: a full NAND erase takes tens
/// of seconds on large userdata parts.
fn nand_erase<T: OdinTransport>(dev: &T) -> OdinResult<u32> {
    let rsp = odin_command(dev, CTRL_SESSION, SESSION_NAND_ERASE, &[], 60)?;
    odin_fail_check(&rsp, "NandErase", false)?;
    Ok(u32::from_le_bytes([rsp[4], rsp[5], rsp[6], rsp[7]]))
}

/// Enable T-Flash (flash redirection, 0x64/0x08).
fn enable_t_flash<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    let rsp = odin_command(dev, CTRL_SESSION, SESSION_T_FLASH, &[], 15)?;
    odin_fail_check(&rsp, "TFlash", false)
}

/// Reboot the device back into download mode (0x67/0x02).
fn reboot_to_download<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    let rsp = odin_command(dev, CTRL_END_SESSION, CLOSE_REBOOT_TO_DOWNLOAD, &[], 15)?;
    odin_fail_check(&rsp, "RebootToDownload", false)
}

/// Dynamic-partition sanity check (0x6a/0x00): tell the bootloader how much of
/// the `super` partition the upcoming image will use. Only valid on
/// bootloader protocol version >= 3 with a DDP image; rejection is fatal.
fn check_super_size<T: OdinTransport>(dev: &T, super_used_size: u32) -> OdinResult<()> {
    let rsp = odin_command(
        dev,
        CTRL_DDP,
        DDP_CHECK_SUPER_SIZE,
        &super_used_size.to_le_bytes(),
        15,
    )?;
    odin_fail_check(&rsp, "CheckSuperSize", false)
}

/// True when an error string looks like a transient USB timeout/stall that is
/// safe to retry: the bootloader was slow to ACK a chunk, or the USB bus
/// dropped a frame. Same classes odin4/heimdall retry before giving up.
fn is_transient_usb_error(e: &str) -> bool {
    let lower = e.to_lowercase();
    lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("pipe")
        || lower.contains("stall")
        || lower.contains("no device")
        || lower.contains("overflow")
        || lower.contains("not found")
}

/// Send one file chunk and wait for the ack with the expected index (0x66 data).
///
/// Retries the ack read on transient USB errors (timeout/stall/overflow) with
/// a short backoff, up to ACK_RETRIES total attempts. The chunk is written once;
/// the device only ACKs once it has the chunk, so re-reading on timeout is safe.
/// A hard failure (BOOTLOADER_FAIL, index mismatch) is never retried.
fn send_file_part<T: OdinTransport>(dev: &T, data: &[u8], expected_index: u32, timeout: u64) -> OdinResult<()> {
    const ACK_RETRIES: u32 = 5;
    dev.send_raw(data)?;
    let mut last_err: Option<String> = None;
    for attempt in 0..ACK_RETRIES {
        let rsp = dev.recv_raw(512, timeout);
        let rsp = match rsp {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(e.to_string());
                if is_transient_usb_error(&e.to_string()) {
                    eprintln!("[flash]   ack retry {attempt}: {}", e.to_string().trim());
                    std::thread::sleep(std::time::Duration::from_millis(50 * (attempt as u64 + 1)));
                    continue;
                }
                return Err(e);
            }
        };
        if rsp.len() < 8 {
            last_err = Some("short file-part ack".into());
            std::thread::sleep(std::time::Duration::from_millis(50 * (attempt as u64 + 1)));
            continue;
        }
        let rid = u32::from_le_bytes([rsp[0], rsp[1], rsp[2], rsp[3]]);
        let ack = u32::from_le_bytes([rsp[4], rsp[5], rsp[6], rsp[7]]);
        if rid == 0xFFFFFFFF || ack == 0xFFFFFFFF {
            return err("bootloader fail during file part");
        }
        if ack != expected_index {
            // A stale ACK from a previous chunk: the bootloader was one step
            // behind. Drain and re-read rather than aborting the flash.
            eprintln!(
                "[flash]   index mismatch: expected {expected_index}, got {ack} (attempt {attempt})"
            );
            last_err = Some(format!(
                "file part index mismatch: expected {expected_index}, got {ack}"
            ));
            std::thread::sleep(std::time::Duration::from_millis(50 * (attempt as u64 + 1)));
            continue;
        }
        return Ok(());
    }
    Err(OdinError(
        last_err.unwrap_or_else(|| "file part ack failed".into()),
    ))
}

/// End a sequence flash (0x66/0x03) with the partition metadata payload.
///
/// The payload carries two extra flags odin4 sends in bytes 24-31 that the
/// docs omit: `efs_clear` and `boot_update`. `boot_update` tells LK this is a
/// bootloader/firmware update, which triggers regeneration of the `md5hdr`
/// secure-check hash table. Without it the partitions get written but LK keeps
/// failing them at boot with "Secure check fail :<partition>".
fn end_sequence_flash<T: OdinTransport>(
    dev: &T,
    binary_type: u32,
    device_type: u32,
    identifier: u32,
    real_size: u32,
    is_last: u32,
    efs_clear: u32,
    boot_update: u32,
) -> OdinResult<()> {
    send_sequence_commit(
        dev,
        TRANSMIT_END_SEQUENCE_FLASH,
        "EndSequenceFlash",
        binary_type,
        device_type,
        identifier,
        real_size,
        is_last,
        efs_clear,
        boot_update,
        false,
    )
}

/// Commit one compressed LZ4 slice (0x66/0x07). The size field carries the
/// slice's decompressed byte count. For CP/modem entries (`binary_type == 1`)
/// the compressed commit carries the end-of-file flag at offset 16, matching
/// the verified reference stream; the raw commit's legacy layout above is
/// deliberately left untouched.
#[allow(clippy::too_many_arguments)]
fn end_sequence_flash_compressed<T: OdinTransport>(
    dev: &T,
    binary_type: u32,
    device_type: u32,
    identifier: u32,
    decompressed_size: u32,
    is_last: u32,
    efs_clear: u32,
    boot_update: u32,
) -> OdinResult<()> {
    send_sequence_commit(
        dev,
        TRANSMIT_END_SEQUENCE_COMPRESSED,
        "EndSequenceFlashCompressed",
        binary_type,
        device_type,
        identifier,
        decompressed_size,
        is_last,
        efs_clear,
        boot_update,
        true,
    )
}

/// Send a sequence-commit packet and retry the transient -5 "still validating
/// previous writes" ack. Shared by raw (0x66/0x03) and compressed (0x66/0x07)
/// commits so both paths keep identical ZLP framing and -5 retry semantics.
#[allow(clippy::too_many_arguments)]
fn send_sequence_commit<T: OdinTransport>(
    dev: &T,
    sub: u32,
    context: &str,
    binary_type: u32,
    device_type: u32,
    identifier: u32,
    size_field: u32,
    is_last: u32,
    efs_clear: u32,
    boot_update: u32,
    compressed_layout: bool,
) -> OdinResult<()> {
    let mut payload = vec![0u8; 32];
    if binary_type == 1 {
        payload[0..4].copy_from_slice(&1u32.to_le_bytes());
        payload[4..8].copy_from_slice(&size_field.to_le_bytes());
        payload[8..12].copy_from_slice(&binary_type.to_le_bytes());
        payload[12..16].copy_from_slice(&device_type.to_le_bytes());
        if compressed_layout {
            payload[16..20].copy_from_slice(&is_last.to_le_bytes());
        } else {
            payload[16..20].copy_from_slice(&0u32.to_le_bytes());
            payload[20..24].copy_from_slice(&is_last.to_le_bytes());
        }
    } else {
        payload[0..4].copy_from_slice(&0u32.to_le_bytes());
        payload[4..8].copy_from_slice(&size_field.to_le_bytes());
        payload[8..12].copy_from_slice(&binary_type.to_le_bytes());
        payload[12..16].copy_from_slice(&device_type.to_le_bytes());
        payload[16..20].copy_from_slice(&identifier.to_le_bytes());
        payload[20..24].copy_from_slice(&is_last.to_le_bytes());
        payload[24..28].copy_from_slice(&efs_clear.to_le_bytes());
        payload[28..32].copy_from_slice(&boot_update.to_le_bytes());
    }
    dev.send_raw(&[0u8; 0])?;
    // Live-device finding: a commit can return BOOTLOADER_FAIL (-5) while the
    // bootloader finishes async md5hdr/boot_update validation of previously
    // written partitions. All chunk data is already written and ACKed - only
    // the finalize failed, and resending it after a delay succeeds. Retry
    // with exponential backoff; ONLY ack -5 is retryable, everything else
    // (rid/ack mismatch etc.) is fatal.
    const COMMIT_DELAYS_MS: [u64; 6] = [500, 1000, 2000, 4000, 5000, 6000];
    let mut last_err: Option<OdinError> = None;
    for attempt in 0..=COMMIT_DELAYS_MS.len() {
        if attempt > 0 {
            let delay = COMMIT_DELAYS_MS[attempt - 1];
            eprintln!(
                "[flash]   commit busy (-5): retry {attempt} after {delay}ms \
                 (device still validating previous writes)"
            );
            std::thread::sleep(Duration::from_millis(delay));
        }
        match odin_command(dev, CTRL_FILE_TRANSFER, sub, &payload, 120) {
            Ok(rsp) => {
                if rsp.len() >= 8 {
                    let rid = u32::from_le_bytes([rsp[0], rsp[1], rsp[2], rsp[3]]);
                    let ack = u32::from_le_bytes([rsp[4], rsp[5], rsp[6], rsp[7]]);
                    let ack_i32 = ack as i32;
                    if rid == 0xFFFF_FFFF && ack_i32 == -5 {
                        // Transient "busy validating" - retryable.
                        eprintln!("[flash]   {context} ack -5 (device busy)");
                        last_err = Some(OdinError(format!("{context}: ack -5 (busy)")));
                        continue;
                    }
                }
                match odin_fail_check(&rsp, context, true) {
                    Ok(()) => {
                        // Drain any unexpected bytes after the empty transfer.
                        let _ = dev.recv_raw(512, 1);
                        return Ok(());
                    }
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(OdinError(e.to_string())),
        }
    }
    Err(last_err.unwrap_or_else(|| OdinError("commit failed".into())))
}

/// Reset flash count (0x64/0x01).
fn reset_flash_count<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    let rsp = odin_command(dev, 0x64, 0x01, &[], 15)?;
    odin_fail_check(&rsp, "ResetFlashCount", false)
}

/// Session-multiplexing Odin agent - THE fix for Loke firmwares that allow
/// exactly ONE session per download-mode entry.
///
/// Real-device finding (live A14-class Samsung): after one complete session,
/// the bootloader goes deaf until the USB device re-enumerates. Our old
/// architecture spawned a fresh bridge process per command, so the second
/// command always failed. Real Odin works because it is a single process
/// doing everything in one session - this agent does the same.
///
/// Protocol (JSON lines on stdin/stdout):
///   agent prints  {"status":"ready","packet_size":N}     once opened
///   request       {"cmd":"pit-dump","out":"path","hex":false}
///   response      {"size":N,"file":"path"[,"hex":"..."]} or {"error":"..."}
///   request       {"cmd":"model"}          -> {"model":"..."}
///   request       {"cmd":"reboot"}         -> {"ok":true} then exits
///   request       {"cmd":"erase-userdata"} -> {"ok":true,"sectors":N}
///   request       {"cmd":"t-flash"}        -> {"ok":true,"t_flash":true}
///   request       {"cmd":"sales-code","code":"XAA"} -> {"ok":true,"sales_code":"XAA"}
///   request       {"cmd":"reboot-download"} -> {"ok":true,"reboot_download":true}
///   request       {"cmd":"end"}            -> {"bye":true} then exits
/// EOF also ends the session cleanly.
/// Session PIT cache for the agent's flash command (set by pit-dump).
/// A Mutex<Option<..>>, NOT a OnceLock: a re-dump (reconnect,
/// re-enumeration, second probe) must REPLACE the table. OnceLock's
/// first-write-wins silently kept serving the stale first PIT to later
/// flash commands.
static AGENT_PIT: std::sync::Mutex<Option<Vec<u8>>> = std::sync::Mutex::new(None);

pub fn odin_agent(target: &str) -> Result<String> {
    use std::io::{BufRead, Write};
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    let caps = begin_session_v2(&dev).map_err(|e| e.to_string())?;
    let packet_size = caps.packet_size;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "{}",
        json!({
            "status": "ready",
            "packet_size": packet_size,
            "legacy": caps.legacy,
            "compressed": caps.compressed,
            "version": caps.version,
        })
    );
    let _ = out.flush();

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let req: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(out, "{}", json!({"error": format!("bad json: {e}")}));
                let _ = out.flush();
                continue;
            }
        };
        let cmd = req.get("cmd").and_then(|x| x.as_str()).unwrap_or("");
        match cmd {
            "pit-dump" => {
                // Self-healing: some probes (0x64/0x01 device-type) desync the
                // bulk stream on certain Loke builds - the next read then gets
                // a stale control frame. Drain and retry once before failing.
                let mut attempt = 0;
                loop {
                    attempt += 1;
                    let ok = dump_pit(&dev).map(|data| {
                        // Cache for the session's flash commands:
                        // always overwrite (see AGENT_PIT docs).
                        if let Ok(mut cache) = AGENT_PIT.lock() {
                            *cache = Some(data.clone());
                        }
                        let mut resp = json!({"size": data.len()});
                        if let Some(o) = req.get("out").and_then(|x| x.as_str()) {
                            if !o.is_empty() {
                                match std::fs::write(o, &data) {
                                    Ok(()) => resp["file"] = json!(o),
                                    Err(e) => resp["write_error"] = json!(e.to_string()),
                                }
                            }
                        }
                        if req.get("hex").and_then(|x| x.as_bool()).unwrap_or(false) {
                            resp["hex"] =
                                json!(data.iter().map(|b| format!("{b:02x}")).collect::<String>());
                        }
                        resp
                    });
                    match ok {
                        Ok(resp) => {
                            let _ = writeln!(out, "{resp}");
                            break;
                        }
                        Err(e) => {
                            if attempt < 2 && e.to_string().contains("unexpected response") {
                                eprintln!(
                                    "[agent] pit-dump desync detected; draining and retrying"
                                );
                                for _ in 0..8 {
                                    if dev.recv_raw(512, 1).is_err() {
                                        break;
                                    }
                                }
                                continue;
                            }
                            let _ = writeln!(out, "{}", json!({"error": e.to_string()}));
                            break;
                        }
                    }
                }
            }
            "model" => {
                // WARNING: this probe poisons the bulk stream on several Loke
                // builds (J3/A14 class answer garbage like 'd'/'e'). Prefer
                // reading the model from the PIT header (Unknown+Project).
                let mut model = String::new();
                if let Ok(data) = request_device_type(&dev) {
                    let ascii: String = data
                        .iter()
                        .map(|&b| {
                            if (0x20..0x7f).contains(&b) {
                                b as char
                            } else {
                                ' '
                            }
                        })
                        .collect();
                    model = pick_model(&ascii);
                }
                let _ = writeln!(out, "{}", json!({"model": model}));
            }
            "flash" => {
                // Write a raw image to a partition within this session.
                // {"cmd":"flash","partition":"bootloader","file":"/tmp/x.img"}
                // Requires the session PIT: run pit-dump first (cached here).
                let part = req.get("partition").and_then(|x| x.as_str()).unwrap_or("");
                let file = req.get("file").and_then(|x| x.as_str()).unwrap_or("");
                if part.is_empty() || file.is_empty() {
                    let _ = writeln!(
                        out,
                        "{}",
                        json!({"error": "flash needs 'partition' and 'file'"})
                    );
                    let _ = out.flush();
                    continue;
                }
                let pit_cache: Vec<u8> = match AGENT_PIT.lock().ok().and_then(|c| c.clone()) {
                    Some(p) => p,
                    None => {
                        let _ = writeln!(
                            out,
                            "{}",
                            json!({"error": "no session PIT - run pit-dump first"})
                        );
                        let _ = out.flush();
                        continue;
                    }
                };
                eprintln!("[agent] flashing {part} <- {file}");
                let is_large = matches!(part, "super" | "system" | "userdata");
                let total = match preflight_partition_write(&pit_cache, part, file) {
                    Ok((_, size)) => size,
                    Err(e) => {
                        let _ = writeln!(
                            out,
                            "{}",
                            json!({"error": e, "partition": part})
                        );
                        let _ = out.flush();
                        continue;
                    }
                };
                // Mirror odin_flash_partition: announce total bytes first.
                if let Err(e) = set_total_bytes(&dev, total) {
                    let _ = writeln!(
                        out,
                        "{}",
                        json!({"error": e.to_string(), "partition": part})
                    );
                    let _ = out.flush();
                    continue;
                }
                match flash_one_partition_ext(
                    &dev,
                    &pit_cache,
                    part,
                    file,
                    &caps,
                    is_large,
                    true, // single-partition flash = session last
                    None,
                ) {
                    Ok(seqs) => {
                        let _ = writeln!(
                            out,
                            "{}",
                            json!({"ok": true, "partition": part, "sequences": seqs})
                        );
                    }
                    Err(e) => {
                        let _ = writeln!(out, "{}", json!({"error": e, "partition": part}));
                    }
                }
            }
            "flash-batch" => {
                // Multi-partition write in ONE session, mirroring
                // odin_flash_multi exactly: SetTotalBytes ONCE with the
                // GRAND TOTAL of all files, then sequential writes.
                //
                // Live-device finding: declaring per-file totals (resetting
                // 0x64/0x02 before each write) makes the 4th+ commit fail
                // with BOOTLOADER_FAIL -5 - the bootloader keeps a running
                // received-byte counter across the session.
                // {"cmd":"flash-batch","files":[["part","/path"],...],
                //  "reboot":true}
                // Emits one JSON line per finished partition.
                let pit_cache: Vec<u8> = match AGENT_PIT.lock().ok().and_then(|c| c.clone()) {
                    Some(p) => p,
                    None => {
                        let _ = writeln!(
                            out,
                            "{}",
                            json!({"error": "no session PIT - run pit-dump first",
                                   "batch": "complete"})
                        );
                        let _ = out.flush();
                        continue;
                    }
                };
                let mut files: Vec<(String, String)> = Vec::new();
                if let Some(arr) = req.get("files").and_then(|x| x.as_array()) {
                    for pair in arr {
                        if let Some(pair_arr) = pair.as_array() {
                            if pair_arr.len() == 2 {
                                if let (Some(p), Some(f)) =
                                    (pair_arr[0].as_str(), pair_arr[1].as_str())
                                {
                                    files.push((p.to_string(), f.to_string()));
                                }
                            }
                        }
                    }
                }
                if files.is_empty() {
                    let _ = writeln!(
                        out,
                        "{}",
                        json!({"error": "flash-batch needs non-empty files",
                               "batch": "complete"})
                    );
                    let _ = out.flush();
                    continue;
                }
                let mut total_bytes = 0u64;
                let mut preflight_err = None;
                for (part, path) in &files {
                    match preflight_partition_write(&pit_cache, part, path) {
                        Ok((_, size)) => total_bytes += size,
                        Err(e) => {
                            preflight_err = Some(format!("{part}: {e}"));
                            break;
                        }
                    }
                }
                if let Some(e) = preflight_err {
                    let _ = writeln!(out, "{}", json!({"error": e, "batch": "complete"}));
                    let _ = out.flush();
                    continue;
                }
                let want_reboot = req.get("reboot").and_then(|x| x.as_bool()).unwrap_or(false);

                eprintln!(
                    "[agent] flash-batch: {} partitions, {} bytes total",
                    files.len(),
                    total_bytes
                );
                if let Err(e) = set_total_bytes(&dev, total_bytes) {
                    let _ = writeln!(out, "{}", json!({"error": e.to_string()}));
                    let _ = out.flush();
                    continue;
                }

                let mut failed = None;
                for (pos, (part, path)) in files.iter().enumerate() {
                    eprintln!("[agent] flashing {part} <- {path}");
                    let is_large = matches!(part.as_str(), "super" | "system" | "userdata");
                    // is_last=1 ONLY on the batch's final partition - Loke
                    // closes the flash context on is_last and the next
                    // commit then fails deterministically with -5.
                    let session_last = pos + 1 == files.len();
                    // One full retry of a failed partition: transient
                    // bootloader-busy states can abort a commit; rewriting
                    // the same content into the same session has succeeded
                    // live where immediate failure was deterministic.
                    let mut result = flash_one_partition_ext(
                        &dev,
                        &pit_cache,
                        part,
                        path,
                        &caps,
                        is_large,
                        session_last,
                        None,
                    );
                    if result.is_err() {
                        eprintln!("[agent] {part} failed once - rewriting partition");
                        std::thread::sleep(Duration::from_millis(1000));
                        result = flash_one_partition_ext(
                            &dev,
                            &pit_cache,
                            part,
                            path,
                            &caps,
                            is_large,
                            session_last,
                            None,
                        );
                    }
                    match result {
                        Ok(seqs) => {
                            let _ = writeln!(
                                out,
                                "{}",
                                json!({
                                    "done": part,
                                    "sequences": seqs,
                                    "progress":
                                        format!("{}/{}", files.iter().position(|(p, _)| p == part).map(|i| i + 1).unwrap_or(0), files.len())
                                })
                            );
                            let _ = out.flush();
                        }
                        Err(e) => {
                            failed = Some((part.clone(), e.to_string()));
                            let _ = writeln!(
                                out,
                                "{}",
                                json!({"error": e.to_string(), "partition": part})
                            );
                            let _ = out.flush();
                            break;
                        }
                    }
                }
                if failed.is_none() && want_reboot {
                    match reboot_v2(&dev) {
                        Ok(()) => {
                            let _ = writeln!(out, "{}", json!({"rebooted": true}));
                        }
                        Err(e) => {
                            let _ = writeln!(out, "{}", json!({"reboot_error": e.to_string()}));
                        }
                    }
                }
                // Terminal marker - ALWAYS last, success or failure, so the
                // peer can stop reading instead of counting expected lines.
                let _ = writeln!(
                    out,
                    "{}",
                    json!({
                        "batch": "complete",
                        "flashed": files.len() - failed.as_ref().map_or(0, |_| 1),
                        "failed_partition":
                            failed.as_ref().map(|(p, _)| p.clone()),
                    })
                );
                let _ = out.flush();
            }
            "erase-userdata" => {
                // 0x64/0x07 hardware NAND erase of userdata (destructive; the
                // caller's confirmation gate is outside the wire protocol).
                eprintln!("[agent] erase-userdata (0x64/0x07)");
                let resp = match nand_erase(&dev) {
                    Ok(sectors) => json!({"ok": true, "sectors": sectors}),
                    Err(e) => json!({"error": e.to_string()}),
                };
                let _ = writeln!(out, "{resp}");
            }
            "t-flash" => {
                // 0x64/0x08 enable T-Flash redirection.
                eprintln!("[agent] t-flash (0x64/0x08)");
                let resp = match enable_t_flash(&dev) {
                    Ok(()) => json!({"ok": true, "t_flash": true}),
                    Err(e) => json!({"error": e.to_string()}),
                };
                let _ = writeln!(out, "{resp}");
            }
            "sales-code" => {
                // 0x64/0x09 set the 3-character CSC / sales code.
                let code = req
                    .get("code")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let resp = match normalize_sales_code(code) {
                    Ok(c) => match set_sales_code(&dev, code) {
                        Ok(()) => json!({
                            "ok": true,
                            "sales_code": String::from_utf8_lossy(&c).to_string(),
                        }),
                        Err(e) => json!({"error": e.to_string()}),
                    },
                    Err(e) => json!({"error": e}),
                };
                let _ = writeln!(out, "{resp}");
            }
            "reboot-download" => {
                // 0x67/0x02 reboot back into download mode; the session ends.
                eprintln!("[agent] reboot-download (0x67/0x02)");
                let _ = writeln!(
                    out,
                    "{}",
                    match reboot_to_download(&dev) {
                        Ok(()) => json!({"ok": true, "reboot_download": true}),
                        Err(e) => json!({"error": e.to_string()}),
                    }
                );
                let _ = out.flush();
                break;
            }
            "reboot" => {
                let r = reboot_v2(&dev);
                let _ = writeln!(
                    out,
                    "{}",
                    match r {
                        Ok(()) => json!({"ok": true}),
                        Err(e) => json!({"error": e.to_string()}),
                    }
                );
                let _ = out.flush();
                break;
            }
            _ => {
                let _ = writeln!(out, "{}", json!({"bye": true}));
                let _ = out.flush();
                break;
            }
        }
        let _ = out.flush();
    }
    if let Err(e) = end_session_v2(&dev) {
        eprintln!("[agent] end_session warning (non-fatal): {e}");
    }
    Ok(json!({"status": "closed"}).to_string())
}

/// Options for the PIT write (repartition) path.
#[derive(Debug, Clone, Default)]
pub struct OdinPitOptions {
    /// Validate the input PIT, dump the device's current PIT and save the undo
    /// copy, but never write and never repartition.
    pub dry_run: bool,
    /// Explicit acknowledgement. Required for a real write: a PIT that does
    /// not match the device bricks it, and the unit is often the only way back.
    pub i_understand: bool,
    /// Do not save the device's current PIT. Only honoured together with
    /// `i_understand`, so an unconfirmed run can never skip the undo copy.
    pub no_backup: bool,
    /// Directory receiving the pre-repartition PIT dump. Defaults to
    /// `~/.cache/flashpilot/pit-backups` (never the cached-PIT directory the
    /// GUI auto-selects for preflight).
    pub backup_dir: Option<String>,
}

impl OdinPitOptions {
    fn backup_dir(&self) -> std::path::PathBuf {
        if let Some(d) = self.backup_dir.as_deref().filter(|d| !d.is_empty()) {
            return std::path::PathBuf::from(d);
        }
        // Keep undo PITs out of the GUI's cached-PIT directory
        // (~/.cache/flashpilot/pit), which is auto-selected for preflight:
        // a dump from another phone must never be reused by accident.
        match std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            Some(home) => std::path::PathBuf::from(home).join(".cache/flashpilot/pit-backups"),
            None => std::path::PathBuf::from("flashpilot-odin-pit"),
        }
    }
}

/// Reject a PIT write before USB is touched when it is unconfirmed or asks to
/// skip the undo copy without acknowledging the risk.
fn validate_odin_pit_options(opts: &OdinPitOptions) -> Result<()> {
    if !opts.dry_run && !opts.i_understand {
        return Err(BridgeError::InvalidArgument(
            "refusing to repartition without --i-understand: a PIT that does not match the \
             device bricks it. Re-run with --i-understand, or --dry-run to inspect only"
                .to_string(),
        ));
    }
    if opts.no_backup && !opts.i_understand {
        return Err(BridgeError::InvalidArgument(
            "--no-backup requires --i-understand (the device PIT is the only way back)"
                .to_string(),
        ));
    }
    Ok(())
}

/// Validate the PIT file before it is ever sent: correct magic, sane size, a
/// parseable entry table. `fail` findings abort; `warn` findings are surfaced
/// but allowed (real firmware PITs are not always pristine).
fn validate_input_pit(pit: &[u8]) -> Result<crate::pit::Health> {
    if pit.len() < crate::pit::HEADER_SIZE {
        return Err(BridgeError::InvalidArgument(format!(
            "PIT too small ({} bytes, need at least {})",
            pit.len(),
            crate::pit::HEADER_SIZE
        )));
    }
    if pit.len() > PIT_MAX_BYTES {
        return Err(BridgeError::InvalidArgument(format!(
            "PIT implausibly large ({} bytes, max {PIT_MAX_BYTES}); refusing to send garbage",
            pit.len()
        )));
    }
    let health = crate::pit::health(pit);
    if health.verdict == "fail" {
        let failures: Vec<String> = health
            .findings
            .iter()
            .filter(|f| f.severity == "fail")
            .map(|f| format!("{}: {}", f.code, f.message))
            .collect();
        return Err(BridgeError::InvalidArgument(format!(
            "PIT rejected ({} failure(s)): {}",
            failures.len(),
            failures.join("; ")
        )));
    }
    Ok(health)
}

/// Send the PIT to the device in its own session, then CLOSE THE LOOP:
/// re-dump the device's PIT and hash-compare it against what was written.
/// Heimdall pads the outgoing buffer to a 4096-byte multiple; the re-dump is
/// compared over the unpadded length so padding differences never cause
/// false failures. No other tool performs this verification automatically.
///
/// Repartitioning is destructive and irreversible without the old table, so
/// this path also:
/// 1. refuses to touch USB without `--i-understand` (or `--dry-run`),
/// 2. rejects empty / oversized / invalid PIT files before opening the device,
/// 3. dumps the device's current PIT and saves it as an undo image (never
///    overwriting an earlier one) before any write, and
/// 4. returns the backup path so the caller can surface it.
pub fn odin_send_pit_opts(
    target: &str,
    pit_file: &str,
    opts: &OdinPitOptions,
) -> Result<String> {
    validate_odin_pit_options(opts)?;
    let pit = std::fs::read(pit_file).map_err(|e| format!("read pit: {e}"))?;
    let new_health = validate_input_pit(&pit)?;
    eprintln!("[pit] input PIT: {}", new_health.summary);
    for f in new_health.findings.iter().filter(|f| f.severity == "warn") {
        eprintln!("[pit] warning {}: {}", f.code, f.message);
    }

    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    eprintln!("[pit] handshake ok");
    let _caps = begin_session_v2(&dev).map_err(|e| e.to_string())?;
    eprintln!("[pit] session ok");

    // 1. Dump the current PIT and save an undo copy BEFORE writing anything.
    eprintln!("[pit] dumping the device's current PIT (undo backup)...");
    let current = dump_pit(&dev)
        .map_err(|e| format!("current PIT dump failed: {e}"))?;
    if current.is_empty() {
        let _ = end_session_v2(&dev);
        return Err(BridgeError::Internal(
            "device returned an empty PIT; refusing to repartition without a restorable backup"
                .to_string(),
        ));
    }
    let current_health = crate::pit::health(&current);
    eprintln!("[pit] current PIT: {}", current_health.summary);
    if current_health.verdict == "fail" {
        eprintln!(
            "[pit] warning: the current PIT does not validate; its raw bytes are still saved"
        );
    }

    let mut backup_path: Option<String> = None;
    if opts.no_backup {
        eprintln!("[pit] --no-backup: the current PIT was NOT saved (--i-understand acknowledged)");
    } else {
        let dir = opts.backup_dir();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let name = format!("pit-before-repartition-{stamp}.pit");
        match crate::mtk_da::save_unique_image(&dir, &name, &current) {
            Ok(path) => {
                eprintln!("[pit] current PIT saved to {path}");
                backup_path = Some(path);
            }
            Err(e) => {
                let _ = end_session_v2(&dev);
                return Err(BridgeError::Io(format!(
                    "refusing to repartition: could not save the current PIT ({e})"
                )));
            }
        }
    }

    if opts.dry_run {
        if let Err(e) = end_session_v2(&dev) {
            eprintln!("[pit] end_session warning (non-fatal): {e}");
        }
        eprintln!("[pit] dry-run: no PIT was written");
        return Ok(json!({
            "dry_run": true,
            "written": false,
            "input": {
                "bytes": pit.len(),
                "verdict": new_health.verdict,
                "model": new_health.stats.model,
                "entries": new_health.stats.parsed_count,
            },
            "current": {
                "bytes": current.len(),
                "verdict": current_health.verdict,
                "model": current_health.stats.model,
                "entries": current_health.stats.parsed_count,
            },
            "backup": backup_path,
        })
        .to_string());
    }

    // 2. Write, then verify by re-dumping.
    send_pit(&dev, &pit, 15).map_err(|e| e.to_string())?;
    eprintln!("[pit] pit send ok, {} bytes", pit.len());

    eprintln!("[pit] verifying: re-dumping device PIT...");
    let redump = dump_pit(&dev).unwrap_or_default();
    let n = pit.len().min(redump.len());
    let verified = !redump.is_empty() && redump.len() >= pit.len() && pit[..n] == redump[..n];
    if verified {
        eprintln!(
            "[pit] verification OK (re-dumped {} bytes match)",
            redump.len()
        );
    } else {
        eprintln!(
            "[pit] verification MISMATCH: sent {} bytes, re-dumped {} bytes",
            pit.len(),
            redump.len()
        );
    }
    if let Err(e) = end_session_v2(&dev) {
        eprintln!("[pit] end_session warning (non-fatal): {e}");
    }
    Ok(json!({
        "dry_run": false,
        "written": true,
        "sent": pit.len(),
        "redump": redump.len(),
        "verified": verified,
        "backup": backup_path,
        "model": new_health.stats.model,
    })
    .to_string())
}

/// Refuse an unconfirmed Odin protocol mutation before USB is touched.
fn require_odin_confirmation(operation: &str, i_understand: bool, dry_run: bool) -> Result<()> {
    if !i_understand && !dry_run {
        return Err(BridgeError::InvalidArgument(format!(
            "refusing to {operation} without --i-understand. Re-run with --i-understand, \
             or --dry-run to validate without touching the device"
        )));
    }
    Ok(())
}

/// Finish a protocol-only Odin session. EndSession is best-effort: the
/// command itself already succeeded and a wedged close must not turn that
/// into a false failure.
fn finish_odin_session(dev: &Device) {
    if let Err(e) = end_session_v2(dev) {
        eprintln!("[odin] end_session warning (non-fatal): {e}");
    }
}

/// Hardware-erase the userdata partition (0x64/0x07) in its own session.
///
/// Destructive: requires `i_understand` unless `dry_run`, which validates
/// and reports the plan without opening USB.
pub fn odin_erase_userdata(target: &str, i_understand: bool, dry_run: bool) -> Result<String> {
    require_odin_confirmation("erase userdata", i_understand, dry_run)?;
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "erased": false,
            "command": "erase-userdata",
        })
        .to_string());
    }
    eprintln!("[odin] erase userdata (0x64/0x07)");
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    begin_session_v2(&dev).map_err(|e| e.to_string())?;
    let sectors = nand_erase(&dev).map_err(|e| e.to_string())?;
    finish_odin_session(&dev);
    Ok(json!({
        "dry_run": false,
        "erased": true,
        "sectors": sectors,
    })
    .to_string())
}

/// Enable T-Flash redirection (0x64/0x08) in its own session.
///
/// Safety-relevant: T-Flash can relax partition size checks, so the GUI asks
/// for confirmation before invoking this. `dry_run` reports the plan without
/// opening USB.
pub fn odin_t_flash(target: &str, dry_run: bool) -> Result<String> {
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "t_flash": false,
            "would_enable": true,
            "command": "t-flash",
        })
        .to_string());
    }
    eprintln!("[odin] enable T-Flash (0x64/0x08)");
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    begin_session_v2(&dev).map_err(|e| e.to_string())?;
    enable_t_flash(&dev).map_err(|e| e.to_string())?;
    finish_odin_session(&dev);
    Ok(json!({
        "dry_run": false,
        "t_flash": true,
    })
    .to_string())
}

/// Set the device CSC / sales code (0x64/0x09) in its own session.
///
/// The code is validated (exactly three ASCII alphanumerics) before USB is
/// opened; the write itself requires `i_understand` unless `dry_run`.
pub fn odin_set_sales_code(
    target: &str,
    code: &str,
    i_understand: bool,
    dry_run: bool,
) -> Result<String> {
    let normalized = normalize_sales_code(code).map_err(BridgeError::InvalidArgument)?;
    let code = String::from_utf8_lossy(&normalized).to_string();
    require_odin_confirmation("set the sales code", i_understand, dry_run)?;
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "written": false,
            "sales_code": code,
            "command": "sales-code",
        })
        .to_string());
    }
    eprintln!("[odin] set sales code {code} (0x64/0x09)");
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    begin_session_v2(&dev).map_err(|e| e.to_string())?;
    set_sales_code(&dev, &code).map_err(|e| e.to_string())?;
    finish_odin_session(&dev);
    Ok(json!({
        "dry_run": false,
        "written": true,
        "sales_code": code,
    })
    .to_string())
}

/// Reboot the device back into download mode (0x67/0x02).
///
/// The session terminates on the wire as part of the command; `dry_run`
/// validates the target and reports the plan without opening USB.
pub fn odin_reboot_download(target: &str, dry_run: bool) -> Result<String> {
    if target.trim().is_empty() {
        return Err(BridgeError::InvalidArgument(
            "odin_reboot_download requires an explicit target".to_string(),
        ));
    }
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "reboot_download": false,
            "command": "reboot-download",
        })
        .to_string());
    }
    eprintln!("[odin] reboot to download mode (0x67/0x02)");
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    begin_session_v2(&dev).map_err(|e| e.to_string())?;
    reboot_to_download(&dev).map_err(|e| e.to_string())?;
    Ok(json!({
        "dry_run": false,
        "reboot_download": true,
    })
    .to_string())
}

/// Send the PIT to the device (RQT_PIT_SET flow) matching odin4, with the
/// outgoing buffer padded to a 4096-byte multiple like Heimdall's
/// GetPaddedSize(): 0x65/0x00 PIT_SET -> ack; 0x65/0x02 PIT_START(size of
/// PADDED buffer) -> ack; bulk-write PIT data -> 8-byte ack;
/// 0x65/0x03 PIT_COMPLETE -> ack.
fn send_pit<T: OdinTransport>(dev: &T, pit: &[u8], timeout: u64) -> OdinResult<()> {
    const PAD_MULTIPLE: usize = 4096;
    let padded_len = pit.len().div_ceil(PAD_MULTIPLE) * PAD_MULTIPLE;
    let mut padded = vec![0u8; padded_len];
    padded[..pit.len()].copy_from_slice(pit);
    eprintln!("[pit] sending {} bytes (padded to {padded_len})", pit.len());
    let rsp = odin_command(dev, 0x65, 0x00, &[], timeout)?;
    odin_fail_check(&rsp, "PitSet", false)?;
    let rsp = odin_command(dev, 0x65, 0x02, &(padded_len as u32).to_le_bytes(), timeout)?;
    odin_fail_check(&rsp, "PitStart", false)?;
    dev.send_raw(&padded)?;
    let rsp = dev.recv_raw(512, timeout)?;
    odin_fail_check(&rsp, "PitData", false)?;
    let rsp = odin_command(dev, 0x65, 0x03, &[], timeout)?;
    odin_fail_check(&rsp, "PitComplete", false)
}

/// End the session (0x67/0x00).
fn end_session_v2<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    let rsp = odin_command(dev, 0x67, 0x00, &[], 15)?;
    odin_fail_check(&rsp, "EndSession", false)
}

/// Reboot the device after a completed flash (0x67/0x01).
fn reboot_v2<T: OdinTransport>(dev: &T) -> OdinResult<()> {
    let rsp = odin_command(dev, CTRL_END_SESSION, CLOSE_REBOOT, &[], 15)?;
    odin_fail_check(&rsp, "Reboot", false)
}

/// Find a PIT entry through the shared normalized matcher (case-insensitive,
/// stacked image/container suffixes stripped, partition name then flash
/// filename). Single source of truth with `pit::find_in`.
fn resolve_pit_entry(
    pit: &[u8],
    name: &str,
) -> std::result::Result<crate::pit::PitEntry, String> {
    match crate::pit::find_entry_in_raw(pit, name) {
        Ok(Some(entry)) => Ok(entry),
        Ok(None) => Err(format!("partition '{name}' not found in PIT")),
        Err(e) => Err(e.to_string()),
    }
}

/// Find a PIT entry by partition name and return
/// (binary_type, device_type, identifier, blockSizeOrOffset, blockCount).
/// Kept for existing callers/tests; new code uses `resolve_pit_entry`.
#[allow(dead_code)]
fn find_pit_entry(
    pit: &[u8],
    name: &str,
) -> std::result::Result<(u32, u32, u32, u32, u32), String> {
    let e = resolve_pit_entry(pit, name)?;
    Ok((
        e.binary_type,
        e.device_type,
        e.identifier,
        e.block_size,
        e.block_count,
    ))
}

/// Refuse an image larger than its PIT partition. Only block-addressed flash
/// devices (MMC/UFS) with a nonzero capacity are checked; `skip` is the
/// explicit `ODIN_SKIP_SIZE_CHECK=1` override.
fn check_partition_capacity(
    entry: &crate::pit::PitEntry,
    image_size: u64,
    skip: bool,
) -> std::result::Result<(), String> {
    if skip || !crate::pit::capacity_check_applies(entry) {
        return Ok(());
    }
    let capacity = crate::pit::partition_capacity_bytes(entry);
    if image_size > capacity {
        let sector = capacity
            .checked_div(entry.block_count as u64)
            .unwrap_or(crate::pit::SECTOR_SIZE);
        return Err(format!(
            "{}: image is {} bytes but PIT partition capacity is {} bytes \
             ({} blocks x {} bytes/sector); refusing oversized write \
             (set ODIN_SKIP_SIZE_CHECK=1 to override)",
            entry.name, image_size, capacity, entry.block_count, sector
        ));
    }
    Ok(())
}

/// Resolve a partition and validate its image against the PIT before any
/// session write command is sent (`SetTotalBytes` included).
fn preflight_partition_write(
    pit: &[u8],
    partition: &str,
    image_file: &str,
) -> std::result::Result<(crate::pit::PitEntry, u64), String> {
    let entry = resolve_pit_entry(pit, partition)?;
    let total = std::fs::metadata(image_file)
        .map_err(|e| format!("stat image: {e}"))?
        .len();
    check_partition_capacity(&entry, total, skip_size_check())?;
    Ok((entry, total))
}

/// True when a PIT entry names the dynamic-partition `super` target, either
/// by partition name or by its flash filename.
fn is_super_pit_entry(entry: &crate::pit::PitEntry) -> bool {
    entry.name.eq_ignore_ascii_case("super")
        || entry.flash_filename.eq_ignore_ascii_case("super.img")
}

/// One standalone image resolved against the PIT and prepared for flashing.
#[derive(Debug)]
struct PreparedStandalonePartition {
    partition: String,
    entry: crate::pit::PitEntry,
    image: crate::fwtar::PreparedStandaloneImage,
    super_used_size: Option<u32>,
}

/// Preflight a standalone partition image: resolve its PIT entry, prepare it
/// (LZ4/zstd decompression + sparse expansion into temp staging), check PIT
/// capacity against the prepared raw size, and capture DDP `super_used_size`
/// only for `super` targets.
fn prepare_standalone_partition(
    pit: &[u8],
    partition: &str,
    image_file: &str,
    index: usize,
) -> std::result::Result<PreparedStandalonePartition, String> {
    let entry = resolve_pit_entry(pit, partition)?;
    let image = crate::fwtar::prepare_standalone_image(Path::new(image_file), index)
        .map_err(|e| e.to_string())?;
    check_partition_capacity(&entry, image.size, skip_size_check())?;
    let super_used_size = if is_super_pit_entry(&entry) {
        crate::fwtar::super_used_size_from_raw(&image.prepared).filter(|v| *v > 0)
    } else {
        None
    };
    Ok(PreparedStandalonePartition {
        partition: partition.to_string(),
        entry,
        image,
        super_used_size,
    })
}

/// Maximum decompressed bytes per compressed LZ4 slice. Samsung bootloaders
/// stage one slice at a time; the reference streaming limit is 30 MiB.
const MAX_LZ4_SLICE_DECOMPRESSED: u64 = 30 * 1024 * 1024;

/// Decide whether a partition's original LZ4 frame can be streamed to the
/// bootloader for on-device decompression instead of the host-prepared image.
/// Decided entirely up front: if the device does not advertise compressed
/// transfer, the session is legacy, or the frame's constraints do not match
/// (1 MiB independent blocks, no checksums/dictionary, explicit content size)
/// the normal uncompressed path is used. The decompressed frame must also be
/// byte-for-byte what the prepared image represents (size equality guards
/// against sparse-expanded images whose prepared form differs from the frame
/// content).
fn select_lz4_passthrough(
    caps: &SessionCaps,
    lz4_source: Option<&Path>,
    prepared_size: u64,
) -> Option<(std::path::PathBuf, crate::fwtar::Lz4FrameIndex)> {
    if !caps.compressed || caps.legacy {
        return None;
    }
    let src = lz4_source?;
    match crate::fwtar::lz4_frame_index(src) {
        Ok(index) => {
            if !crate::fwtar::lz4_passthrough_ok(&index) {
                eprintln!(
                    "[flash] LZ4 passthrough disabled for {}: frame constraints not met; using prepared image",
                    src.display()
                );
                None
            } else if index.content_size != prepared_size {
                eprintln!(
                    "[flash] LZ4 passthrough disabled for {}: decompressed content ({} bytes) differs from prepared image ({} bytes); using prepared image",
                    src.display(),
                    index.content_size,
                    prepared_size
                );
                None
            } else {
                Some((src.to_path_buf(), index))
            }
        }
        Err(e) => {
            eprintln!(
                "[flash] LZ4 passthrough disabled for {}: {e}; using prepared image",
                src.display()
            );
            None
        }
    }
}

/// Archive-member counterpart of [`select_lz4_passthrough`]: a streamed
/// member carries its LZ4 frame index from preparation, and its frame lives
/// at `base_offset` inside the archive file (0 for the staged fallback, whose
/// frame is the `lz4_source` file itself). Selection conditions and stderr
/// diagnostics match the standalone path.
fn select_archive_lz4_passthrough(
    caps: &SessionCaps,
    member: &crate::fwtar::PreparedArchiveMember,
    prepared_size: u64,
) -> Option<(std::path::PathBuf, u64, crate::fwtar::Lz4FrameIndex)> {
    if !caps.compressed || caps.legacy {
        return None;
    }
    if !member.lz4_source {
        return None;
    }
    let (source, base_offset, index, label) = match (&member.encoding, &member.storage) {
        (
            crate::fwtar::MemberEncoding::Lz4Indexed { index },
            crate::fwtar::MemberStorage::ArchiveRange { archive, offset },
        ) => (
            std::path::PathBuf::from(archive),
            *offset,
            index.clone(),
            format!("{archive}:{}", member.name),
        ),
        (
            crate::fwtar::MemberEncoding::Lz4Indexed { index },
            crate::fwtar::MemberStorage::StagedFile {
                lz4_source: Some(source),
                ..
            },
        ) => (
            source.clone(),
            0,
            index.clone(),
            source.display().to_string(),
        ),
        // Staged fallback (non-seekable input): index the extracted frame
        // exactly like a standalone `.lz4` image.
        (
            _,
            crate::fwtar::MemberStorage::StagedFile {
                lz4_source: Some(source),
                ..
            },
        ) => match crate::fwtar::lz4_frame_index(source) {
            Ok(index) => (
                source.clone(),
                0,
                index,
                source.display().to_string(),
            ),
            Err(e) => {
                eprintln!(
                    "[flash] LZ4 passthrough disabled for {}: {e}; using prepared image",
                    source.display()
                );
                return None;
            }
        },
        // LZ4Stream means the frame could not be indexed (linked blocks,
        // checksums, no content size): host-side decompression only.
        (_, crate::fwtar::MemberStorage::ArchiveRange { .. }) => {
            eprintln!(
                "[flash] LZ4 passthrough disabled for {}: frame is not block-indexed; using prepared image",
                member.name
            );
            return None;
        }
        _ => {
            eprintln!(
                "[flash] LZ4 passthrough disabled for {}: no LZ4 source; using prepared image",
                member.name
            );
            return None;
        }
    };
    if !crate::fwtar::lz4_passthrough_ok(&index) {
        eprintln!(
            "[flash] LZ4 passthrough disabled for {label}: frame constraints not met; using prepared image"
        );
        return None;
    }
    if index.content_size != prepared_size {
        eprintln!(
            "[flash] LZ4 passthrough disabled for {label}: decompressed content ({} bytes) differs from prepared image ({} bytes); using prepared image",
            index.content_size, prepared_size
        );
        return None;
    }
    Some((source, base_offset, index))
}

/// Stream a whole LZ4 frame to a bootloader that advertises compressed
/// transfer (0x66/0x05 once, then per whole-block slice 0x66/0x06, padded
/// packet_size chunks acked from index 0, 0x66/0x07 commit). Slices are
/// independent block groups of at most 30 MiB decompressed. There is no
/// fallback to uncompressed mid-partition: every slice and size is validated
/// before the first compressed command.
///
/// `base_offset` is where the frame starts inside `lz4_path` (0 for a
/// standalone `.lz4` file, the member offset for an archive range); frame
/// block offsets are relative to the frame start.
#[allow(clippy::too_many_arguments)]
fn flash_lz4_partition<T: OdinTransport>(
    dev: &T,
    partition: &str,
    entry: &crate::pit::PitEntry,
    lz4_path: &Path,
    index: &crate::fwtar::Lz4FrameIndex,
    base_offset: u64,
    caps: &SessionCaps,
    large: bool,
    session_last: bool,
    boot_update: u32,
    efs_clear: u32,
) -> std::result::Result<u32, String> {
    let packet_size = caps.packet_size as usize;
    if packet_size == 0 {
        return Err(format!("{partition}: invalid negotiated packet size"));
    }
    let slices =
        crate::fwtar::lz4_passthrough_slices(index, MAX_LZ4_SLICE_DECOMPRESSED);
    if slices.is_empty() {
        return Err(format!("{partition}: LZ4 frame has no blocks"));
    }
    for (si, slice) in slices.iter().enumerate() {
        if slice.stored_len == 0 || slice.stored_len > u32::MAX as u64 {
            return Err(format!(
                "{partition}: slice {si} has unsupported stored length {}",
                slice.stored_len
            ));
        }
        if slice.decompressed_len == 0
            || slice.decompressed_len > MAX_LZ4_SLICE_DECOMPRESSED
        {
            return Err(format!(
                "{partition}: slice {si} has unsupported decompressed length {}",
                slice.decompressed_len
            ));
        }
    }
    let mut file = std::fs::File::open(lz4_path).map_err(|e| {
        format!(
            "{partition}: open LZ4 source {}: {e}",
            lz4_path.display()
        )
    })?;
    eprintln!(
        "[flash] {partition}: compressed LZ4 passthrough ({} bytes stored, {} slices, {} bytes decompressed)",
        index.file_len,
        slices.len(),
        index.content_size
    );
    request_file_flash_compressed(dev)
        .map_err(|e| format!("{partition}: request compressed flash: {e}"))?;
    let mut buf = vec![0u8; packet_size];
    let total_decompressed = index.content_size.max(1);
    let mut sent_decomp = 0u64;
    let mut last_report_pct = 0u32;
    for (si, slice) in slices.iter().enumerate() {
        let stored_len = slice.stored_len;
        request_sequence_flash_compressed(
            dev,
            stored_len as u32,
            slice.decompressed_len as u32,
        )
        .map_err(|e| format!("{partition}: slice {si}: {e}"))?;
        let seek_to = base_offset
            .checked_add(slice.offset)
            .ok_or_else(|| format!("{partition}: slice {si} offset overflow"))?;
        file.seek(SeekFrom::Start(seek_to))
            .map_err(|e| format!("{partition}: seek LZ4 slice {si}: {e}"))?;
        let mut remaining = stored_len as usize;
        let mut chunk_index = 0u32;
        while remaining > 0 {
            buf.fill(0);
            let want = remaining.min(packet_size);
            file.read_exact(&mut buf[..want])
                .map_err(|e| format!("{partition}: read LZ4 slice {si}: {e}"))?;
            send_file_part(dev, &buf, chunk_index, 120)
                .map_err(|e| format!("{partition}: compressed slice {si}: {e}"))?;
            chunk_index += 1;
            remaining -= want;
        }
        let is_last = if si + 1 == slices.len() && session_last {
            1
        } else {
            0
        };
        let mut size_field = slice.decompressed_len;
        if large {
            let rem = size_field % 512;
            if rem != 0 {
                size_field += 512 - rem;
            }
        }
        if size_field > u32::MAX as u64 {
            return Err(format!(
                "{partition}: slice {si} decompressed commit size {size_field} exceeds u32"
            ));
        }
        end_sequence_flash_compressed(
            dev,
            entry.binary_type,
            entry.device_type,
            entry.identifier,
            size_field as u32,
            is_last,
            efs_clear,
            boot_update,
        )
        .map_err(|e| format!("{partition}: end compressed slice {si}: {e}"))?;
        sent_decomp += slice.decompressed_len;
        let pct =
            (sent_decomp.min(total_decompressed) * 100 / total_decompressed) as u32;
        if pct >= last_report_pct + 2 || si + 1 == slices.len() {
            eprintln!(
                "[progress] {partition}: {pct}% ({}/{} decompressed)",
                sent_decomp.min(total_decompressed),
                total_decompressed
            );
            last_report_pct = pct;
        }
    }
    reset_flash_count(dev)
        .map_err(|e| format!("{partition}: reset flash count: {e}"))?;
    eprintln!(
        "[flash] {partition}: done, {} compressed slices",
        slices.len()
    );
    Ok(slices.len() as u32)
}

/// Flash one raw image to a partition. Assumes an active session (begin already
/// done); does request_file_flash + sequences + reset_flash_count, matching
/// odin4's per-partition behavior. Returns number of sequences sent.
#[allow(dead_code)]
fn flash_one_partition<T: OdinTransport>(
    dev: &T,
    pit: &[u8],
    partition: &str,
    image_file: &str,
    caps: &SessionCaps,
    large: bool,
) -> std::result::Result<u32, String> {
    flash_one_partition_ext(
        dev,
        pit,
        partition,
        image_file,
        caps,
        large,
        true,
        None,
    )
}

/// Validate and announce one partition write before any session command:
/// PIT read-only warning, total size conversion, `boot_update`/`efs_clear`
/// overrides and the parseable target log line. Shared by the standalone
/// file path and the streamed archive-member path so both emit identical
/// diagnostics.
fn prepare_flash_target(
    partition: &str,
    entry: &crate::pit::PitEntry,
    total_u64: u64,
) -> std::result::Result<(usize, u32, u32), String> {
    if crate::pit::is_read_only(entry) {
        eprintln!(
            "[flash] warning: {} is marked read-only in the PIT attributes; writing anyway",
            entry.name
        );
    }
    let total: usize = total_u64
        .try_into()
        .map_err(|_| format!("{partition}: image too large for this host"))?;
    let boot_update = env_override("ODIN_BOOT_UPDATE")
        .unwrap_or_else(|| u32::from(is_bootloader_partition(&entry.name)));
    let efs_clear = env_override("ODIN_EFS_CLEAR").unwrap_or(0);
    eprintln!(
        "[flash] {partition}: {total} bytes, binary_type={} ident={} boot_update={boot_update} efs_clear={efs_clear}",
        entry.binary_type, entry.identifier
    );
    Ok((total, boot_update, efs_clear))
}

/// Flash one raw image stream to a partition. `reader` must yield exactly
/// `total` bytes; per-packet short reads are zero-filled as before, and the
/// total streamed length is verified after the sequence loop so a truncated
/// source can never be reported as a successful flash.
#[allow(clippy::too_many_arguments)]
fn flash_reader_partition<T: OdinTransport>(
    dev: &T,
    partition: &str,
    entry: &crate::pit::PitEntry,
    reader: &mut dyn Read,
    total: usize,
    caps: &SessionCaps,
    large: bool,
    session_last: bool,
    boot_update: u32,
    efs_clear: u32,
) -> std::result::Result<u32, String> {
    let (binary_type, device_type, identifier) =
        (entry.binary_type, entry.device_type, entry.identifier);
    let packet_size = caps.packet_size;
    let legacy = caps.legacy;
    request_file_flash(dev).map_err(|e| e.to_string())?;

    let mut buf = vec![0u8; packet_size as usize];

    // Sequence geometry matching odin4: up to 30 sequences of packet_size
    // (modern 1MiB) or 240 (legacy 128KiB); each sequence is a set of
    // packet_size chunks, and each chunk is acknowledged individually by the
    // bootloader.
    let mut sent = 0usize;
    let mut streamed = 0usize;
    let mut sequence = 0u32;

    // Report progress to stderr as parseable lines so the Python bridge can
    // show live percentage on screen. Emitted at least once per sequence.
    let mut last_report_pct = 0u32;
    let partition_start = std::time::Instant::now();

    let sequence_count = if legacy { 240 } else { 30 };
    let max_seq_bytes = packet_size as usize * sequence_count;
    while sent < total {
        let remaining = total - sent;
        let real_size = remaining.min(max_seq_bytes);
        let aligned =
            (real_size + packet_size as usize - 1) / packet_size as usize * packet_size as usize;
        eprintln!("[flash]   seq {sequence}: real={real_size} aligned={aligned} ({sent}/{total})");
        request_sequence_flash(dev, aligned as u32)
            .map_err(|e| format!("{partition}: sequence {sequence}: {e}"))?;

        let mut index = 0u32;
        let parts = aligned / packet_size as usize;
        for _p in 0..parts {
            buf[..packet_size as usize].fill(0);
            let mut got = 0usize;
            while got < packet_size as usize {
                let n = reader
                    .read(&mut buf[got..packet_size as usize])
                    .map_err(|e| format!("{partition}: read image at byte {sent}: {e}"))?;
                if n == 0 {
                    break;
                }
                got += n;
            }
            streamed += got;
            send_file_part(dev, &buf, index, 120)
                .map_err(|e| format!("{partition}: byte {sent}: {e}"))?;
            index += 1;

            sent += packet_size as usize;
            if sent > total {
                sent = total;
            }
            let pct = (sent * 100 / total) as u32;
            if pct >= last_report_pct + 2 || sent >= total {
                // Throughput + ETA: elapsed since this partition's start.
                let elapsed = partition_start.elapsed().as_secs_f64();
                let mbps = if elapsed > 0.05 {
                    sent as f64 / (1024.0 * 1024.0) / elapsed
                } else {
                    0.0
                };
                let eta = if mbps > 0.01 && sent > 0 {
                    let remain = total - sent;
                    format!(", eta {:.0}s", remain as f64 / (1024.0 * 1024.0) / mbps)
                } else {
                    String::new()
                };
                eprintln!("[progress] {partition}: {pct}% ({sent}/{total}, {mbps:.1} MB/s{eta})");
                last_report_pct = pct;
            }
        }

        let is_last = if sent >= total && session_last { 1 } else { 0 };
        let mut final_size = real_size;
        if is_last == 1 && large {
            // Large partitions (super/system/userdata) get the last real_size
            // padded to a 512-byte boundary, matching odin4.
            let rem = final_size % 512;
            if rem != 0 {
                final_size += 512 - rem;
            }
        }
        end_sequence_flash(
            dev,
            binary_type,
            device_type,
            identifier,
            final_size as u32,
            is_last,
            efs_clear,
            boot_update,
        )
        .map_err(|e| format!("{partition}: end sequence {sequence}: {e}"))?;
        sequence += 1;
    }
    if streamed != total {
        return Err(format!(
            "{partition}: image stream ended after {streamed} of {total} bytes"
        ));
    }

    reset_flash_count(dev).map_err(|e| format!("{partition}: reset flash count: {e}"))?;
    eprintln!("[flash] {partition}: done, {sequence} sequences, {sent} bytes");
    Ok(sequence)
}

/// `session_last`: mark this partition's final sequence with is_last=1 ONLY
/// when it is the LAST partition of the whole session. Live-device finding:
/// Loke interprets is_last=1 as "finalize the session" - sending it on every
/// partition makes the NEXT commit fail deterministically with -5.
#[allow(clippy::too_many_arguments)]
fn flash_one_partition_ext<T: OdinTransport>(
    dev: &T,
    pit: &[u8],
    partition: &str,
    image_file: &str,
    caps: &SessionCaps,
    large: bool,
    session_last: bool,
    lz4_source: Option<&Path>,
) -> std::result::Result<u32, String> {
    let entry = resolve_pit_entry(pit, partition)?;
    let total_u64 = std::fs::metadata(image_file)
        .map_err(|e| format!("stat image: {e}"))?
        .len();
    check_partition_capacity(&entry, total_u64, skip_size_check())?;
    let (total, boot_update, efs_clear) =
        prepare_flash_target(partition, &entry, total_u64)?;

    if let Some((lz4_path, index)) =
        select_lz4_passthrough(caps, lz4_source, total_u64)
    {
        return flash_lz4_partition(
            dev,
            partition,
            &entry,
            &lz4_path,
            &index,
            0,
            caps,
            large,
            session_last,
            boot_update,
            efs_clear,
        );
    }

    let mut file = std::fs::File::open(image_file).map_err(|e| format!("open image: {e}"))?;
    flash_reader_partition(
        dev,
        partition,
        &entry,
        &mut file,
        total,
        caps,
        large,
        session_last,
        boot_update,
        efs_clear,
    )
}

/// Flash one prepared archive member straight from the archive (or its staged
/// fallback file) without materializing the prepared image on disk. The
/// stream is decoded/sparse-expanded on the fly by `open_prepared_reader`, or
/// - when the bootloader accepts compressed transfer and the member's frame
/// qualifies - its original LZ4 blocks are passed through from the archive
/// range starting at the member offset.
#[allow(clippy::too_many_arguments)]
fn flash_prepared_member<T: OdinTransport>(
    dev: &T,
    pit: &[u8],
    partition: &str,
    member: &crate::fwtar::PreparedArchiveMember,
    caps: &SessionCaps,
    large: bool,
    session_last: bool,
) -> std::result::Result<u32, String> {
    let entry = resolve_pit_entry(pit, partition)?;
    let total_u64 = member.prepared_size;
    check_partition_capacity(&entry, total_u64, skip_size_check())?;
    let (total, boot_update, efs_clear) =
        prepare_flash_target(partition, &entry, total_u64)?;

    if let Some((lz4_path, base_offset, index)) =
        select_archive_lz4_passthrough(caps, member, total_u64)
    {
        return flash_lz4_partition(
            dev,
            partition,
            &entry,
            &lz4_path,
            &index,
            base_offset,
            caps,
            large,
            session_last,
            boot_update,
            efs_clear,
        );
    }

    let mut reader = crate::fwtar::open_prepared_reader(member)
        .map_err(|e| format!("{partition}: open {}: {e}", member.name))?;
    flash_reader_partition(
        dev,
        partition,
        &entry,
        &mut *reader,
        total,
        caps,
        large,
        session_last,
        boot_update,
        efs_clear,
    )
}

/// Flash a single raw image to a named partition in its own session.
pub fn odin_flash_partition(
    target: &str,
    pit_file: &str,
    partition: &str,
    image_file: &str,
) -> Result<String> {
    let pit = std::fs::read(pit_file).map_err(|e| format!("read pit: {e}"))?;
    let item = prepare_standalone_partition(&pit, partition, image_file, 0)
        .map_err(|e| e.to_string())?;
    let total_u64 = item.image.size;
    let total: usize = total_u64
        .try_into()
        .map_err(|_| format!("{partition}: image too large for this host"))?;

    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    eprintln!("[flash] handshake ok");
    let caps = begin_session_v2(&dev).map_err(|e| e.to_string())?;
    eprintln!(
        "[flash] session ok, packet_size={}, legacy={} compressed={} version={}",
        caps.packet_size, caps.legacy, caps.compressed, caps.version
    );

    set_total_bytes(&dev, total_u64).map_err(|e| e.to_string())?;
    if caps.version >= 3 {
        if let Some(used) = item.super_used_size {
            if used > 0 {
                eprintln!("[flash] DDP super size check (0x6a/0x00): used_size={used}");
                check_super_size(&dev, used)
                    .map_err(|e| format!("DDP super size check failed: {e}"))?;
            }
        }
    }
    let is_large = matches!(
        item.entry.name.to_ascii_lowercase().as_str(),
        "super" | "system" | "userdata"
    );
    let prepared_path = item.image.prepared.to_string_lossy().to_string();
    let sequences = flash_one_partition_ext(
        &dev,
        &pit,
        partition,
        &prepared_path,
        &caps,
        is_large,
        true,
        item.image.lz4_source.as_deref(),
    )
    .map_err(|e| e.to_string())?;

    if let Err(e) = end_session_v2(&dev) {
        // EndSession (0x67/0x00) can return BOOTLOADER_FAIL on some devices
        // after the partition data was fully written and acknowledged. It is
        // teardown only; treat as non-fatal unless ODIN_STRICT=1.
        if strict_mode() {
            return Err(format!("end_session failed under ODIN_STRICT=1: {e}").into());
        }
        eprintln!("[flash] end_session warning (non-fatal): {e}");
    }
    eprintln!("[flash] end_session ok");

    Ok(serde_json::json!({
        "partition": partition,
        "bytes": total,
        "sequences": sequences,
        "packet_size": caps.packet_size,
    })
    .to_string())
}

/// Flash multiple raw images (partition=file pairs) in ONE session, then
/// end the session and reboot. Mirrors odin4's multi-archive flow:
/// begin -> send_pit (optional) -> total_bytes(sum of all) -> flash each -> end -> reboot.
pub fn odin_flash_multi(
    target: &str,
    pit_file: &str,
    files: &[(&str, &str)],
    reboot: bool,
) -> Result<String> {
    let pit = std::fs::read(pit_file).map_err(|e| format!("read pit: {e}"))?;

    let mut prepared_items: Vec<PreparedStandalonePartition> = Vec::with_capacity(files.len());
    let mut total_bytes = 0u64;
    for (index, (partition, image_file)) in files.iter().enumerate() {
        let item = prepare_standalone_partition(&pit, partition, image_file, index)
            .map_err(|e| format!("{partition}: {e}"))?;
        total_bytes = total_bytes
            .checked_add(item.image.size)
            .ok_or_else(|| format!("{partition}: total bytes overflow"))?;
        prepared_items.push(item);
    }

    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    eprintln!("[flash] handshake ok");
    let caps = begin_session_v2(&dev).map_err(|e| e.to_string())?;
    eprintln!(
        "[flash] session ok, packet_size={}, legacy={} compressed={} version={}",
        caps.packet_size, caps.legacy, caps.compressed, caps.version
    );

    // NOTE: the reference odin4 never sends a PIT to the device during a
    // firmware flash - it only *reads* the device's own PIT to learn partition
    // geometry. Pushing an external PIT here makes the DA flag the session
    // ("PitComplete: bootloader fail"), which prevents a clean hash-table
    // rebuild. The local PIT is used only for partition lookups below.

    set_total_bytes(&dev, total_bytes).map_err(|e| e.to_string())?;
    eprintln!("[flash] set_total_bytes ok ({total_bytes} bytes total)");

    // Last super entry wins, even when its image has no embedded DDP used size.
    let super_used = prepared_items
        .iter()
        .rev()
        .find(|item| is_super_pit_entry(&item.entry))
        .and_then(|item| item.super_used_size);
    if caps.version >= 3 {
        if let Some(used) = super_used {
            if used > 0 {
                eprintln!("[flash] DDP super size check (0x6a/0x00): used_size={used}");
                check_super_size(&dev, used)
                    .map_err(|e| format!("DDP super size check failed: {e}"))?;
            }
        }
    }

    let mut results = Vec::new();
    for (idx, item) in prepared_items.iter().enumerate() {
        let is_large = matches!(
            item.entry.name.to_ascii_lowercase().as_str(),
            "super" | "system" | "userdata"
        );
        // is_last=1 only on the session's true final partition (live-device
        // finding: per-partition is_last closes the flash context and the
        // NEXT commit fails -5).
        let session_last = idx + 1 == prepared_items.len();
        let prepared_path = item.image.prepared.to_string_lossy().to_string();
        let sequences = flash_one_partition_ext(
            &dev,
            &pit,
            &item.partition,
            &prepared_path,
            &caps,
            is_large,
            session_last,
            item.image.lz4_source.as_deref(),
        )
        .map_err(|e| e.to_string())?;
        results.push((item.partition.clone(), sequences));
    }

    if let Err(e) = end_session_v2(&dev) {
        // On some devices end_session (0x67/0x00) returns BOOTLOADER_FAIL even
        // after all partition data was written and acknowledged. It is session
        // teardown only; the data is already committed. Under ODIN_STRICT this
        // is treated as fatal rather than silently tolerated.
        if strict_mode() {
            return Err(format!("end_session failed under ODIN_STRICT=1: {e}").into());
        }
        eprintln!("[flash] end_session warning (non-fatal): {e}");
    }
    if reboot {
        if let Err(e) = reboot_v2(&dev) {
            if strict_mode() {
                return Err(format!("reboot command failed under ODIN_STRICT=1: {e}").into());
            }
            eprintln!("[flash] reboot command warning: {e}");
        } else {
            eprintln!("[flash] reboot command sent");
        }
    }

    Ok(serde_json::json!({
        "partitions": results.iter().map(|(p, s)| json!({"partition": p, "sequences": s})).collect::<Vec<_>>(),
        "total_bytes": total_bytes,
        "reboot": reboot,
    })
    .to_string())
}

/// Turn an archive member name into its partition lookup key: basename with
/// stacked image/container suffixes stripped (`boot.img.lz4` -> `boot`,
/// `system.img.ext4.lz4` -> `system`).
fn member_base(name: &str) -> String {
    let base = std::path::Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(name);
    crate::pit::normalize_part_name(base)
}

/// True when any path component of an archive member is `meta-data`
/// (case-insensitive). Those are bundle metadata (`meta-data/fota.zip`,
/// `meta-data/super_used_size.txt`), never partition images.
fn is_metadata_member(name: &str) -> bool {
    std::path::Path::new(name).components().any(|c| {
        c.as_os_str()
            .to_str()
            .map(|s| s.eq_ignore_ascii_case("meta-data"))
            .unwrap_or(false)
    })
}

/// True for PIT members inside the archive. A normal firmware flash never
/// pushes an external PIT; repartitioning is a separate confirmed operation.
fn is_pit_member(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("pit"))
        .unwrap_or(false)
}

/// Upper bound for reading archive metadata files (`meta-data/*`) through the
/// streaming prepared reader: they are tiny text/zip descriptors, so anything
/// larger is malformed and must not be pulled into memory.
const METADATA_MEMBER_MAX_BYTES: usize = 64 * 1024;

/// Parse `meta-data/super_used_size.txt` when present: a decimal sector
/// count used as the dynamic-partition fallback when the raw `super` image
/// carries no DDP geometry header. Returns `Ok(None)` for other members.
/// The file is read through the prepared (decompressed/sparse-expanded)
/// stream, so both streamed archive members and staged fallbacks work.
fn metadata_super_used_size(
    member: &crate::fwtar::PreparedArchiveMember,
) -> std::result::Result<Option<u32>, String> {
    let basename = std::path::Path::new(&member.name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if !is_metadata_member(&member.name) || !basename.eq_ignore_ascii_case("super_used_size.txt") {
        return Ok(None);
    }
    let bytes = crate::fwtar::read_prepared_bytes(member, METADATA_MEMBER_MAX_BYTES)
        .map_err(|e| format!("cannot read {}: {e}", member.name))?;
    let raw = String::from_utf8(bytes)
        .map_err(|e| format!("cannot read {}: {e}", member.name))?;
    let text = raw.trim();
    let value: u32 = text.parse().map_err(|e| {
        format!(
            "invalid {} value {text:?}: {e}",
            member.name
        )
    })?;
    Ok((value > 0).then_some(value))
}

/// One resolved, validated archive member ready to flash.
#[derive(Debug, Clone)]
struct PlannedFlash {
    partition: String,
    member_name: String,
    /// Prepared member: streamed from its archive range (or the staged
    /// fallback file) at flash time, never extracted by the planner.
    member: crate::fwtar::PreparedArchiveMember,
    /// Prepared (decompressed + sparse-expanded) image size in bytes.
    size: u64,
    read_only: bool,
}

/// Result of the pure planning phase: fully resolved, deduplicated, ordered
/// flash items plus everything skipped/dropped for diagnostics.
#[derive(Debug, Default)]
struct ArchiveFlashPlan {
    items: Vec<PlannedFlash>,
    skipped_metadata: Vec<String>,
    skipped_pit: Vec<String>,
    skipped_unknown: Vec<String>,
    duplicates: Vec<String>,
    warnings: Vec<String>,
    total_bytes: u64,
    super_used_size: Option<u32>,
}

/// Map prepared archive members onto PIT partitions before any write command.
///
/// Rules (all blocking issues returned as `Err`):
/// - `meta-data/...` members and `.pit` members are skipped;
/// - resolution uses the shared normalized PIT matcher (`pit::find_entry_in_raw`);
/// - unresolved members block unless `allow_unknown`;
/// - image-vs-partition capacity is checked against the prepared
///   (decompressed + sparse-expanded) size unless `skip_size`;
/// - read-only PIT targets produce warnings;
/// - duplicate targets keep the last image (warn naming both);
/// - ordering places `up_param` last and `userdata` just before it.
fn build_archive_plan(
    pit: &[u8],
    staged: &[crate::fwtar::PreparedArchiveMember],
    allow_unknown: bool,
    skip_size: bool,
) -> std::result::Result<ArchiveFlashPlan, String> {
    let mut plan = ArchiveFlashPlan::default();
    let mut blocking: Vec<String> = Vec::new();
    let mut metadata_super_value: Option<u32> = None;
    for member in staged {
        if is_metadata_member(&member.name) {
            match metadata_super_used_size(member) {
                Ok(Some(value)) => {
                    eprintln!(
                        "[archive] {}: super_used_size metadata = {value}",
                        member.name
                    );
                    metadata_super_value = Some(value);
                }
                Ok(None) => {}
                Err(e) => blocking.push(format!("{}: {e}", member.name)),
            }
            eprintln!("[archive] skipping metadata member: {}", member.name);
            plan.skipped_metadata.push(member.name.clone());
            continue;
        }
        if is_pit_member(&member.name) {
            eprintln!(
                "[archive] skipping PIT member (normal flash never pushes an external PIT): {}",
                member.name
            );
            plan.skipped_pit.push(member.name.clone());
            continue;
        }
        let base = member_base(&member.name);
        let entry = match resolve_pit_entry(pit, &base) {
            Ok(e) => e,
            Err(_) => {
                plan.skipped_unknown.push(member.name.clone());
                continue;
            }
        };
        if let Err(e) = check_partition_capacity(&entry, member.prepared_size, skip_size) {
            blocking.push(format!("{}: {e}", member.name));
            continue;
        }
        let read_only = crate::pit::is_read_only(&entry);
        if read_only {
            let msg = format!(
                "partition '{}' (member '{}') is marked read-only in PIT attributes",
                entry.name, member.name
            );
            eprintln!("[archive] warning: {msg}");
            plan.warnings.push(msg);
        }
        let key = entry.name.to_ascii_lowercase();
        if let Some(pos) = plan
            .items
            .iter()
            .position(|p| p.partition.to_ascii_lowercase() == key)
        {
            let old = plan.items.remove(pos);
            let msg = format!(
                "duplicate target '{}': {} and {} both map to it; keeping last ({})",
                entry.name, old.member_name, member.name, member.name
            );
            eprintln!("[archive] warning: {msg}");
            plan.duplicates.push(msg);
        }
        plan.items.push(PlannedFlash {
            partition: entry.name.clone(),
            member_name: member.name.clone(),
            member: member.clone(),
            size: member.prepared_size,
            read_only,
        });
    }
    if !plan.skipped_unknown.is_empty() {
        if allow_unknown {
            eprintln!(
                "[archive] members without a PIT match SKIPPED (--allow-unknown): {:?}",
                plan.skipped_unknown
            );
        } else {
            blocking.push(format!(
                "archive members with no PIT partition match: {:?} \
                 (pass --allow-unknown to skip them)",
                plan.skipped_unknown
            ));
        }
    }
    if !blocking.is_empty() {
        return Err(blocking.join("; "));
    }
    // Ordering after dedup: up_param last, USERDATA last-ish, BL/AP/CP/CSC first.
    plan.items.sort_by_key(|item| {
        match item.partition.to_ascii_lowercase().as_str() {
            "up_param" => 9,
            "userdata" => 8,
            _ => 0,
        }
    });
    plan.total_bytes = plan.items.iter().map(|i| i.size).sum();
    // `PreparedArchiveMember::super_used_size` already holds the prepared
    // (decompressed + sparse-expanded) DDP used size for every member, so the
    // embedded header wins over the metadata fallback exactly as before.
    let embedded = plan
        .items
        .iter()
        .find(|i| i.partition.eq_ignore_ascii_case("super"))
        .and_then(|i| i.member.super_used_size)
        .filter(|v| *v > 0);
    plan.super_used_size = match (embedded, metadata_super_value) {
        (Some(value), _) => {
            eprintln!("[plan] super_used_size={value} (embedded DDP header)");
            Some(value)
        }
        (None, Some(value)) => {
            eprintln!("[plan] super_used_size={value} (metadata fallback)");
            Some(value)
        }
        (None, None) => None,
    };
    Ok(plan)
}

/// Flash a full Samsung firmware archive (.tar / .tar.md5) natively.
///
/// Engine-level odin4 parity and more: md5 trailer verify + strip, tar
/// extraction, LZ4/zstd decompression, Android sparse expansion, PIT-mapped
/// multi-partition flash in ONE session, then reboot or re-download.
///
/// `allow_unknown`: archive members with no PIT partition match are skipped
/// with a warning instead of aborting (odin4's --allow-unknown semantics).
/// `reboot`: send the reboot command after the flash; false leaves the phone
/// in download mode (odin4's --redownload behavior - the reliable way to
/// chain a second flash).
///
/// `ODIN_DRY_RUN=1` stops after staging, device PIT validation and planning:
/// the resolved plan is printed/returned and no write command is sent.
pub fn odin_flash_tar(
    target: &str,
    tar_path: &str,
    allow_unknown: bool,
    reboot: bool,
) -> Result<String> {
    use crate::fwtar;

    // 1. Validate and describe the archive without extracting it: md5
    //    trailer check, tar header/index validation, per-member decoding and
    //    sparse-expansion probes. Regular seekable archives stay on disk and
    //    are streamed from their archive ranges at flash time; only
    //    non-regular inputs (pipes, devices) fall back to staging in
    //    `workdir`.
    let workdir = std::env::temp_dir().join(format!("fp_odin_tar_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&workdir);
    let staged = fwtar::prepare_archive_members(tar_path, &workdir)
        .map_err(|e| format!("archive staging failed: {e}"))?;
    if staged.is_empty() {
        let _ = std::fs::remove_dir_all(&workdir);
        return Err("archive contains no members".into());
    }

    // 2. Open the session and dump the device's own PIT (partition lookups).
    let dev = open_and_handshake(target).map_err(|e| e.to_string())?;
    let caps = begin_session_v2(&dev).map_err(|e| e.to_string())?;
    eprintln!(
        "[flash] session ok, packet_size={} legacy={} compressed={} version={}",
        caps.packet_size, caps.legacy, caps.compressed, caps.version
    );
    let pit = dump_pit(&dev)
        .map_err(|e| format!("PIT dump failed: {e}"))?;
    eprintln!("[flash] device PIT dumped ({} bytes)", pit.len());

    // Device-PIT health gate: a corrupt/overlapping/foreign table must block
    // before mapping or writing anything. Warnings are surfaced, not fatal.
    let pit_health = crate::pit::health(&pit);
    eprintln!("[pit] device PIT: {}", pit_health.summary);
    for f in pit_health
        .findings
        .iter()
        .filter(|f| f.severity == "warn")
    {
        eprintln!("[pit] warning {}: {}", f.code, f.message);
    }
    if pit_health.verdict == "fail" {
        let failures: Vec<String> = pit_health
            .findings
            .iter()
            .filter(|f| f.severity == "fail")
            .map(|f| format!("{}: {}", f.code, f.message))
            .collect();
        let _ = end_session_v2(&dev);
        let _ = std::fs::remove_dir_all(&workdir);
        return Err(format!(
            "device PIT rejected ({} failure(s)): {}",
            failures.len(),
            failures.join("; ")
        )
        .into());
    }

    // Deeper preflight (before any write): the firmware archive name carries
    // the model (AP_A145M_...); the device PIT header carries the internal
    // model string. A mismatch means wrong-model firmware - the #1 brick
    // cause - so refuse before touching a partition.
    {
        let pit_model = crate::pit::parse_header(&pit).model;
        let archive_base = std::path::Path::new(tar_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let archive_model: String = archive_base
            .split(['_', '-'])
            .find_map(|tok| {
                if tok.len() >= 6
                    && tok.starts_with("SM")
                    && tok[2..].chars().all(|c| c.is_ascii_alphanumeric())
                {
                    Some(tok.to_string())
                } else {
                    None
                }
            })
            .or_else(|| {
                // Combination firmware: COMBINATION_A065F_U1_...
                archive_base.split('_').find_map(|tok| {
                    if tok.len() >= 5
                        && tok.starts_with('A')
                        && tok[1..].chars().take(3).all(|c| c.is_ascii_digit())
                    {
                        Some(tok.to_string())
                    } else {
                        None
                    }
                })
            })
            .unwrap_or_default();
        if !pit_model.is_empty() && !archive_model.is_empty() {
            // The PIT model is often the internal codename (A145M...); the
            // archive token is the marketing model (SM-A145M). Compare the
            // numeric core so the SM- prefix never causes a false refusal.
            let strip = |s: &str| s.trim_start_matches("SM-").to_string();
            let pm = strip(&pit_model);
            let am = strip(&archive_model);
            let pm_core: String = pm
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            let am_core: String = am
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            let models_match = pm_core.starts_with(&am_core) || am_core.starts_with(&pm_core);
            if !models_match {
                let _ = end_session_v2(&dev);
                let _ = std::fs::remove_dir_all(&workdir);
                return Err(format!(
                    "Model mismatch: the firmware archive says '{archive_model}' but the device PIT says '{pit_model}'.                      Refusing to flash - a firmware must only be used on its matching model."
                )
                .into());
            }
            eprintln!(
                "[flash] preflight model check OK (archive={archive_model}, pit={pit_model})"
            );
        } else {
            eprintln!("[flash] preflight model check skipped (archive or PIT model unknown)");
        }
    }

    // 3. Pure planning phase: resolve every member, skip metadata/PIT, check
    //    capacities, warn on read-only targets, dedup last-wins, order.
    let plan = match build_archive_plan(&pit, &staged, allow_unknown, skip_size_check()) {
        Ok(p) => p,
        Err(e) => {
            let _ = end_session_v2(&dev);
            let _ = std::fs::remove_dir_all(&workdir);
            return Err(e.into());
        }
    };
    eprintln!(
        "[plan] {} partition(s), {} bytes total, {} duplicate(s), {} warning(s)",
        plan.items.len(),
        plan.total_bytes,
        plan.duplicates.len(),
        plan.warnings.len()
    );
    for (i, item) in plan.items.iter().enumerate() {
        eprintln!(
            "[plan]   {}. {} <- {} ({} bytes{})",
            i + 1,
            item.partition,
            item.member_name,
            item.size,
            if item.member.lz4_source {
                ", lz4 source kept"
            } else {
                ""
            }
        );
    }

    if dry_run_mode() {
        let _ = end_session_v2(&dev);
        let plan_json: Vec<serde_json::Value> = plan
            .items
            .iter()
            .map(|i| {
                json!({
                    "partition": i.partition,
                    "member": i.member_name,
                    "bytes": i.size,
                    "read_only": i.read_only,
                    "lz4_passthrough_candidate": i.member.lz4_source,
                })
            })
            .collect();
        eprintln!("[plan] DRY RUN (ODIN_DRY_RUN=1): no partition was written");
        let _ = std::fs::remove_dir_all(&workdir);
        return Ok(json!({
            "dry_run": true,
            "written": false,
            "plan": plan_json,
            "skipped_metadata": plan.skipped_metadata,
            "skipped_pit": plan.skipped_pit,
            "skipped_unknown": plan.skipped_unknown,
            "duplicates": plan.duplicates,
            "warnings": plan.warnings,
            "total_bytes": plan.total_bytes,
            "super_used_size": plan.super_used_size,
            "device_pit_verdict": pit_health.verdict,
            "reboot": reboot,
        })
        .to_string());
    }

    // 4. SetTotalBytes ONCE with the grand total (matches odin4 + the
    //    flash_multi flow), then flash every partition in one session.
    set_total_bytes(&dev, plan.total_bytes).map_err(|e| e.to_string())?;
    eprintln!(
        "[flash] set_total_bytes ok ({} bytes total)",
        plan.total_bytes
    );

    // DDP super-size check (0x6a/0x00) only on protocol >= 3 bootloaders that
    // were told a DDP super image with a nonzero used size. Rejection is fatal.
    if caps.version >= 3 {
        if let Some(used) = plan.super_used_size {
            if used > 0 {
                eprintln!("[flash] DDP super size check (0x6a/0x00): used_size={used}");
                check_super_size(&dev, used).map_err(|e| {
                    let _ = std::fs::remove_dir_all(&workdir);
                    format!("DDP super size check failed: {e}")
                })?;
            }
        }
    }

    let mut results = Vec::new();
    for (idx, item) in plan.items.iter().enumerate() {
        let is_large = matches!(
            item.partition.to_ascii_lowercase().as_str(),
            "super" | "system" | "userdata"
        );
        let session_last = idx + 1 == plan.items.len();
        let sequences = flash_prepared_member(
            &dev,
            &pit,
            &item.partition,
            &item.member,
            &caps,
            is_large,
            session_last,
        )
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&workdir);
            format!("{}: {e}", item.partition)
        })?;
        results.push((item.partition.clone(), sequences));
    }

    // 5. Teardown: end session, then reboot (or stay in download mode for
    //    the next flash - odin4's --redownload behavior).
    if let Err(e) = end_session_v2(&dev) {
        if strict_mode() {
            let _ = std::fs::remove_dir_all(&workdir);
            return Err(format!("end_session failed under ODIN_STRICT=1: {e}").into());
        }
        eprintln!("[flash] end_session warning (non-fatal): {e}");
    }
    if reboot {
        if let Err(e) = reboot_v2(&dev) {
            if strict_mode() {
                let _ = std::fs::remove_dir_all(&workdir);
                return Err(format!("reboot failed under ODIN_STRICT=1: {e}").into());
            }
            eprintln!("[flash] reboot command warning: {e}");
        } else {
            eprintln!("[flash] reboot command sent");
        }
    }
    let _ = std::fs::remove_dir_all(&workdir);

    Ok(json!({
        "flashed": results.iter().map(|(p, s)| json!({"partition": p, "sequences": s})).collect::<Vec<_>>(),
        "skipped_unknown": plan.skipped_unknown,
        "skipped_metadata": plan.skipped_metadata,
        "skipped_pit": plan.skipped_pit,
        "duplicates": plan.duplicates,
        "warnings": plan.warnings,
        "total_bytes": plan.total_bytes,
        "reboot": reboot,
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pit(entries: usize) -> Vec<u8> {
        // True layout: 28-byte header, entries at 28.
        let mut pit = vec![0u8; 28];
        pit[0..4].copy_from_slice(&0x12349876u32.to_le_bytes());
        pit[4..8].copy_from_slice(&(entries as u32).to_le_bytes());
        for i in 0..entries {
            let mut e = vec![0u8; 132];
            e[0..4].copy_from_slice(&1u32.to_le_bytes()); // binary_type
            e[4..8].copy_from_slice(&0x50u32.to_le_bytes()); // device_type
            e[8..12].copy_from_slice(&(i as u32).to_le_bytes()); // identifier
            e[20..24].copy_from_slice(&512u32.to_le_bytes()); // blockSizeOrOffset
            e[24..28].copy_from_slice(&8u32.to_le_bytes()); // block_count
            let name = format!("partition{i}");
            e[36..36 + name.len()].copy_from_slice(name.as_bytes());
            let fname = format!("{i}.img");
            e[68..68 + fname.len()].copy_from_slice(fname.as_bytes());
            pit.extend_from_slice(&e);
        }
        pit
    }

    #[test]
    fn find_pit_entry_matches_by_name() {
        let pit = make_pit(4);
        let (bt, dt, id, bs, bc) = find_pit_entry(&pit, "partition2").unwrap();
        assert_eq!((bt, dt, id, bs, bc), (1, 0x50, 2, 512, 8));
    }

    #[test]
    fn find_pit_entry_matches_by_flash_filename() {
        let pit = make_pit(2);
        let (_, _, id, _, _) = find_pit_entry(&pit, "1.img").unwrap();
        assert_eq!(id, 1);
    }

    #[test]
    fn find_pit_entry_missing_partition_errors() {
        let pit = make_pit(2);
        assert!(find_pit_entry(&pit, "nope").is_err());
        assert!(find_pit_entry(&pit, "").is_err());
    }

    #[test]
    fn find_pit_entry_rejects_truncated_pit() {
        let pit = make_pit(2);
        assert!(find_pit_entry(&pit[..20], "partition0").is_err());
    }

    #[test]
    fn pit_write_refuses_without_confirmation() {
        // A real write must never start on a bare CLI call.
        let err = validate_odin_pit_options(&OdinPitOptions::default()).unwrap_err();
        assert!(err.to_string().contains("--i-understand"), "{err}");
        // Dry-run is read-only, so it needs no confirmation.
        assert!(validate_odin_pit_options(&OdinPitOptions {
            dry_run: true,
            ..OdinPitOptions::default()
        })
        .is_ok());
        // A confirmed write is allowed.
        assert!(validate_odin_pit_options(&OdinPitOptions {
            i_understand: true,
            ..OdinPitOptions::default()
        })
        .is_ok());
    }

    #[test]
    fn pit_write_rejects_skipping_backup_without_confirmation() {
        let err = validate_odin_pit_options(&OdinPitOptions {
            dry_run: true,
            no_backup: true,
            ..OdinPitOptions::default()
        })
        .unwrap_err();
        assert!(err.to_string().contains("--no-backup"), "{err}");
    }

    #[test]
    fn pit_input_validation_rejects_garbage_before_usb() {
        // Too short.
        assert!(validate_input_pit(&[]).is_err());
        assert!(validate_input_pit(&[0u8; 8]).is_err());
        // Right size, wrong magic.
        let mut bad = make_pit(2);
        bad[0..4].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        assert!(validate_input_pit(&bad).is_err());
        // Implausibly large (past the legal PIT ceiling).
        let huge = vec![0u8; PIT_MAX_BYTES + 1];
        assert!(validate_input_pit(&huge).is_err());
        // A well-formed PIT passes.
        let mut good = vec![0u8; 28];
        good[0..4].copy_from_slice(&0x12349876u32.to_le_bytes());
        good[4..8].copy_from_slice(&2u32.to_le_bytes());
        for i in 0..2u32 {
            let mut e = vec![0u8; 132];
            e[0..4].copy_from_slice(&1u32.to_le_bytes());
            e[4..8].copy_from_slice(&0x50u32.to_le_bytes());
            e[8..12].copy_from_slice(&(i + 1).to_le_bytes()); // nonzero identifier
            e[20..24].copy_from_slice(&(i * 8).to_le_bytes()); // start block
            e[24..28].copy_from_slice(&8u32.to_le_bytes()); // 8 blocks, no overlap
            let name = format!("partition{i}");
            e[36..36 + name.len()].copy_from_slice(name.as_bytes());
            good.extend_from_slice(&e);
        }
        let health = validate_input_pit(&good).unwrap();
        assert_eq!(health.stats.parsed_count, 2);
    }

    #[test]
    fn pit_backup_dir_defaults_to_cache_and_honours_override() {
        let default = OdinPitOptions::default().backup_dir();
        if std::env::var_os("HOME").is_some_and(|h| !h.is_empty()) {
            assert!(
                default.ends_with("flashpilot/pit-backups"),
                "unexpected default: {}",
                default.display()
            );
            // Never inside the cache dir the GUI auto-selects.
            assert!(!default.ends_with("flashpilot/pit"));
        } else {
            assert_eq!(default, std::path::PathBuf::from("flashpilot-odin-pit"));
        }
        let opts = OdinPitOptions {
            backup_dir: Some("/tmp/pit-backups".to_string()),
            ..OdinPitOptions::default()
        };
        assert_eq!(
            opts.backup_dir(),
            std::path::PathBuf::from("/tmp/pit-backups")
        );
    }

    #[test]
    fn find_pit_entry_real_a14m_pit() {
        // Regression against the real firmware PIT in the repo, decoded with
        // the true layout (28-byte header): the bootloader partition must
        // resolve to binary_type=0 (AP), device_type=2 (MMC/eMMC),
        // identifier=80, start block 0, count 8192.
        // The fixture is gitignored firmware - skip (don't fail CI) when a
        // fresh clone doesn't have it.
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/pit/A14M_MEA_OPEN.pit");
        let pit = match std::fs::read(path) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("SKIP: {path} absent ({e}) - needs gitignored firmware");
                return;
            }
        };
        let (bt, dt, id, bs, bc) = find_pit_entry(&pit, "bootloader").unwrap();
        assert_eq!((bt, dt, id, bs, bc), (0, 2, 80, 0, 8192));
        // flash_filename fallback lookup also resolves to the same entry.
        let (bt2, _, id2, _, _) = find_pit_entry(&pit, "preloader.img").unwrap();
        assert_eq!((bt2, id2), (0, 80));
    }

    #[test]
    fn fail_check_accepts_clean_ack() {
        let rsp = [0x64u8, 0, 0, 0, 0, 0, 0, 0];
        assert!(odin_fail_check(&rsp, "test", false).is_ok());
    }

    #[test]
    fn fail_check_rejects_bootloader_fail() {
        let rsp = [0xffu8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        assert!(odin_fail_check(&rsp, "test", false).is_err());
    }

    #[test]
    fn transient_usb_errors_are_identified() {
        assert!(is_transient_usb_error("bulk read: timed out"));
        assert!(is_transient_usb_error("LIBUSB_ERROR_TIMEOUT"));
        assert!(is_transient_usb_error("bulk write: pipe error"));
        assert!(is_transient_usb_error("no device found"));
        assert!(is_transient_usb_error("LIBUSB_ERROR_OVERFLOW"));
        assert!(!is_transient_usb_error("bootloader fail during file part"));
        assert!(!is_transient_usb_error("file part index mismatch"));
        assert!(!is_transient_usb_error("could not open file /nope.img"));
    }

    #[test]
    fn fail_check_progress_tolerated_only_in_lenient_mode() {
        let rsp = [0xffu8, 0xff, 0xff, 0xff, 0xfc, 0xff, 0xff, 0xff]; // ack = -4 (Write)
        std::env::remove_var("ODIN_STRICT");
        assert!(odin_fail_check(&rsp, "test", true).is_ok());
        std::env::set_var("ODIN_STRICT", "1");
        assert!(odin_fail_check(&rsp, "test", true).is_err());
        std::env::remove_var("ODIN_STRICT");
    }

    #[test]
    fn auth_and_size_commit_failures_are_never_treated_as_progress() {
        // -5 (Auth) and -6 (Size) mean the device rejected the write at the
        // end-sequence commit. These must be fatal even in lenient mode: a
        // rejected bootloader must never be reported as a completed flash.
        for ack_le in [[0xfb, 0xff, 0xff, 0xff], [0xfa, 0xff, 0xff, 0xff]] {
            let mut rsp = [0xffu8; 8];
            rsp[4..8].copy_from_slice(&ack_le);
            assert!(
                odin_fail_check(&rsp, "EndSequenceFlash", true).is_err(),
                "ack {:?} must be fatal with ODIN_STRICT unset",
                ack_le,
            );
        }
        // A genuine transfer-progress code (-4 Write) is still tolerated.
        let mut rsp = [0xffu8; 8];
        rsp[4..8].copy_from_slice(&[0xfc, 0xff, 0xff, 0xff]); // ack = -4
        std::env::remove_var("ODIN_STRICT");
        assert!(odin_fail_check(&rsp, "file part", true).is_ok());
    }

    // --- P0/P1 helpers: header layout, matching, capacity ---

    fn make_named_pit(entries: &[(&str, u32, u32, u32, u32)]) -> Vec<u8> {
        // (name, attributes, device_type, block_size, block_count)
        let mut pit = vec![0u8; crate::pit::HEADER_SIZE];
        pit[0..4].copy_from_slice(&0x12349876u32.to_le_bytes());
        pit[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        for (i, (name, attr, dt, bs, bc)) in entries.iter().enumerate() {
            let mut e = vec![0u8; crate::pit::ENTRY_SIZE];
            e[0..4].copy_from_slice(&0u32.to_le_bytes()); // binary_type
            e[4..8].copy_from_slice(&dt.to_le_bytes());
            e[8..12].copy_from_slice(&((i as u32) + 1).to_le_bytes());
            e[12..16].copy_from_slice(&attr.to_le_bytes());
            e[20..24].copy_from_slice(&bs.to_le_bytes());
            e[24..28].copy_from_slice(&bc.to_le_bytes());
            e[36..36 + name.len()].copy_from_slice(name.as_bytes());
            let fname = format!("{}.img", name.to_lowercase());
            e[68..68 + fname.len()].copy_from_slice(fname.as_bytes());
            pit.extend_from_slice(&e);
        }
        pit
    }

    fn prepared_file(
        tmp: &tempfile::TempDir,
        name: &str,
        bytes: &[u8],
    ) -> crate::fwtar::PreparedArchiveMember {
        let path = tmp.path().join(name.replace('/', "_"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, bytes).unwrap();
        let lz4_source = name.to_ascii_lowercase().ends_with(".lz4");
        // `prepare_archive_members` computes this per member at preparation
        // time; mirror it for staged fixtures.
        let super_used_size =
            crate::fwtar::super_used_size_from_raw(&path).filter(|v| *v > 0);
        crate::fwtar::PreparedArchiveMember {
            name: name.to_string(),
            stored_size: bytes.len() as u64,
            prepared_size: bytes.len() as u64,
            encoding: crate::fwtar::MemberEncoding::Raw,
            lz4_source,
            sparse: None,
            super_used_size,
            storage: crate::fwtar::MemberStorage::StagedFile {
                prepared: path,
                lz4_source: None,
            },
        }
    }

    #[test]
    fn normalized_pit_lookup_is_case_and_suffix_insensitive() {
        let pit = make_named_pit(&[("BOOTLOADER", 1, 2, 512, 8)]);
        let (_, dt, id, bs, bc) = find_pit_entry(&pit, "bootloader.img.lz4").unwrap();
        assert_eq!((dt, id, bs, bc), (2, 1, 512, 8));
        let entry = resolve_pit_entry(&pit, "BOOTLOADER").unwrap();
        assert_eq!(entry.name, "BOOTLOADER");
    }

    #[test]
    fn capacity_check_blocks_oversized_mmc_and_ufs_images() {
        let mut e = resolve_pit_entry(
            &make_named_pit(&[("boot", 1, 2, 512, 8)]),
            "boot",
        )
        .unwrap();
        assert_eq!(crate::pit::partition_capacity_bytes(&e), 4096);
        assert!(check_partition_capacity(&e, 4096, false).is_ok());
        let err = check_partition_capacity(&e, 4097, false).unwrap_err();
        assert!(err.contains("capacity"), "{err}");
        // Explicit override.
        assert!(check_partition_capacity(&e, 4097, true).is_ok());
        // UFS sector-size table (4096-byte sectors).
        e.device_type = crate::pit::DEVICE_TYPE_UFS;
        e.block_size = 4096;
        assert_eq!(crate::pit::partition_capacity_bytes(&e), 8 * 4096);
        assert!(check_partition_capacity(&e, 4096 * 8, false).is_ok());
        assert!(check_partition_capacity(&e, 4096 * 8 + 1, false).is_err());
        // Non-block-addressed device types are not size-gated.
        e.device_type = 0x50;
        assert!(check_partition_capacity(&e, 1 << 30, false).is_ok());
        // Zero-block partitions skip the check.
        e.device_type = crate::pit::DEVICE_TYPE_MMC;
        e.block_count = 0;
        assert!(!crate::pit::capacity_check_applies(&e));
        assert!(check_partition_capacity(&e, 1 << 30, false).is_ok());
    }

    #[test]
    fn preflight_rejects_oversized_file_before_any_write() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("boot", 1, 2, 512, 8)]);
        let img = tmp.path().join("boot.img");
        std::fs::write(&img, vec![0u8; 4097]).unwrap();
        let err = preflight_partition_write(
            &pit,
            "boot",
            img.to_str().unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("capacity"), "{err}");
        assert!(preflight_partition_write(&pit, "missing", img.to_str().unwrap()).is_err());
    }

    // --- P1 planner ---

    #[test]
    fn planner_skips_metadata_and_pit_members() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("boot", 1, 2, 512, 100)]);
        let staged = vec![
            prepared_file(&tmp, "meta-data/fota.zip", b"zip"),
            prepared_file(&tmp, "meta-data/super_used_size.txt", b"4096"),
            prepared_file(&tmp, "root.pit", b"pit"),
            prepared_file(&tmp, "boot.img", b"bootdata"),
        ];
        let plan = build_archive_plan(&pit, &staged, false, false).unwrap();
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].partition, "boot");
        assert_eq!(plan.skipped_metadata.len(), 2);
        assert_eq!(plan.skipped_pit, vec!["root.pit".to_string()]);
        assert!(plan.skipped_unknown.is_empty());
    }

    #[test]
    fn planner_duplicates_last_wins_with_warning_and_total() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("boot", 1, 2, 512, 100)]);
        let staged = vec![
            prepared_file(&tmp, "AP/boot.img", b"old"),
            prepared_file(&tmp, "CSC/boot.img", b"newer-image"),
        ];
        let plan = build_archive_plan(&pit, &staged, false, false).unwrap();
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].member_name, "CSC/boot.img");
        assert_eq!(plan.total_bytes, 11);
        assert_eq!(plan.duplicates.len(), 1);
        assert!(plan.duplicates[0].contains("AP/boot.img"));
        assert!(plan.duplicates[0].contains("CSC/boot.img"));
    }

    #[test]
    fn planner_orders_up_param_last_and_userdata_before_it() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[
            ("boot", 1, 2, 512, 100),
            ("userdata", 1, 2, 512, 100),
            ("up_param", 1, 2, 512, 100),
        ]);
        let staged = vec![
            prepared_file(&tmp, "up_param.img", b"u"),
            prepared_file(&tmp, "userdata.img", b"d"),
            prepared_file(&tmp, "boot.img", b"b"),
        ];
        let plan = build_archive_plan(&pit, &staged, false, false).unwrap();
        let names: Vec<&str> = plan.items.iter().map(|i| i.partition.as_str()).collect();
        assert_eq!(names, vec!["boot", "userdata", "up_param"]);
    }

    #[test]
    fn planner_blocks_unresolved_and_respects_allow_unknown() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("boot", 1, 2, 512, 100)]);
        let staged = vec![prepared_file(&tmp, "mystery.img", b"x")];
        let err = build_archive_plan(&pit, &staged, false, false).unwrap_err();
        assert!(err.contains("no PIT partition match"), "{err}");
        let plan = build_archive_plan(&pit, &staged, true, false).unwrap();
        assert!(plan.items.is_empty());
        assert_eq!(plan.skipped_unknown, vec!["mystery.img".to_string()]);
    }

    #[test]
    fn planner_warns_on_read_only_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("BOOTLOADER", 0, 2, 512, 100)]);
        let staged = vec![prepared_file(&tmp, "bootloader.img.lz4", b"raw")];
        let plan = build_archive_plan(&pit, &staged, false, false).unwrap();
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].partition, "BOOTLOADER");
        assert!(plan.items[0].read_only);
        assert!(plan.warnings.iter().any(|w| w.contains("read-only")));
    }

    #[test]
    fn planner_blocks_oversized_member_unless_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("boot", 1, 2, 512, 8)]); // 4096 bytes
        let staged = vec![prepared_file(&tmp, "boot.img", &vec![0u8; 4097])];
        let err = build_archive_plan(&pit, &staged, false, false).unwrap_err();
        assert!(err.contains("capacity"), "{err}");
        let plan = build_archive_plan(&pit, &staged, false, true).unwrap();
        assert_eq!(plan.items.len(), 1);
    }

    #[test]
    fn planner_reads_ddp_super_used_size_from_prepared_image() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("super", 1, 2, 512, 100)]);
        let mut raw = vec![0u8; 0x1004];
        raw[0x400..0x404].copy_from_slice(&1234u32.to_le_bytes());
        raw[0x1000..0x1004].copy_from_slice(&0x616C_4467u32.to_le_bytes());
        let staged = vec![prepared_file(&tmp, "super.img", &raw)];
        let plan = build_archive_plan(&pit, &staged, false, false).unwrap();
        assert_eq!(plan.super_used_size, Some(1234));
    }

    #[test]
    fn planner_uses_metadata_super_used_size_as_fallback_and_skips_it() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("super", 1, 2, 512, 100)]);
        // A plain image with no DDP geometry magic at 0x1000.
        let raw = vec![0u8; 0x1004];
        let staged = vec![
            prepared_file(&tmp, "super.img", &raw),
            prepared_file(&tmp, "meta-data/super_used_size.txt", b"4321\n"),
        ];
        let plan = build_archive_plan(&pit, &staged, false, false).unwrap();
        assert_eq!(plan.super_used_size, Some(4321));
        assert_eq!(plan.items.len(), 1);
        assert!(plan
            .skipped_metadata
            .iter()
            .any(|n| n == "meta-data/super_used_size.txt"));
    }

    #[test]
    fn planner_prefers_embedded_ddp_size_over_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("super", 1, 2, 512, 100)]);
        let mut raw = vec![0u8; 0x1004];
        raw[0x400..0x404].copy_from_slice(&1234u32.to_le_bytes());
        raw[0x1000..0x1004].copy_from_slice(&0x616C_4467u32.to_le_bytes());
        let staged = vec![
            prepared_file(&tmp, "super.img", &raw),
            prepared_file(&tmp, "meta-data/super_used_size.txt", b"4321"),
        ];
        let plan = build_archive_plan(&pit, &staged, false, false).unwrap();
        assert_eq!(plan.super_used_size, Some(1234));
    }

    #[test]
    fn planner_blocks_malformed_metadata_super_used_size() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("boot", 1, 2, 512, 100)]);
        let staged = vec![
            prepared_file(&tmp, "boot.img", b"boot"),
            prepared_file(&tmp, "meta-data/super_used_size.txt", b"not-a-number"),
        ];
        let err = build_archive_plan(&pit, &staged, false, false).unwrap_err();
        assert!(err.contains("super_used_size.txt"), "{err}");
    }

    // --- streamed archive (no staging) planner tests ---

    fn multi_tar(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (name, body) in members {
            let mut h = tar::Header::new_ustar();
            h.set_path(name).unwrap();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append(&h, *body).unwrap();
        }
        b.into_inner().unwrap()
    }

    #[test]
    fn planner_streams_real_archive_members_without_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let lz4_data = vec![b'A'; 2_621_440]; // 2.5 MiB
        let lz4_frame =
            lz4_bytes_of(&lz4_data, lz4_flex::frame::BlockSize::Max1MB, true);
        assert!(
            lz4_frame.len() < 51200,
            "compressed frame should be far smaller than the prepared image (len={})",
            lz4_frame.len()
        );
        let sparse = sparse_dont_care_image(4096, 2); // 40 bytes -> 8192 expanded
        let ddp_sparse = sparse_raw_image(4096, &ddp_raw_8192());
        let tar_bytes = multi_tar(&[
            ("meta-data/fota.zip", &vec![b'P'; 3000]),
            ("boot.img.lz4", &lz4_frame),
            ("system.img", &sparse),
            ("super.img", &ddp_sparse),
            ("meta-data/super_used_size.txt", b"7777\n"),
            ("root.pit", b"pit"),
        ]);
        let path = tmp.path().join("fw.tar");
        std::fs::write(&path, &tar_bytes).unwrap();
        let archive = path.to_string_lossy().to_string();

        let workdir = tmp.path().join("never-created-stage");
        let members = crate::fwtar::prepare_archive_members(&archive, &workdir).unwrap();
        assert!(
            !workdir.exists(),
            "regular seekable archives must be streamed, never extracted to a staging dir"
        );
        for m in &members {
            assert!(
                matches!(
                    &m.storage,
                    crate::fwtar::MemberStorage::ArchiveRange { archive: a, .. } if a == &archive
                ),
                "{} must be served from its archive range",
                m.name
            );
        }

        let pit = make_named_pit(&[
            ("boot", 1, 2, 512, 5200),
            ("system", 1, 2, 512, 16),
            ("super", 1, 2, 512, 100),
        ]);
        let plan = build_archive_plan(&pit, &members, false, false).unwrap();
        assert_eq!(
            plan.skipped_metadata,
            vec![
                "meta-data/fota.zip".to_string(),
                "meta-data/super_used_size.txt".to_string(),
            ]
        );
        assert_eq!(plan.skipped_pit, vec!["root.pit".to_string()]);
        assert!(plan.skipped_unknown.is_empty());
        assert_eq!(plan.items.len(), 3);

        let boot = plan.items.iter().find(|i| i.partition == "boot").unwrap();
        assert_eq!(boot.member_name, "boot.img.lz4");
        assert_eq!(
            boot.size, 2_621_440,
            "planner capacity/total must use the decompressed size"
        );
        assert!(boot.member.lz4_source);
        assert!(matches!(
            boot.member.encoding,
            crate::fwtar::MemberEncoding::Lz4Indexed { .. }
        ));

        let system = plan.items.iter().find(|i| i.partition == "system").unwrap();
        assert_eq!(system.size, 8192, "sparse member must use expanded size");
        assert_eq!(
            system.member.sparse.as_ref().map(|s| s.expanded_size),
            Some(8192)
        );

        // Embedded DDP header (4096) wins over metadata (7777) for `super`.
        let super_item = plan.items.iter().find(|i| i.partition == "super").unwrap();
        assert_eq!(super_item.size, 8192);
        assert_eq!(super_item.member.super_used_size, Some(4096));
        assert_eq!(plan.super_used_size, Some(4096));
        assert_eq!(
            plan.total_bytes,
            2_621_440 + 8192 + 8192,
            "total_bytes must sum prepared sizes"
        );

        // Capacity is checked against prepared size, not the stored LZ4 frame:
        // 51200 bytes fits the stored frame but not the 2.5 MiB image.
        let tiny_pit = make_named_pit(&[("boot", 1, 2, 512, 100)]); // 51200 bytes
        let boot_only: Vec<crate::fwtar::PreparedArchiveMember> = members
            .into_iter()
            .filter(|m| m.name == "boot.img.lz4")
            .collect();
        let err = build_archive_plan(&tiny_pit, &boot_only, false, false).unwrap_err();
        assert!(err.contains("capacity"), "{err}");
    }

    #[test]
    fn planner_reads_metadata_super_used_size_from_streamed_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let raw = vec![0u8; 0x1004]; // no DDP geometry magic
        let tar_bytes = multi_tar(&[
            ("super.img", &raw),
            ("meta-data/super_used_size.txt", b"4321\n"),
        ]);
        let path = tmp.path().join("fw.tar");
        std::fs::write(&path, &tar_bytes).unwrap();
        let archive = path.to_string_lossy().to_string();
        let workdir = tmp.path().join("unused-stage");
        let members = crate::fwtar::prepare_archive_members(&archive, &workdir).unwrap();
        assert!(!workdir.exists());
        assert!(members[0].super_used_size.is_none());

        let pit = make_named_pit(&[("super", 1, 2, 512, 100)]);
        let plan = build_archive_plan(&pit, &members, false, false).unwrap();
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.super_used_size, Some(4321));
        assert_eq!(
            plan.skipped_metadata,
            vec!["meta-data/super_used_size.txt".to_string()]
        );
    }

    #[test]
    fn metadata_super_used_size_read_is_bounded_and_typed() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(metadata_super_used_size(&prepared_file(&tmp, "boot.img", b"boot"))
            .unwrap()
            .is_none());
        assert_eq!(
            metadata_super_used_size(&prepared_file(
                &tmp,
                "meta-data/super_used_size.txt",
                b" 4096\n"
            ))
            .unwrap(),
            Some(4096)
        );
        assert_eq!(
            metadata_super_used_size(&prepared_file(
                &tmp,
                "meta-data/super_used_size.txt",
                b"0"
            ))
            .unwrap(),
            None
        );
        let big = vec![b'1'; METADATA_MEMBER_MAX_BYTES + 16];
        let err =
            metadata_super_used_size(&prepared_file(&tmp, "meta-data/super_used_size.txt", &big))
                .unwrap_err();
        assert!(err.contains("cannot read"), "{err}");
        assert!(err.contains("exceeds size limit"), "{err}");
        let bad = prepared_file(&tmp, "meta-data/super_used_size.txt", b"not-a-number");
        let err = metadata_super_used_size(&bad).unwrap_err();
        assert!(err.contains("super_used_size.txt"), "{err}");
    }

    #[test]
    fn archive_lz4_passthrough_uses_member_offset_and_index() {
        let tmp = tempfile::tempdir().unwrap();
        let data = vec![b'A'; 2_621_440]; // 2.5 MiB
        let frame = lz4_bytes_of(&data, lz4_flex::frame::BlockSize::Max1MB, true);
        let pad = vec![b'P'; 4096];
        let tar_bytes = multi_tar(&[("header.bin", &pad), ("boot.img.lz4", &frame)]);
        let path = tmp.path().join("fw.tar");
        std::fs::write(&path, &tar_bytes).unwrap();
        let archive = path.to_string_lossy().to_string();
        let workdir = tmp.path().join("unused-stage");
        let members = crate::fwtar::prepare_archive_members(&archive, &workdir).unwrap();
        assert!(!workdir.exists());
        let boot = members.iter().find(|m| m.name == "boot.img.lz4").unwrap();
        let base = match &boot.storage {
            crate::fwtar::MemberStorage::ArchiveRange {
                archive: a,
                offset,
            } => {
                assert_eq!(a, &archive);
                *offset
            }
            other => panic!("unexpected storage {other:?}"),
        };
        assert!(
            base >= pad.len() as u64,
            "frame must start after the preceding member"
        );
        let index = match &boot.encoding {
            crate::fwtar::MemberEncoding::Lz4Indexed { index } => index.clone(),
            other => panic!("unexpected encoding {other:?}"),
        };
        assert_eq!(index.content_size, data.len() as u64);

        // The frame-relative block offset plus the archive base offset must
        // address the block's real size field on disk.
        let raw = std::fs::read(&path).unwrap();
        let block0 = &index.blocks[0];
        let at = (base + block0.offset) as usize;
        let field = u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        assert_eq!(field & 0x7FFF_FFFF, block0.stored_len);

        let caps = caps_for(true, false);
        let (selected, selected_base, selected_index) =
            select_archive_lz4_passthrough(&caps, boot, boot.prepared_size).unwrap();
        assert_eq!(selected, path);
        assert_eq!(selected_base, base);
        assert_eq!(selected_index.content_size, data.len() as u64);

        // Same gating conditions as the standalone selector.
        assert!(select_archive_lz4_passthrough(
            &caps_for(false, false),
            boot,
            boot.prepared_size
        )
        .is_none());
        assert!(select_archive_lz4_passthrough(
            &caps_for(true, true),
            boot,
            boot.prepared_size
        )
        .is_none());
        assert!(select_archive_lz4_passthrough(
            &caps,
            boot,
            boot.prepared_size + 1
        )
        .is_none());

        // 64 KiB blocks are indexed but fail the 1 MiB bootloader constraint.
        let small_data = vec![b'B'; 65536];
        let small_frame =
            lz4_bytes_of(&small_data, lz4_flex::frame::BlockSize::Max64KB, true);
        let small_tar = multi_tar(&[("boot.img.lz4", &small_frame)]);
        let small_path = tmp.path().join("small.tar");
        std::fs::write(&small_path, &small_tar).unwrap();
        let small_members = crate::fwtar::prepare_archive_members(
            &small_path.to_string_lossy(),
            &workdir,
        )
        .unwrap();
        let small = &small_members[0];
        assert!(matches!(
            small.encoding,
            crate::fwtar::MemberEncoding::Lz4Indexed { .. }
        ));
        assert!(select_archive_lz4_passthrough(&caps, small, small.prepared_size).is_none());

        // Staged-fallback member (non-seekable input) still passes through
        // through its extracted `lz4_source` file with base offset 0.
        let lz4_path = tmp.path().join("boot_fallback.img.lz4");
        std::fs::write(&lz4_path, &frame).unwrap();
        let fallback = crate::fwtar::PreparedArchiveMember {
            name: "boot.img.lz4".to_string(),
            stored_size: frame.len() as u64,
            prepared_size: data.len() as u64,
            encoding: crate::fwtar::MemberEncoding::Raw,
            lz4_source: true,
            sparse: None,
            super_used_size: None,
            storage: crate::fwtar::MemberStorage::StagedFile {
                prepared: tmp.path().join("boot_fallback.img"),
                lz4_source: Some(lz4_path.clone()),
            },
        };
        let (source, fallback_base, fallback_index) =
            select_archive_lz4_passthrough(&caps, &fallback, data.len() as u64).unwrap();
        assert_eq!(source, lz4_path);
        assert_eq!(fallback_base, 0);
        assert_eq!(fallback_index.content_size, data.len() as u64);
    }

    // --- P1 compressed transfer capability/selection ---

    fn caps_for(compressed: bool, legacy: bool) -> SessionCaps {
        SessionCaps {
            packet_size: if legacy { 131072 } else { 1048576 },
            legacy,
            compressed,
            version: 4,
        }
    }

    fn lz4_bytes_of(
        data: &[u8],
        block_size: lz4_flex::frame::BlockSize,
        with_content_size: bool,
    ) -> Vec<u8> {
        use lz4_flex::frame::{BlockMode, FrameEncoder, FrameInfo};
        use std::io::Write;
        let mut info = FrameInfo::default();
        info.content_size = with_content_size.then_some(data.len() as u64);
        info.block_size = block_size;
        info.block_mode = BlockMode::Independent;
        info.block_checksums = false;
        info.content_checksum = false;
        let mut enc = FrameEncoder::with_frame_info(info, Vec::new());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn lz4_passthrough_selected_only_when_device_and_frame_qualify() {
        let tmp = tempfile::tempdir().unwrap();
        let data = vec![b'A'; 2_621_440]; // 2.5 MiB
        let bytes = lz4_bytes_of(
            &data,
            lz4_flex::frame::BlockSize::Max1MB,
            true,
        );
        let path = tmp.path().join("super.img.lz4");
        std::fs::write(&path, &bytes).unwrap();

        let ok_caps = caps_for(true, false);
        let (selected, index) =
            select_lz4_passthrough(&ok_caps, Some(&path), data.len() as u64).unwrap();
        assert_eq!(selected, path);
        assert_eq!(index.content_size, data.len() as u64);

        // Device does not advertise compressed transfer.
        assert!(select_lz4_passthrough(&caps_for(false, false), Some(&path), data.len() as u64)
            .is_none());
        // Legacy framing never uses compressed transfer.
        assert!(select_lz4_passthrough(&caps_for(true, true), Some(&path), data.len() as u64)
            .is_none());
        // No LZ4 source (already uncompressed image).
        assert!(select_lz4_passthrough(&ok_caps, None, data.len() as u64).is_none());
        // Prepared image differs from frame content (e.g. sparse-expanded).
        assert!(select_lz4_passthrough(&ok_caps, Some(&path), data.len() as u64 + 1)
            .is_none());
        // Frame block size is not the 1 MiB bootloader-required size.
        let small = lz4_bytes_of(
            &data[..65536],
            lz4_flex::frame::BlockSize::Max64KB,
            true,
        );
        let small_path = tmp.path().join("small.img.lz4");
        std::fs::write(&small_path, &small).unwrap();
        assert!(select_lz4_passthrough(&ok_caps, Some(&small_path), 65536).is_none());
        // Missing content-size field cannot pass through.
        let no_size = lz4_bytes_of(
            &data,
            lz4_flex::frame::BlockSize::Max1MB,
            false,
        );
        let no_size_path = tmp.path().join("nosize.img.lz4");
        std::fs::write(&no_size_path, &no_size).unwrap();
        assert!(select_lz4_passthrough(&ok_caps, Some(&no_size_path), data.len() as u64)
            .is_none());
    }

    // --- P1 protocol command validation / target resolution ---

    #[test]
    fn sales_code_requires_three_alnum_and_uppercases() {
        assert_eq!(normalize_sales_code("xaa").unwrap(), *b"XAA");
        assert_eq!(normalize_sales_code(" XSG ").unwrap(), *b"XSG");
        assert_eq!(normalize_sales_code("1a2").unwrap(), *b"1A2");
        for bad in ["", "XA", "XAA1", "XA-", "X A"] {
            assert!(normalize_sales_code(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn target_loc_parsing_validates_format() {
        assert_eq!(parse_target_loc("04e8:685d@1:2").unwrap(), (0x04e8, 1, 2));
        assert!(parse_target_loc("04e8:685d").is_err());
        assert!(parse_target_loc("04e8:685d@1").is_err());
        assert!(parse_target_loc("04e8:685d@x:2").is_err());
        assert!(parse_target_loc("04e8:685d@1:y").is_err());
    }

    fn fake_usb_dev(
        bus: u8,
        address: u8,
        port: &str,
        configured: bool,
    ) -> crate::config::DeviceInfo {
        crate::config::DeviceInfo {
            vid: 0x04e8,
            pid: 0x685d,
            bus,
            address,
            product: None,
            manufacturer: None,
            serial: None,
            open_error: None,
            interfaces: if configured {
                vec![crate::config::InterfaceInfo {
                    number: 0,
                    class: 10,
                    subclass: 0,
                    protocol: 0,
                    endpoints: vec![],
                }]
            } else {
                vec![]
            },
            is_samsung: true,
            configs: 1,
            active_config: 1,
            device_class: 0,
            bcd_usb: 0x200,
            bcd_device: 0,
            device_speed: 3,
            port_numbers: port.to_string(),
            max_packet_size0: 64,
            mode: "samsung-odin".to_string(),
        }
    }

    #[test]
    fn locate_device_prefers_port_path_and_configured_entry() {
        let devices = vec![
            fake_usb_dev(1, 5, "1-3", true),
            fake_usb_dev(1, 7, "1-2", false),
            fake_usb_dev(1, 8, "1-2", true),
        ];
        // Captured port path wins even when the original bus:addr now belongs
        // to another device on a different port.
        let found = locate_device(&devices, 0x04e8, 1, 5, Some("1-2")).unwrap();
        assert_eq!(found.address, 8, "prefer configured entry on matching port");
        // With no port path (first open), exact bus:addr is used.
        let found = locate_device(&devices, 0x04e8, 1, 5, None).unwrap();
        assert_eq!(found.address, 5);
        // Fallback to exact match when the port path no longer exists.
        let found = locate_device(&devices, 0x04e8, 1, 5, Some("9-9")).unwrap();
        assert_eq!(found.address, 5);
        assert!(locate_device(&devices, 0x04e8, 1, 99, Some("9-9")).is_none());
    }

    #[test]
    fn protocol_commands_refuse_without_confirmation_before_usb() {
        // A bogus target proves validation runs before any USB access.
        let err = odin_erase_userdata("bogus-target", false, false).unwrap_err();
        assert!(err.to_string().contains("--i-understand"), "{err}");

        let err = odin_set_sales_code("bogus-target", "XAA", false, false).unwrap_err();
        assert!(err.to_string().contains("--i-understand"), "{err}");
    }

    #[test]
    fn protocol_commands_validate_sales_code_before_usb() {
        for bad in ["", "XA", "XAA1", "X-A"] {
            let err = odin_set_sales_code("bogus-target", bad, true, false).unwrap_err();
            assert!(err.to_string().contains("3 ASCII alphanumeric"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn protocol_dry_runs_validate_without_touching_usb() {
        let v: serde_json::Value =
            serde_json::from_str(&odin_erase_userdata("bogus-target", false, true).unwrap()).unwrap();
        assert_eq!(v["dry_run"], true);
        assert_eq!(v["erased"], false);

        let v: serde_json::Value =
            serde_json::from_str(&odin_t_flash("bogus-target", true).unwrap()).unwrap();
        assert_eq!(v["dry_run"], true);
        assert_eq!(v["t_flash"], false);

        let v: serde_json::Value =
            serde_json::from_str(&odin_set_sales_code("bogus-target", "xaa", false, true).unwrap()).unwrap();
        assert_eq!(v["sales_code"], "XAA");
        assert_eq!(v["written"], false);

        let v: serde_json::Value =
            serde_json::from_str(&odin_reboot_download("bogus-target", true).unwrap()).unwrap();
        assert_eq!(v["dry_run"], true);
        assert_eq!(v["reboot_download"], false);

        let err = odin_reboot_download("", false).unwrap_err();
        assert!(err.to_string().contains("explicit target"), "{err}");
    }

    // --- standalone image preflight ---

    fn sparse_raw_image(blk_sz: u32, data: &[u8]) -> Vec<u8> {
        assert!(blk_sz > 0 && data.len() % blk_sz as usize == 0);
        let blocks = (data.len() / blk_sz as usize) as u32;
        let mut d = Vec::new();
        d.extend_from_slice(&0xED26FF3Au32.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&28u16.to_le_bytes());
        d.extend_from_slice(&12u16.to_le_bytes());
        d.extend_from_slice(&blk_sz.to_le_bytes());
        d.extend_from_slice(&blocks.to_le_bytes());
        d.extend_from_slice(&1u32.to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(&0xCAC1u16.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&blocks.to_le_bytes());
        d.extend_from_slice(&(12u32 + data.len() as u32).to_le_bytes());
        d.extend_from_slice(data);
        d
    }

    fn sparse_dont_care_image(blk_sz: u32, blocks: u32) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&0xED26FF3Au32.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&28u16.to_le_bytes());
        d.extend_from_slice(&12u16.to_le_bytes());
        d.extend_from_slice(&blk_sz.to_le_bytes());
        d.extend_from_slice(&blocks.to_le_bytes());
        d.extend_from_slice(&1u32.to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(&0xCAC3u16.to_le_bytes()); // DONT_CARE
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&blocks.to_le_bytes());
        d.extend_from_slice(&12u32.to_le_bytes());
        d
    }

    fn ddp_raw_8192() -> Vec<u8> {
        let mut raw = vec![0u8; 8192];
        raw[0x400..0x404].copy_from_slice(&4096u32.to_le_bytes());
        raw[0x1000..0x1004].copy_from_slice(&0x616C_4467u32.to_le_bytes());
        raw
    }

    #[test]
    fn is_super_pit_entry_matches_name_and_flash_filename_case_insensitively() {
        let pit = make_named_pit(&[("SUPER", 1, 2, 512, 100), ("boot", 1, 2, 512, 100)]);
        let upper = resolve_pit_entry(&pit, "SUPER").unwrap();
        assert!(is_super_pit_entry(&upper));

        let mut lower_name = upper.clone();
        lower_name.name = "super".to_string();
        lower_name.flash_filename = "dynamic.bin".to_string();
        assert!(is_super_pit_entry(&lower_name));

        let mut by_flash = upper.clone();
        by_flash.name = "dynamic".to_string();
        by_flash.flash_filename = "SuPeR.ImG".to_string();
        assert!(is_super_pit_entry(&by_flash));

        let mut lower_flash = upper.clone();
        lower_flash.name = "dynamic".to_string();
        lower_flash.flash_filename = "super.img".to_string();
        assert!(is_super_pit_entry(&lower_flash));

        let boot = resolve_pit_entry(&pit, "boot").unwrap();
        assert!(!is_super_pit_entry(&boot));
    }

    #[test]
    fn standalone_preflight_prepares_raw_and_captures_super_ddp_only() {
        let tmp = tempfile::tempdir().unwrap();
        let pit = make_named_pit(&[("boot", 1, 2, 512, 100), ("super", 1, 2, 512, 1000)]);

        let boot_src = tmp.path().join("boot.img");
        std::fs::write(&boot_src, b"rawboot").unwrap();
        let boot = prepare_standalone_partition(&pit, "boot", boot_src.to_str().unwrap(), 0)
            .unwrap();
        assert_eq!(boot.partition, "boot");
        assert_eq!(boot.image.prepared, boot_src);
        assert!(boot.image.lz4_source.is_none());
        assert_eq!(boot.image.size, 7);
        assert!(boot.super_used_size.is_none());

        // A DDP image targeting a non-super partition must not capture used size.
        let boot_ddp = tmp.path().join("boot_ddp.img");
        std::fs::write(&boot_ddp, ddp_raw_8192()).unwrap();
        let boot_ddp = prepare_standalone_partition(
            &pit,
            "boot",
            boot_ddp.to_str().unwrap(),
            1,
        )
        .unwrap();
        assert_eq!(boot_ddp.image.size, 8192);
        assert!(boot_ddp.super_used_size.is_none());

        let super_src = tmp.path().join("super.img");
        std::fs::write(&super_src, ddp_raw_8192()).unwrap();
        let super_item =
            prepare_standalone_partition(&pit, "super", super_src.to_str().unwrap(), 2)
                .unwrap();
        assert_eq!(super_item.image.prepared, super_src);
        assert_eq!(super_item.image.size, 8192);
        assert_eq!(super_item.super_used_size, Some(4096));
    }

    #[test]
    fn standalone_preflight_lz4_uses_decompressed_size_and_passthrough() {
        let tmp = tempfile::tempdir().unwrap();
        let data = vec![b'A'; 2_621_440]; // 2.5 MiB
        let frame = lz4_bytes_of(&data, lz4_flex::frame::BlockSize::Max1MB, true);
        let src = tmp.path().join("boot.img.lz4");
        std::fs::write(&src, &frame).unwrap();

        let pit = make_named_pit(&[("boot", 1, 2, 512, 5200)]); // ~2.66 MB capacity
        let item =
            prepare_standalone_partition(&pit, "boot", src.to_str().unwrap(), 0).unwrap();
        assert_eq!(item.image.lz4_source.as_deref(), Some(src.as_path()));
        assert_ne!(item.image.prepared, src);
        assert_eq!(item.image.size, data.len() as u64);
        assert_eq!(
            std::fs::metadata(&item.image.prepared).unwrap().len(),
            data.len() as u64
        );
        assert!(select_lz4_passthrough(
            &caps_for(true, false),
            item.image.lz4_source.as_deref(),
            item.image.size,
        )
        .is_some());
        let staged = item.image.prepared.clone();
        drop(item);
        assert!(!staged.exists());
        assert!(src.exists());

        // 64 KiB block frame decompresses but is not eligible for passthrough.
        let small_data = vec![b'B'; 65536];
        let small_frame =
            lz4_bytes_of(&small_data, lz4_flex::frame::BlockSize::Max64KB, true);
        let small_src = tmp.path().join("boot_small.img.lz4");
        std::fs::write(&small_src, &small_frame).unwrap();
        let pit_small = make_named_pit(&[("boot", 1, 2, 512, 200)]);
        let small = prepare_standalone_partition(
            &pit_small,
            "boot",
            small_src.to_str().unwrap(),
            1,
        )
        .unwrap();
        assert_eq!(small.image.lz4_source.as_deref(), Some(small_src.as_path()));
        assert_eq!(small.image.size, 65536);
        assert!(select_lz4_passthrough(
            &caps_for(true, false),
            small.image.lz4_source.as_deref(),
            small.image.size,
        )
        .is_none());

        // Capacity check must see the decompressed size, not the compressed file.
        let cap_data = vec![b'C'; 8192];
        let cap_frame =
            lz4_bytes_of(&cap_data, lz4_flex::frame::BlockSize::Max64KB, true);
        let cap_src = tmp.path().join("boot_capacity.img.lz4");
        std::fs::write(&cap_src, &cap_frame).unwrap();
        assert!(
            std::fs::metadata(&cap_src).unwrap().len() < 4096,
            "compressed frame should be smaller than the tiny partition"
        );
        let pit_tiny = make_named_pit(&[("boot", 1, 2, 512, 8)]); // 4096 bytes
        let err =
            prepare_standalone_partition(&pit_tiny, "boot", cap_src.to_str().unwrap(), 2)
                .unwrap_err();
        assert!(err.contains("capacity"), "{err}");
    }

    #[test]
    fn standalone_preflight_sparse_expands_and_checks_expanded_size() {
        let tmp = tempfile::tempdir().unwrap();
        // Sparse DONT_CARE: 40 bytes on disk, 8192 logical bytes expanded.
        let sparse_src = tmp.path().join("system.img");
        let sparse_bytes = sparse_dont_care_image(4096, 2);
        assert_eq!(sparse_bytes.len(), 40);
        std::fs::write(&sparse_src, &sparse_bytes).unwrap();

        let pit_tiny = make_named_pit(&[("system", 1, 2, 512, 8)]); // 4096 bytes
        let err = prepare_standalone_partition(
            &pit_tiny,
            "system",
            sparse_src.to_str().unwrap(),
            0,
        )
        .unwrap_err();
        assert!(err.contains("capacity"), "{err}");

        let pit_ok = make_named_pit(&[("system", 1, 2, 512, 16)]); // 8192 bytes
        let item =
            prepare_standalone_partition(&pit_ok, "system", sparse_src.to_str().unwrap(), 1)
                .unwrap();
        assert_eq!(item.image.size, 8192);
        assert!(item.image.lz4_source.is_none());
        assert_ne!(item.image.prepared, sparse_src);
        let expanded = std::fs::read(&item.image.prepared).unwrap();
        assert_eq!(expanded.len(), 8192);
        assert_ne!(
            u32::from_le_bytes(expanded[0..4].try_into().unwrap()),
            0xED26FF3A
        );

        // Sparse-wrapped DDP super image reports embedded used size.
        let ddp_sparse = sparse_raw_image(4096, &ddp_raw_8192());
        let super_src = tmp.path().join("super_sparse.img");
        std::fs::write(&super_src, &ddp_sparse).unwrap();
        let pit_super = make_named_pit(&[("super", 1, 2, 512, 100)]);
        let super_item = prepare_standalone_partition(
            &pit_super,
            "super",
            super_src.to_str().unwrap(),
            2,
        )
        .unwrap();
        assert_eq!(super_item.image.size, 8192);
        assert_eq!(super_item.super_used_size, Some(4096));
        let staged = super_item.image.prepared.clone();
        drop(super_item);
        assert!(!staged.exists());
        assert!(super_src.exists());
    }

    // --- P2 transport seam: scripted mock + protocol-ladder tests ---
    //
    // The mock never touches real USB: every wire operation is recorded and
    // every read is popped from a scripted queue (empty queue = transient
    // timeout error, exactly what a silent device produces). Frames are
    // asserted at the known offsets: cmd at [0..4], sub at [4..8], payload
    // at [8..] for odin_command frames; control_frame strides its payload
    // from [4..].

    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::io::Cursor;

    /// Scripted Odin transport: records every bulk write, control transfer,
    /// clear-halt and port reset, and pops read results from caller-fed
    /// queues. recv_raw/read_bulk_ep/control_read default to a transient
    /// timeout error once their queue is empty.
    struct MockTransport {
        /// Every bulk write in order: (fast-channel, frame bytes).
        sent: RefCell<Vec<(bool, Vec<u8>)>>,
        control_writes: RefCell<Vec<(u8, u8, u16, Vec<u8>)>>,
        control_reads: RefCell<Vec<(u8, u8, u16, usize)>>,
        clear_halts: Cell<u32>,
        resets: Cell<u32>,
        /// Scripted results for recv_raw (session/control ladder reads).
        recv_queue: RefCell<VecDeque<OdinResult<Vec<u8>>>>,
        /// Scripted chunks for read_bulk_ep (MTK download-agent raw reads).
        bulk_queue: RefCell<VecDeque<OdinResult<Vec<u8>>>>,
        /// Scripted results for control_read (LOKE control handshake).
        control_queue: RefCell<VecDeque<OdinResult<Vec<u8>>>>,
        /// When set, every send_raw_fast fails (OUT-endpoint stall scenario).
        stall_out: Cell<bool>,
    }

    impl MockTransport {
        fn new() -> Self {
            Self {
                sent: RefCell::new(Vec::new()),
                control_writes: RefCell::new(Vec::new()),
                control_reads: RefCell::new(Vec::new()),
                clear_halts: Cell::new(0),
                resets: Cell::new(0),
                recv_queue: RefCell::new(VecDeque::new()),
                bulk_queue: RefCell::new(VecDeque::new()),
                control_queue: RefCell::new(VecDeque::new()),
                stall_out: Cell::new(false),
            }
        }
        fn push_ok(&self, data: &[u8]) {
            self.recv_queue
                .borrow_mut()
                .push_back(Ok(data.to_vec()));
        }
        /// Queue `n` transient timeout errors (silence).
        fn push_errs(&self, n: usize) {
            for _ in 0..n {
                self.recv_queue
                    .borrow_mut()
                    .push_back(Err(OdinError("bulk read: timed out".into())));
            }
        }
        /// Queue a clean 8-byte ack box for the next control command.
        fn push_ack(&self, rid: u32, ack: u32) {
            self.push_ok(&resp_box(rid, ack));
        }
        fn push_bulk(&self, chunk: &[u8]) {
            self.bulk_queue
                .borrow_mut()
                .push_back(Ok(chunk.to_vec()));
        }
        /// Bulk frames written through send_raw (false) / send_raw_fast
        /// (true), in wire order.
        fn frames(&self) -> Vec<(bool, Vec<u8>)> {
            self.sent.borrow().clone()
        }
        /// Session-channel frames (send_control / odin_command / data chunks).
        fn bulk_frames(&self) -> Vec<Vec<u8>> {
            self.frames()
                .into_iter()
                .filter(|(fast, _)| !*fast)
                .map(|(_, d)| d)
                .collect()
        }
    }

    impl OdinTransport for MockTransport {
        fn send_raw(&self, data: &[u8]) -> OdinResult<()> {
            self.sent.borrow_mut().push((false, data.to_vec()));
            Ok(())
        }
        fn send_raw_fast(&self, data: &[u8]) -> OdinResult<()> {
            self.sent.borrow_mut().push((true, data.to_vec()));
            if self.stall_out.get() {
                return Err(OdinError("bulk write: pipe error".into()));
            }
            Ok(())
        }
        fn recv_raw(&self, _len: usize, _timeout: u64) -> OdinResult<Vec<u8>> {
            self.recv_queue
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(OdinError("bulk read: timed out".into())))
        }
        fn reset_port(&self) -> bool {
            self.resets.set(self.resets.get() + 1);
            true
        }
        fn clear_halt_pair(&self) {
            self.clear_halts.set(self.clear_halts.get() + 1);
        }
        fn control_write(
            &self,
            rt: u8,
            req: u8,
            value: u16,
            data: &[u8],
            _timeout: Duration,
        ) -> OdinResult<()> {
            self.control_writes
                .borrow_mut()
                .push((rt, req, value, data.to_vec()));
            Ok(())
        }
        fn control_read(
            &self,
            rt: u8,
            req: u8,
            value: u16,
            len: usize,
            _timeout: Duration,
        ) -> OdinResult<Vec<u8>> {
            self.control_reads
                .borrow_mut()
                .push((rt, req, value, len));
            self.control_queue
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(OdinError("timed out".into())))
        }
        fn read_bulk_ep(&self, buf: &mut [u8], _timeout: Duration) -> OdinResult<usize> {
            match self.bulk_queue.borrow_mut().pop_front() {
                Some(Ok(chunk)) => {
                    let n = chunk.len().min(buf.len());
                    buf[..n].copy_from_slice(&chunk[..n]);
                    Ok(n)
                }
                Some(Err(e)) => Err(e),
                None => Err(OdinError("bulk read: timed out".into())),
            }
        }
    }

    /// Build a valid 1024-byte Odin request frame (cmd/sub + raw payload),
    /// mirroring odin_command's wire layout.
    fn request_frame(cmd: u32, sub: u32, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![0u8; PACKET_SIZE];
        frame[0..4].copy_from_slice(&cmd.to_le_bytes());
        frame[4..8].copy_from_slice(&sub.to_le_bytes());
        frame[8..8 + payload.len()].copy_from_slice(payload);
        frame
    }

    /// Build an 8-byte Odin response box (type + value).
    fn resp_box(rtype: u32, value: u32) -> Vec<u8> {
        let mut b = Vec::with_capacity(8);
        b.extend_from_slice(&rtype.to_le_bytes());
        b.extend_from_slice(&value.to_le_bytes());
        b
    }

    fn u32_at(frame: &[u8], off: usize) -> u32 {
        u32::from_le_bytes(frame[off..off + 4].try_into().unwrap())
    }

    /// i-th u32 of an odin_command frame's payload (payload starts at [8..]).
    fn payload_u32(frame: &[u8], i: usize) -> u32 {
        u32_at(frame, 8 + i * 4)
    }

    #[test]
    fn handshake_succeeds_on_first_bulk_probe() {
        // Round 0: the pre-ODIN drain sees silence, the probe then reads LOKE.
        let mock = MockTransport::new();
        mock.push_errs(1);
        mock.push_ok(b"LOKE");
        handshake(&mock).unwrap();
        let frames = mock.frames();
        // Exactly one "ODIN" probe on the fast channel; no rescue, no halt
        // clear, no port reset.
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert!(frames[0].0, "ODIN probe must use the fast write path");
        assert_eq!(&frames[0].1[..], b"ODIN");
        assert_eq!(mock.clear_halts.get(), 0);
        assert_eq!(mock.resets.get(), 0);
    }

    #[test]
    fn handshake_rescue_sends_blind_end_session_between_rounds() {
        // Round 0 is silent, then the blind EndSession rescue goes out
        // between rounds and the next probe answers LOKE.
        let mock = MockTransport::new();
        // Round 0: one drain read + two probe reads are silent.
        // Round 1: the rescue-shake and pre-ODIN drains, then LOKE.
        mock.push_errs(5);
        mock.push_ok(b"LOKE");
        handshake(&mock).unwrap();
        let frames = mock.frames();
        // ODIN, ODIN, EndSession rescue frame, ODIN.
        assert_eq!(frames.len(), 4, "{frames:?}");
        assert_eq!(&frames[0].1[..], b"ODIN");
        assert_eq!(&frames[1].1[..], b"ODIN");
        assert!(!frames[2].0, "the rescue must go over the session channel");
        let rescue = &frames[2].1;
        assert_eq!(u32_at(rescue, 0), CTRL_END_SESSION);
        assert_eq!(u32_at(rescue, 4), CLOSE_END_SESSION as u32);
        assert_eq!(&frames[3].1[..], b"ODIN");
    }

    #[test]
    fn handshake_full_escalation_ladder_reports_unplug_guidance() {
        // Every fast write stalls (deaf OUT endpoint): the ladder must stop
        // the bulk probe, clear the halt, attempt the LOKE control
        // handshake, fire the EndSession + reboot-to-download rescue and
        // finally point the user at the replug procedure.
        let mock = MockTransport::new();
        mock.stall_out.set(true);
        let err = handshake(&mock).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Unplug"), "{msg}");
        assert!(msg.contains("Download Mode"), "{msg}");
        // Control-transfer handshake attempted: 0x40/0x01 wValue 0x0200 "ODIN".
        let cw = mock.control_writes.borrow();
        assert!(
            cw.iter()
                .any(|(rt, req, val, data)| *rt == 0x40 && *req == 0x01 && *val == 0x0200 && data == b"ODIN"),
            "control handshake attempt missing: {cw:?}"
        );
        drop(cw);
        assert!(mock.control_reads.borrow().iter().any(|_| true));
        // The endpoint halt was cleared before escalating.
        assert!(mock.clear_halts.get() >= 1);
        // Blind EndSession (0x67/0x00) and reboot-to-download (0x67/0x02)
        // rescue frames went out over the bulk session channel.
        let rescue = mock.bulk_frames();
        assert!(rescue.iter().any(|f| u32_at(f, 0) == CTRL_END_SESSION
            && u32_at(f, 4) == CLOSE_END_SESSION as u32));
        assert!(rescue.iter().any(|f| u32_at(f, 0) == CTRL_END_SESSION
            && u32_at(f, 4) == CLOSE_REBOOT_TO_DOWNLOAD as u32));
    }

    #[test]
    fn begin_session_with_negotiates_packet_size_and_legacy_framing() {
        // v1 ack: legacy 128 KiB framing, negotiated via 0x64/0x05.
        let mock = MockTransport::new();
        mock.push_ack(RESP_SESSION, 0x0001_0000);
        mock.push_ack(RESP_SESSION, 0);
        let caps = begin_session_with(&mock, false).unwrap();
        assert_eq!(caps.packet_size, 131072);
        assert!(caps.legacy);
        assert!(!caps.compressed);
        assert_eq!(caps.version, 1);
        let frames = mock.bulk_frames();
        assert_eq!(
            frames[0],
            request_frame(0x64, 0x00, &0x7FFFFFFFu32.to_le_bytes())
        );
        assert_eq!(
            frames[1],
            request_frame(0x64, 0x05, &131072u32.to_le_bytes())
        );

        // v2 ack: modern 1 MiB framing.
        let mock = MockTransport::new();
        mock.push_ack(RESP_SESSION, 0x0002_0000);
        mock.push_ack(RESP_SESSION, 0);
        let caps = begin_session_with(&mock, false).unwrap();
        assert_eq!(caps.packet_size, 1048576);
        assert!(!caps.legacy);
        assert!(!caps.compressed);
        assert_eq!(caps.version, 2);
        let frames = mock.bulk_frames();
        assert_eq!(
            frames[1],
            request_frame(0x64, 0x05, &1048576u32.to_le_bytes())
        );

        // v4 ack with the compressed advertisement bit (0x8000) set.
        let mock = MockTransport::new();
        mock.push_ack(RESP_SESSION, 0x8004_0000);
        mock.push_ack(RESP_SESSION, 0);
        let caps = begin_session_with(&mock, false).unwrap();
        assert!(caps.compressed);
        assert_eq!(caps.version, 4);
        assert_eq!(caps.packet_size, 1048576);

        // force_legacy pins the 128 KiB path even for a v4 bootloader.
        let mock = MockTransport::new();
        mock.push_ack(RESP_SESSION, 0x8004_0000);
        mock.push_ack(RESP_SESSION, 0);
        let caps = begin_session_with(&mock, true).unwrap();
        assert!(caps.legacy);
        assert_eq!(caps.packet_size, 131072);
        let frames = mock.bulk_frames();
        assert_eq!(
            frames[1],
            request_frame(0x64, 0x05, &131072u32.to_le_bytes())
        );
    }

    #[test]
    fn fail_check_strict_matrix_matches_lenient_and_strict_policies() {
        let mk = |ack: i32| {
            let mut rsp = [0u8; 8];
            rsp[0..4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            rsp[4..8].copy_from_slice(&(ack as u32).to_le_bytes());
            rsp
        };
        // rid=BOOTLOADER_FAIL with progress code -4 (Write): tolerated only
        // in lenient mode.
        assert!(odin_fail_check_strict(&mk(-4), "t", true, false).is_ok());
        assert!(odin_fail_check_strict(&mk(-4), "t", true, true).is_err());
        // Without allow_progress even -4 is fatal.
        assert!(odin_fail_check_strict(&mk(-4), "t", false, false).is_err());
        // -5 (Auth) / -6 (Size) are fatal in every mode.
        assert!(odin_fail_check_strict(&mk(-5), "t", true, false).is_err());
        assert!(odin_fail_check_strict(&mk(-5), "t", true, true).is_err());
        assert!(odin_fail_check_strict(&mk(-6), "t", true, false).is_err());
        assert!(odin_fail_check_strict(&mk(-6), "t", true, true).is_err());
        // ack=-1 with a sane rid is the "bootloader fail in ack" shape.
        let mut ack_fail = [0u8; 8];
        ack_fail[0..4].copy_from_slice(&0x64u32.to_le_bytes());
        ack_fail[4..8].copy_from_slice(&(-1i32 as u32).to_le_bytes());
        assert!(odin_fail_check_strict(&ack_fail, "t", true, false).is_err());
        // Normal ack=0 passes under both policies.
        let ok = [0x64u8, 0, 0, 0, 0, 0, 0, 0];
        assert!(odin_fail_check_strict(&ok, "t", false, false).is_ok());
        assert!(odin_fail_check_strict(&ok, "t", false, true).is_ok());
    }

    #[test]
    fn set_total_bytes_declares_u64_le_in_payload() {
        let mock = MockTransport::new();
        mock.push_ack(RESP_SESSION, 0);
        let total = 0x1122_3344_5566_7788u64;
        set_total_bytes(&mock, total).unwrap();
        let frames = mock.bulk_frames();
        assert_eq!(frames.len(), 1);
        assert_eq!(u32_at(&frames[0], 0), 0x64);
        assert_eq!(u32_at(&frames[0], 4), 0x02);
        assert_eq!(
            u64::from_le_bytes(frames[0][8..16].try_into().unwrap()),
            total
        );
        assert_eq!(frames[0], request_frame(0x64, 0x02, &total.to_le_bytes()));
    }

    #[test]
    fn end_sequence_flash_payload_layout_ap_and_cp() {
        // AP commit (binary_type=0): the full 8-u32 payload with
        // identifier/is_last/efs_clear/boot_update at the documented slots.
        let mock = MockTransport::new();
        mock.push_ack(CTRL_FILE_TRANSFER, 0);
        end_sequence_flash(&mock, 0, 2, 80, 4097, 1, 0, 1).unwrap();
        let frames = mock.bulk_frames();
        assert_eq!(frames.len(), 2, "ZLP + commit frame");
        assert_eq!(frames[0].len(), 0, "empty ZLP transfer before the commit");
        let f = &frames[1];
        assert_eq!(f.len(), PACKET_SIZE);
        assert_eq!(u32_at(f, 0), CTRL_FILE_TRANSFER);
        assert_eq!(u32_at(f, 4), TRANSMIT_END_SEQUENCE_FLASH);
        assert_eq!(payload_u32(f, 0), 0, "AP marker");
        assert_eq!(payload_u32(f, 1), 4097, "real size");
        assert_eq!(payload_u32(f, 2), 0, "binary_type");
        assert_eq!(payload_u32(f, 3), 2, "device_type");
        assert_eq!(payload_u32(f, 4), 80, "identifier");
        assert_eq!(payload_u32(f, 5), 1, "is_last");
        assert_eq!(payload_u32(f, 6), 0, "efs_clear");
        assert_eq!(payload_u32(f, 7), 1, "boot_update");

        // CP commit (binary_type=1): identifier is dropped, a reserved 0 sits
        // at its slot and is_last moves behind it.
        let mock = MockTransport::new();
        mock.push_ack(CTRL_FILE_TRANSFER, 0);
        end_sequence_flash(&mock, 1, 2, 80, 1000, 1, 0, 1).unwrap();
        let frames = mock.bulk_frames();
        let f = &frames[1];
        assert_eq!(payload_u32(f, 0), 1, "CP marker");
        assert_eq!(payload_u32(f, 1), 1000, "real size");
        assert_eq!(payload_u32(f, 2), 1, "binary_type");
        assert_eq!(payload_u32(f, 3), 2, "device_type");
        assert_eq!(payload_u32(f, 4), 0, "reserved slot");
        assert_eq!(payload_u32(f, 5), 1, "is_last");
        assert_eq!(payload_u32(f, 6), 0);
        assert_eq!(payload_u32(f, 7), 0);
    }

    #[test]
    fn flash_reader_partition_geometry_modern_vs_legacy_caps() {
        let image = vec![0xABu8; 4097];
        let entry = resolve_pit_entry(&make_named_pit(&[("boot", 1, 2, 512, 100)]), "boot")
            .unwrap();
        // Queue helper: acks for file-flash, sequence, chunk, commit, the
        // post-commit drain, then ResetFlashCount.
        let queue = |mock: &MockTransport| {
            mock.push_ack(CTRL_FILE_TRANSFER, 0);
            mock.push_ack(CTRL_FILE_TRANSFER, 0);
            mock.push_ack(CTRL_FILE_TRANSFER, 0);
            mock.push_ack(CTRL_FILE_TRANSFER, 0);
            mock.push_errs(1);
            mock.push_ack(RESP_SESSION, 0);
        };

        // Modern caps: one 1 MiB sequence, packet-sized chunk frames, and the
        // large-partition 512-byte padding on the final commit (4097 -> 4608).
        let mock = MockTransport::new();
        queue(&mock);
        let seqs = flash_reader_partition(
            &mock,
            "boot",
            &entry,
            &mut Cursor::new(&image[..]),
            image.len(),
            &caps_for(false, false),
            true,
            true,
            1,
            0,
        )
        .unwrap();
        assert_eq!(seqs, 1);
        let frames = mock.bulk_frames();
        assert_eq!(frames.len(), 6);
        assert_eq!(
            frames[0],
            request_frame(CTRL_FILE_TRANSFER, TRANSMIT_FLASH, &[])
        );
        assert_eq!(payload_u32(&frames[1], 0), 1048576, "aligned sequence size");
        assert_eq!(frames[2].len(), 1048576, "packet-sized chunk frame");
        assert_eq!(
            &frames[2][..image.len()],
            &image[..],
            "image bytes lead the zero-padded packet"
        );
        assert_eq!(frames[3].len(), 0, "ZLP before the commit");
        assert_eq!(u32_at(&frames[4], 4), TRANSMIT_END_SEQUENCE_FLASH);
        assert_eq!(payload_u32(&frames[4], 1), 4608, "512-padded final size");
        assert_eq!(payload_u32(&frames[4], 5), 1, "is_last on the final sequence");
        assert_eq!(u32_at(&frames[5], 4), 0x01, "ResetFlashCount");

        // Legacy caps: same image, 128 KiB geometry.
        let mock = MockTransport::new();
        queue(&mock);
        let seqs = flash_reader_partition(
            &mock,
            "boot",
            &entry,
            &mut Cursor::new(&image[..]),
            image.len(),
            &caps_for(true, true),
            true,
            true,
            1,
            0,
        )
        .unwrap();
        assert_eq!(seqs, 1);
        let frames = mock.bulk_frames();
        assert_eq!(payload_u32(&frames[1], 0), 131072, "aligned sequence size");
        assert_eq!(frames[2].len(), 131072, "packet-sized chunk frame");

        // session_last=false: is_last stays 0 and no padding is applied.
        let mock = MockTransport::new();
        queue(&mock);
        flash_reader_partition(
            &mock,
            "boot",
            &entry,
            &mut Cursor::new(&image[..]),
            image.len(),
            &caps_for(false, false),
            true,
            false,
            1,
            0,
        )
        .unwrap();
        let frames = mock.bulk_frames();
        assert_eq!(
            payload_u32(&frames[4], 5),
            0,
            "is_last only on the session's final partition"
        );
        assert_eq!(
            payload_u32(&frames[4], 1),
            4097,
            "unpadded real size without is_last"
        );
    }

    #[test]
    fn flash_reader_partition_splits_sequences_and_marks_only_the_last() {
        // A synthetic 1 KiB packet size keeps the recorded frames tiny while
        // exercising the 240-packets-per-sequence legacy geometry: one byte
        // past the limit forces a second sequence.
        let caps = SessionCaps {
            packet_size: 1024,
            legacy: true,
            compressed: false,
            version: 1,
        };
        let total = 1024 * 240 + 1;
        let entry = resolve_pit_entry(&make_named_pit(&[("boot", 1, 2, 512, 1000)]), "boot")
            .unwrap();

        let mock = MockTransport::new();
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // RequestFileFlash
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // sequence 0
        for i in 0..240u32 {
            mock.push_ack(CTRL_FILE_TRANSFER, i); // sequence 0 chunk acks
        }
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // sequence 0 commit
        mock.push_errs(1); // post-commit drain
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // sequence 1
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // sequence 1 chunk (index resets)
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // sequence 1 commit
        mock.push_errs(1);
        mock.push_ack(RESP_SESSION, 0); // ResetFlashCount
        // Exactly `total` bytes (a real image ends at EOF; a reader that
        // over-streams is rejected by the streamed-length check).
        let data: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        let seqs = flash_reader_partition(
            &mock,
            "boot",
            &entry,
            &mut Cursor::new(&data[..]),
            total,
            &caps,
            false,
            true,
            1,
            0,
        )
        .unwrap();
        assert_eq!(seqs, 2);

        let frames = mock.bulk_frames();
        // file-flash + 2 sequence requests + 241 packets + 2 ZLPs + 2 commits
        // + reset.
        assert_eq!(frames.len(), 1 + 2 + 241 + 2 + 2 + 1, "{:?}", frames.len());
        assert_eq!(payload_u32(&frames[1], 0), 245760, "sequence 0 aligned size");
        assert_eq!(payload_u32(&frames[244], 0), 1024, "sequence 1 aligned size");
        for f in frames.iter().take(242).skip(2) {
            assert_eq!(f.len(), 1024, "every chunk is a full packet");
        }
        assert_eq!(
            frames[245][0], data[245760],
            "final chunk carries the image's last byte"
        );
        // is_last only on the session-final sequence's commit.
        assert_eq!(payload_u32(&frames[243], 5), 0, "sequence 0 is not last");
        assert_eq!(payload_u32(&frames[247], 5), 1, "sequence 1 is last");
        assert_eq!(payload_u32(&frames[247], 1), 1, "final real size");
    }

    #[test]
    fn send_file_part_ack_ladder() {
        // Correct ack index: chunk written once, Ok.
        let mock = MockTransport::new();
        mock.push_ack(CTRL_FILE_TRANSFER, 0);
        send_file_part(&mock, b"chunk", 0, 5).unwrap();
        assert_eq!(mock.bulk_frames().len(), 1);

        // Wrong index: fails after re-reading acks, never resends the chunk.
        let mock = MockTransport::new();
        mock.push_ack(CTRL_FILE_TRANSFER, 7);
        assert!(send_file_part(&mock, b"chunk", 0, 5).is_err());
        assert_eq!(mock.bulk_frames().len(), 1, "the chunk is never resent");

        // Transient timeout first, then the correct ack: Ok after a re-read.
        let mock = MockTransport::new();
        mock.push_errs(1);
        mock.push_ack(CTRL_FILE_TRANSFER, 0);
        send_file_part(&mock, b"chunk", 0, 5).unwrap();
        assert_eq!(mock.bulk_frames().len(), 1, "timeout retry only re-reads");

        // BOOTLOADER_FAIL ack: immediate error.
        let mock = MockTransport::new();
        mock.push_ack(0xFFFF_FFFF, 0);
        let err = send_file_part(&mock, b"chunk", 0, 5).unwrap_err();
        assert!(err.to_string().contains("bootloader fail"), "{err}");
        assert_eq!(mock.bulk_frames().len(), 1);
    }

    #[test]
    fn dump_pit_sized_path_reads_blocks_and_truncates() {
        let pit = make_pit(2); // 28 + 2*132 = 292 bytes
        let mut block = vec![0u8; RECV_PART_SIZE];
        block[..pit.len()].copy_from_slice(&pit);

        let mock = MockTransport::new();
        mock.push_ack(RESP_PIT_FILE, pit.len() as u32); // 0x65/0x01 size
        mock.push_ok(&block); // 0x65/0x02 part 0
        mock.push_ack(RESP_PIT_FILE, 0); // 0x65/0x03 end ack
        let out = dump_pit(&mock).unwrap();
        assert_eq!(out, pit, "returned PIT truncated to 28 + count*132");
        let frames = mock.bulk_frames();
        assert_eq!(u32_at(&frames[0], 0), CTRL_PIT_FILE);
        assert_eq!(u32_at(&frames[0], 4), PIT_REQUEST_DUMP as u32);
        assert_eq!(u32_at(&frames[1], 4), PIT_REQUEST_PART as u32);
        assert_eq!(u32_at(&frames[1], 8), 0, "part index 0");
        assert_eq!(u32_at(&frames[2], 4), PIT_REQUEST_END as u32);
    }

    #[test]
    fn dump_pit_streams_when_size_ack_is_implausible() {
        let pit = make_pit(2);
        let mut block = vec![0u8; RECV_PART_SIZE];
        block[..pit.len()].copy_from_slice(&pit);

        // Some firmwares return a raw ack instead of a byte count: the dump
        // must fall back to streaming and stop once magic + entry count are
        // satisfied.
        let mock = MockTransport::new();
        mock.push_ack(RESP_PIT_FILE, 0xFFFF_FFFF);
        mock.push_ok(&block);
        mock.push_ack(RESP_PIT_FILE, 0);
        let out = dump_pit(&mock).unwrap();
        assert_eq!(out, pit);
        let frames = mock.bulk_frames();
        assert_eq!(u32_at(&frames[1], 4), PIT_REQUEST_PART as u32);
    }

    #[test]
    fn send_pit_pads_to_4096_and_completes() {
        let pit = make_pit(2);
        let mock = MockTransport::new();
        mock.push_ack(RESP_PIT_FILE, 0); // PIT_SET
        mock.push_ack(RESP_PIT_FILE, 0); // PIT_START
        mock.push_ack(RESP_PIT_FILE, 0); // bulk data ack
        mock.push_ack(RESP_PIT_FILE, 0); // PIT_COMPLETE
        send_pit(&mock, &pit, 15).unwrap();
        let frames = mock.bulk_frames();
        assert_eq!(frames.len(), 4);
        assert_eq!(u32_at(&frames[0], 0), 0x65);
        assert_eq!(u32_at(&frames[0], 4), 0x00, "PIT_SET");
        assert_eq!(u32_at(&frames[1], 4), 0x02, "PIT_START");
        assert_eq!(u32_at(&frames[1], 8), 4096, "4096-padded length");
        assert_eq!(frames[2].len(), 4096, "padded bulk data frame");
        assert_eq!(&frames[2][..pit.len()], &pit[..]);
        assert_eq!(u32_at(&frames[3], 4), 0x03, "PIT_COMPLETE");
    }

    #[test]
    fn compressed_flash_frames_and_lz4_slice_commits() {
        // 0x66/0x05 begin + 0x66/0x06 slice announce (stored + decompressed).
        let mock = MockTransport::new();
        mock.push_ack(CTRL_FILE_TRANSFER, 0);
        request_file_flash_compressed(&mock).unwrap();
        mock.push_ack(CTRL_FILE_TRANSFER, 0);
        request_sequence_flash_compressed(&mock, 1234, 5678).unwrap();
        let frames = mock.bulk_frames();
        assert_eq!(
            frames[0],
            request_frame(CTRL_FILE_TRANSFER, TRANSMIT_FLASH_COMPRESSED, &[])
        );
        let mut payload = Vec::new();
        payload.extend_from_slice(&1234u32.to_le_bytes());
        payload.extend_from_slice(&5678u32.to_le_bytes());
        assert_eq!(
            frames[1],
            request_frame(CTRL_FILE_TRANSFER, TRANSMIT_SEQUENCE_COMPRESSED, &payload)
        );

        // Full LZ4 slice ladder over a tiny real frame read from a padded
        // source at base_offset 64 (the archive-range case).
        let tmp = tempfile::tempdir().unwrap();
        let data = vec![b'A'; 1000];
        let frame = lz4_bytes_of(&data, lz4_flex::frame::BlockSize::Max1MB, true);
        let pure = tmp.path().join("boot.img.lz4");
        std::fs::write(&pure, &frame).unwrap();
        let index = crate::fwtar::lz4_frame_index(&pure).unwrap();
        let slices = crate::fwtar::lz4_passthrough_slices(&index, MAX_LZ4_SLICE_DECOMPRESSED);
        assert_eq!(slices.len(), 1);

        let pad = vec![b'P'; 64];
        let mut padded = pad.clone();
        padded.extend_from_slice(&frame);
        let src = tmp.path().join("range.bin");
        std::fs::write(&src, &padded).unwrap();

        let entry = resolve_pit_entry(&make_named_pit(&[("boot", 1, 2, 512, 100)]), "boot")
            .unwrap();
        let caps = SessionCaps {
            packet_size: 512,
            legacy: true,
            compressed: true,
            version: 4,
        };

        let mock = MockTransport::new();
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // RequestFileFlashCompressed
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // RequestSequenceFlashCompressed
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // chunk ack
        mock.push_ack(CTRL_FILE_TRANSFER, 0); // EndSequenceCompressed commit
        mock.push_errs(1); // post-commit drain
        mock.push_ack(RESP_SESSION, 0); // ResetFlashCount
        let committed = flash_lz4_partition(
            &mock,
            "boot",
            &entry,
            &src,
            &index,
            pad.len() as u64,
            &caps,
            true,
            true,
            1,
            0,
        )
        .unwrap();
        assert_eq!(committed, 1);

        let frames = mock.bulk_frames();
        assert_eq!(u32_at(&frames[0], 4), TRANSMIT_FLASH_COMPRESSED);
        assert_eq!(u32_at(&frames[1], 4), TRANSMIT_SEQUENCE_COMPRESSED);
        // The slice announce carries stored (incl. the block's size field)
        // and decompressed byte counts.
        assert_eq!(payload_u32(&frames[1], 0), slices[0].stored_len as u32);
        assert_eq!(payload_u32(&frames[1], 1), slices[0].decompressed_len as u32);
        // Chunk frame: the slice payload copied from base_offset + slice
        // offset, zero-padded to the packet size.
        assert_eq!(frames[2].len(), 512, "packet-padded chunk");
        let at = (pad.len() as u64 + slices[0].offset) as usize;
        let stored = slices[0].stored_len as usize;
        assert_eq!(
            &frames[2][..stored],
            &padded[at..at + stored],
            "slice bytes must come from base_offset, not file start"
        );
        assert_eq!(frames[3].len(), 0, "ZLP before the commit");
        let commit = &frames[4];
        assert_eq!(u32_at(commit, 4), TRANSMIT_END_SEQUENCE_COMPRESSED);
        assert_eq!(payload_u32(commit, 0), 0, "AP marker");
        // large=true: the 1000-byte decompressed slice commits 512-padded.
        assert_eq!(payload_u32(commit, 1), 1024, "padded decompressed size");
        assert_eq!(payload_u32(commit, 2), 0, "binary_type");
        assert_eq!(payload_u32(commit, 3), 2, "device_type");
        assert_eq!(payload_u32(commit, 4), 1, "identifier");
        assert_eq!(payload_u32(commit, 5), 1, "is_last on the session's last slice");
        assert_eq!(payload_u32(commit, 6), 0, "efs_clear");
        assert_eq!(payload_u32(commit, 7), 1, "boot_update");
        assert_eq!(u32_at(&frames[5], 4), 0x01, "ResetFlashCount");
    }

    #[test]
    fn mtk_download_agent_pit_stream_and_json_shape() {
        let pit = make_pit(20); // 28 + 20*132 = 2668 bytes
        // Stream in 512-byte chunks; the last chunk carries 404 bytes of
        // trailing garbage past the PIT end to exercise the truncation.
        let mut stream = pit.clone();
        stream.extend_from_slice(&[0xEEu8; 404]);
        assert_eq!(stream.len(), 3072);
        let mock = MockTransport::new();
        for chunk in stream.chunks(512) {
            mock.push_bulk(chunk);
        }
        let (count, out) = odin_pit_mtk_dump(&mock).unwrap();
        assert_eq!(count, 20);
        assert_eq!(out, pit, "PIT truncated to header + count*entry");
        // The "ODIN" probe went out on the session channel first.
        assert_eq!(&mock.bulk_frames()[0][..], b"ODIN");

        // JSON shape without a file: size / entries / hex.
        let json: serde_json::Value =
            serde_json::from_str(&odin_pit_mtk_output(&out, count, None).unwrap()).unwrap();
        assert_eq!(json["size"], out.len());
        assert_eq!(json["entries"], 20);
        let hex = json["hex"].as_str().unwrap();
        assert_eq!(hex.len(), out.len() * 2);
        assert!(
            hex.starts_with("76983412"),
            "PIT magic must lead the hex dump: {hex}"
        );

        // File variant keeps the path in the payload and writes the bytes.
        let tmp = tempfile::tempdir().unwrap();
        let out_path = tmp.path().join("mtk.pit");
        let json: serde_json::Value = serde_json::from_str(
            &odin_pit_mtk_output(&out, count, Some(out_path.to_str().unwrap())).unwrap(),
        )
        .unwrap();
        assert_eq!(json["file"], out_path.to_str().unwrap());
        assert_eq!(json["entries"], 20);
        assert_eq!(std::fs::read(&out_path).unwrap(), pit);
    }

    #[test]
    fn session_command_frames_encode_payloads() {
        // nand_erase (0x64/0x07): sectors echoed from the ack value.
        let mock = MockTransport::new();
        mock.push_ack(RESP_SESSION, 777);
        assert_eq!(nand_erase(&mock).unwrap(), 777);
        assert_eq!(u32_at(&mock.bulk_frames()[0], 4), SESSION_NAND_ERASE as u32);

        // enable_t_flash (0x64/0x08).
        let mock = MockTransport::new();
        mock.push_ack(RESP_SESSION, 0);
        enable_t_flash(&mock).unwrap();
        assert_eq!(u32_at(&mock.bulk_frames()[0], 4), SESSION_T_FLASH as u32);

        // set_sales_code (0x64/0x09): three uppercased characters as u32s.
        let mock = MockTransport::new();
        mock.push_ack(RESP_SESSION, 0);
        set_sales_code(&mock, "xsg").unwrap();
        let f = &mock.bulk_frames()[0];
        assert_eq!(u32_at(f, 4), SESSION_SALES_CODE as u32);
        assert_eq!(u32_at(f, 8), u32::from(b'X'));
        assert_eq!(u32_at(f, 12), u32::from(b'S'));
        assert_eq!(u32_at(f, 16), u32::from(b'G'));

        // reboot_to_download (0x67/0x02).
        let mock = MockTransport::new();
        mock.push_ack(CTRL_END_SESSION, 0);
        reboot_to_download(&mock).unwrap();
        let f = &mock.bulk_frames()[0];
        assert_eq!(u32_at(f, 0), CTRL_END_SESSION);
        assert_eq!(u32_at(f, 4), CLOSE_REBOOT_TO_DOWNLOAD as u32);

        // check_super_size (0x6a/0x00) with the u32 payload.
        let mock = MockTransport::new();
        mock.push_ack(CTRL_DDP, 0);
        check_super_size(&mock, 0x1234).unwrap();
        let f = &mock.bulk_frames()[0];
        assert_eq!(u32_at(f, 0), CTRL_DDP);
        assert_eq!(u32_at(f, 4), DDP_CHECK_SUPER_SIZE as u32);
        assert_eq!(payload_u32(f, 0), 0x1234);
    }

    #[test]
    fn samsung_odin_pid_table_is_download_mode_only() {
        // The documented Samsung download-mode PID set; the normal-boot PIDs
        // (MTP 0x6860 / 0x685c interfaces) must never leak into the Odin
        // engine's device filter.
        assert_eq!(
            crate::usb::SAMSUNG_ODIN_PIDS,
            &[0x6601u16, 0x685d, 0x68c3, 0x68ef, 0x4eee, 0x4eef][..]
        );
        assert!(!crate::usb::SAMSUNG_ODIN_PIDS.contains(&0x6860));
        assert!(!crate::usb::SAMSUNG_ODIN_PIDS.contains(&0x685c));
    }

    #[test]
    fn dump_device_info_block_protocol() {
        let block0 = vec![0x41u8; RECV_PART_SIZE];
        let block1 = vec![0x42u8; 88];
        let mock = MockTransport::new();
        mock.push_ok(&resp_box(CTRL_DEVINFO, (block0.len() + block1.len()) as u32));
        mock.push_ok(&block0);
        mock.push_ok(&block1);
        let data = dump_device_info(&mock).unwrap();
        let mut want = block0.clone();
        want.extend_from_slice(&block1);
        assert_eq!(data, want, "blocks concatenated and truncated to size");
        let frames = mock.bulk_frames();
        assert_eq!(frames.len(), 4);
        assert_eq!(u32_at(&frames[0], 0), CTRL_DEVINFO);
        assert_eq!(u32_at(&frames[0], 4), 0, "size query subcommand");
        assert_eq!(u32_at(&frames[1], 4), 1, "block request subcommand");
        assert_eq!(u32_at(&frames[1], 8), 0, "block index 0");
        assert_eq!(u32_at(&frames[2], 8), 1, "block index 1");
        assert_eq!(u32_at(&frames[3], 4), 2, "end subcommand");
    }
}
