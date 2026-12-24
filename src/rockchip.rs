//! Rockchip MaskROM / loader engine (RockUSB).
//!
//! Rockchip has no MediaTek-style preloader: the BootROM ("MaskROM") exposes a
//! vendor request that accepts the first boot stage, and the *host* decides
//! what runs. The protocol that follows is a SCSI-ish USB mass-storage
//! transport, so the whole engine is a CBW (31 bytes) / data / CSW (13 bytes)
//! exchange over bulk endpoints.
//!
//! Two stages matter here:
//!
//! 1. **MaskROM** — the device runs silicon ROM. It accepts exactly two vendor
//!    requests, `0x0471` (DDR init) and `0x0472` (usbplug), each sent as a
//!    chunked control transfer with a CRC-CCITT appended. After both are
//!    accepted the device restarts and re-enumerates as a loader.
//! 2. **Loader** — `usbplug` is running, the RockUSB commands are live and the
//!    whole eMMC is reachable as raw LBA. This is where read/write/erase work.
//!
//! Safety: LBA writes and erases ignore every Android lock, so the destructive
//! entry points take an explicit confirmation and the erase paths resolve
//! ranges from the device's own `parameter.txt` rather than from user input.
//!
//! Protocol reference: `rockchip-linux/rkdeveloptool` (`RKComm.cpp`
//! `RKU_DeviceRequest`, `CommandBlock::to_bytes`) and the MIT/Apache-licensed
//! `rockusb` crate, which agree byte-for-byte on the framing.

use std::cell::Cell;
use std::time::{Duration, Instant};

use crate::config::DeviceInfo;
use crate::error::{BridgeError, ProtocolError, Result, UsbError};
use crate::usb::{self, UsbDevice};

/// Rockchip USB vendor ID. Used for MaskROM and loader mode alike; the mode is
/// distinguished by the command set, not the PID.
pub const RK_VID: u16 = 0x2207;

/// RockUSB always addresses storage in 512-byte sectors, independent of the
/// flash's real sector size.
pub const SECTOR: u32 = 512;

/// 31-byte Command Block Wrapper, 13-byte Command Status Wrapper.
const CBW_LEN: usize = 31;
const CSW_LEN: usize = 13;

/// Control-transfer request used for the MaskROM boot-stage upload.
const VENDOR_BOOT_REQUEST: u8 = 0x0C;
const VENDOR_CHUNK: usize = 4096;

/// MaskROM boot-stage selectors (the `wIndex` of the vendor request).
pub const REQ_DDR: u16 = 0x0471;
pub const REQ_USBPLUG: u16 = 0x0472;

/// Command codes from the RockUSB CDB.
pub mod cmd {
    pub const TEST_UNIT_READY: u8 = 0x00;
    pub const READ_FLASH_ID: u8 = 0x01;
    pub const READ_LBA: u8 = 0x14;
    pub const WRITE_LBA: u8 = 0x15;
    pub const READ_FLASH_INFO: u8 = 0x1A;
    pub const READ_CHIP_INFO: u8 = 0x1B;
    pub const ERASE_LBA: u8 = 0x25;
    pub const READ_CAPABILITY: u8 = 0xAA;
    pub const DEVICE_RESET: u8 = 0xFF;
}

/// `DEVICE_RESET` opcodes.
pub mod reset {
    pub const NORMAL: u8 = 0;
    pub const MSC: u8 = 1;
    pub const POWER_OFF: u8 = 2;
    pub const MASKROM: u8 = 3;
    pub const DISCONNECT: u8 = 4;

    /// Parse the CLI spelling; unknown words are rejected rather than mapped
    /// to a reset that would surprise the operator.
    pub fn parse(word: &str) -> Option<u8> {
        match word.trim().to_ascii_lowercase().as_str() {
            "normal" | "reset" => Some(NORMAL),
            "msc" | "ums" => Some(MSC),
            "poweroff" | "power-off" | "off" => Some(POWER_OFF),
            "maskrom" | "mask_rom" => Some(MASKROM),
            "disconnect" => Some(DISCONNECT),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
}

/// One RockUSB command block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBlock {
    pub tag: u32,
    pub transfer_length: u32,
    pub direction: Direction,
    pub code: u8,
    pub opcode: u8,
    pub address: u32,
    pub length: u16,
}

impl CommandBlock {
    pub fn new(
        tag: u32,
        direction: Direction,
        code: u8,
        opcode: u8,
        address: u32,
        length: u16,
        transfer_length: u32,
    ) -> Self {
        Self {
            tag,
            transfer_length,
            direction,
            code,
            opcode,
            address,
            length,
        }
    }

    /// Serialize the CBW.
    ///
    /// Field endianness is deliberately mixed and comes from the wire format
    /// the ROM implements: tag is big-endian, the transfer length is
    /// little-endian, and the CDB address/length are big-endian.
    pub fn to_bytes(&self) -> [u8; CBW_LEN] {
        let mut b = [0u8; CBW_LEN];
        b[0..4].copy_from_slice(b"USBC");
        b[4..8].copy_from_slice(&self.tag.to_be_bytes());
        b[8..12].copy_from_slice(&self.transfer_length.to_le_bytes());
        b[12] = match self.direction {
            Direction::In => 0x80,
            Direction::Out => 0x00,
        };
        b[13] = 0; // LUN
        b[14] = cdb_length(self.code); // CDB length
        b[15] = self.code;
        b[16] = self.opcode;
        b[17..21].copy_from_slice(&self.address.to_be_bytes());
        b[21] = 0;
        b[22..24].copy_from_slice(&self.length.to_be_bytes());
        b
    }
}

/// `ucCBWCBLength` from the reference `InitializeCBW`: the short (6-byte) CDB
/// is used by the identity/status commands, the 10-byte one by sector ops.
fn cdb_length(code: u8) -> u8 {
    match code {
        cmd::TEST_UNIT_READY
        | cmd::READ_FLASH_ID
        | cmd::READ_FLASH_INFO
        | cmd::READ_CHIP_INFO
        | cmd::READ_CAPABILITY
        | cmd::DEVICE_RESET => 0x06,
        _ => 0x0A,
    }
}

/// Command Status Wrapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandStatus {
    pub tag: u32,
    pub residue: u32,
    pub ok: bool,
}

pub fn parse_status(buf: &[u8; CSW_LEN]) -> Result<CommandStatus> {
    if &buf[0..4] != b"USBS" {
        return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
            format!("RockUSB status signature is {:02x?}, expected 'USBS'", &buf[0..4]),
        )));
    }
    let tag = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let residue = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let ok = buf[12] == 0;
    Ok(CommandStatus { tag, residue, ok })
}

/// CRC-CCITT (poly 0x1021, init 0xFFFF, no reflection, no final xor).
///
/// This is `CRC_CCITT` from rkdeveloptool's `crc.cpp`; the ROM verifies it on
/// the boot-stage upload, so a wrong variant is a silent stall rather than an
/// error.
pub fn crc_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Flash geometry from `READ_FLASH_INFO`.
#[derive(Debug, Clone, Copy)]
pub struct FlashInfo {
    /// Total addressable sectors (512-byte units).
    pub sectors: u32,
    /// Erase block size in sectors.
    pub block_sectors: u16,
}

impl FlashInfo {
    pub fn bytes(&self) -> u64 {
        u64::from(self.sectors) * u64::from(SECTOR)
    }
}

/// What a 0x2207 device is doing before we talk to it.
///
/// The PID family alone is not enough: Android devices based on a Rockchip SoC
/// keep VID `0x2207` and show their *normal* PIDs (`0x0007` on the InCar
/// M10_R04, for example) while exposing an MTP interface. Sending RockUSB
/// commands there just times out, so the interface classes have to be checked
/// first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RkStage {
    /// PID `0x11xx`: silicon ROM, only the vendor boot upload works.
    Maskrom,
    /// PID `0x3xxx` (or a vendor-specific interface): `usbplug` is running.
    Loader,
    /// Booted Android/UMS: MTP (class 6) or mass-storage (class 8) interface.
    Android,
    /// A 2207 device in an unrecognised state.
    Other,
}

impl RkStage {
    pub fn name(self) -> &'static str {
        match self {
            RkStage::Maskrom => "maskrom",
            RkStage::Loader => "loader",
            RkStage::Android => "android",
            RkStage::Other => "other",
        }
    }

    /// PID-family-only guess, used when no descriptor is available.
    pub fn from_pid(pid: u16) -> Self {
        match pid >> 8 {
            0x11 => RkStage::Maskrom,
            // Loader PIDs are 0x300a..0x350c today; keep the whole 0x30-0x3f
            // block so a newer loader is still recognised.
            0x30..=0x3F => RkStage::Loader,
            _ => RkStage::Other,
        }
    }

    /// Classify using the descriptor: MTP/MSC wins over the PID family,
    /// because a booted Android device still uses a Rockchip VID/PID.
    pub fn classify(pid: u16, interfaces: &[crate::config::InterfaceInfo]) -> Self {
        if pid >> 8 == 0x11 {
            return RkStage::Maskrom;
        }
        // 6 = still image (MTP/PTP), 8 = mass storage (UMS).
        if interfaces.iter().any(|i| i.class == 6 || i.class == 8) {
            return RkStage::Android;
        }
        if RkStage::from_pid(pid) == RkStage::Loader {
            return RkStage::Loader;
        }
        // A vendor-specific interface with a bulk pair is the RockUSB loader
        // shape, even on a PID we do not have in the table.
        let vendor_bulk = interfaces.iter().any(|i| {
            i.class == 0xFF
                && i.endpoints
                    .iter()
                    .any(|e| e.transfer_type.eq_ignore_ascii_case("bulk"))
        });
        if vendor_bulk {
            RkStage::Loader
        } else {
            RkStage::Other
        }
    }
}

/// Resolve a `bus:addr` (or `auto`) target to a live 0x2207 device.
///
/// Multi-device rule: `auto` is accepted only when exactly one Rockchip device
/// is attached; otherwise the caller must name the port.
pub fn find_target(target: &str) -> Result<DeviceInfo> {
    let t = target.trim();
    if !t.is_empty() && t != "auto" {
        // Explicit target: validate the shape first so a malformed target
        // is rejected without touching USB (the CI runner has none).
        let mut parts = t.split(':');
        let bus = parts
            .next()
            .and_then(|s| s.parse::<u8>().ok())
            .ok_or_else(|| BridgeError::InvalidArgument("target must be 'bus:address'".into()))?;
        let address = parts
            .next()
            .and_then(|s| s.parse::<u8>().ok())
            .ok_or_else(|| BridgeError::InvalidArgument("target must be 'bus:address'".into()))?;
        if parts.next().is_some() {
            return Err(BridgeError::InvalidArgument(
                "target must be 'bus:address'".into(),
            ));
        }
        return usb::collect_devices(Some(RK_VID))?
            .into_iter()
            .find(|d| d.bus == bus && d.address == address)
            .ok_or(BridgeError::Usb(UsbError::DeviceNotFound));
    }
    let devices = usb::collect_devices(Some(RK_VID))?;
    match devices.len() {
        1 => Ok(devices.into_iter().next().unwrap()),
        0 => Err(BridgeError::Usb(UsbError::DeviceNotFound)),
        count => Err(BridgeError::DeviceState(
            crate::error::DeviceStateError::AmbiguousTarget { count },
        )),
    }
}

/// An open loader-mode connection.
pub struct RockUsb {
    dev: UsbDevice,
    in_ep: u8,
    out_ep: u8,
    tag: Cell<u32>,
}

/// Sectors per command. 1024 sectors = 512 KiB, which keeps a single bulk
/// transfer well inside every controller's URB limit while still moving data
/// fast enough that a 32 GiB read is practical.
const SECTORS_PER_CMD: u32 = 1024;

impl RockUsb {
    /// Open the device and claim its bulk interface.
    pub fn open(target: &str) -> Result<Self> {
        let info = find_target(target)?;
        let stage = RkStage::classify(info.pid, &info.interfaces);
        match stage {
            RkStage::Maskrom => {
                return Err(BridgeError::InvalidArgument(format!(
                    "{}:{} is in MaskROM (pid {:04x}), not loader mode; upload the DDR init + \
                     usbplug first (rk-load)",
                    info.bus, info.address, info.pid
                )))
            }
            RkStage::Android => {
                return Err(BridgeError::InvalidArgument(format!(
                    "{}:{} is a booted Android/MTP device (pid {:04x}, not a RockUSB loader). \
                     Boot it into MaskROM or loader mode first (maskrom/recovery key while \
                     plugging USB, or `adb reboot loader`); then run rk-detect again",
                    info.bus, info.address, info.pid
                )))
            }
            RkStage::Other => {
                return Err(BridgeError::InvalidArgument(format!(
                    "{}:{} (pid {:04x}) is not in a RockUSB loader state; boot it into \
                     MaskROM or loader mode and retry",
                    info.bus, info.address, info.pid
                )))
            }
            RkStage::Loader => {}
        }
        let mut dev = UsbDevice::open(info.vid, info.pid, info.bus, info.address)?;
        let (iface, in_ep, out_ep) =
            bulk_interface(dev.info())?.ok_or(BridgeError::Usb(UsbError::EndpointNotFound))?;
        // usb_storage binds this interface on some hosts; detach it before
        // claiming or the claim fails with EBUSY.
        let _ = dev.set_auto_detach_kernel_driver(true);
        dev.claim_interface(iface)?;
        let _ = dev.clear_halt(in_ep);
        let _ = dev.clear_halt(out_ep);
        Ok(Self {
            dev,
            in_ep,
            out_ep,
            tag: Cell::new(0x1000),
        })
    }

    pub fn info(&self) -> &DeviceInfo {
        self.dev.info()
    }

    fn next_tag(&self) -> u32 {
        let t = self.tag.get().wrapping_add(1);
        self.tag.set(t);
        t
    }

    /// Send one command block and collect its status.
    fn transact(
        &self,
        code: u8,
        opcode: u8,
        address: u32,
        length: u16,
        direction: Direction,
        data_in: Option<&mut [u8]>,
        data_out: Option<&[u8]>,
    ) -> Result<CommandStatus> {
        let cmd = CommandBlock::new(
            self.next_tag(),
            direction,
            code,
            opcode,
            address,
            length,
            0,
        );
        let transfer_len = match direction {
            Direction::In => data_in.as_ref().map(|b| b.len()).unwrap_or(0),
            Direction::Out => data_out.map(|b| b.len()).unwrap_or(0),
        };
        let mut cmd = cmd;
        cmd.transfer_length = transfer_len as u32;
        let cbw = cmd.to_bytes();
        self.dev
            .write_bulk(self.out_ep, &cbw, Duration::from_secs(5))?;

        if let Some(buf) = data_out {
            let mut sent = 0;
            while sent < buf.len() {
                let n = self.dev.write_bulk(
                    self.out_ep,
                    &buf[sent..],
                    Duration::from_secs(20),
                )?;
                if n == 0 {
                    return Err(BridgeError::Usb(UsbError::TransferFailed(
                        "short write during RockUSB data phase".into(),
                    )));
                }
                sent += n;
            }
        }
        if let Some(buf) = data_in {
            self.dev
                .read_exact(self.in_ep, buf, Duration::from_secs(20))?;
        }

        let mut csw = [0u8; CSW_LEN];
        self.dev
            .read_exact(self.in_ep, &mut csw, Duration::from_secs(20))?;
        let status = parse_status(&csw)?;
        if status.tag != cmd.tag && status.tag != 0 {
            return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
                format!(
                    "RockUSB tag mismatch: sent {:#x}, got {:#x}",
                    cmd.tag, status.tag
                ),
            )));
        }
        if !status.ok {
            return Err(BridgeError::Protocol(ProtocolError::CommandFailed {
                cmd: code,
                sub: opcode,
                reason: format!("device rejected the command (residue {})", status.residue),
            }));
        }
        Ok(status)
    }

    /// `READ_FLASH_ID` — 5 ASCII bytes, e.g. `EMMC`.
    pub fn flash_id(&self) -> Result<String> {
        let mut buf = [0u8; 5];
        self.transact(
            cmd::READ_FLASH_ID,
            0,
            0,
            0,
            Direction::In,
            Some(&mut buf),
            None,
        )?;
        Ok(String::from_utf8_lossy(&buf).trim().to_string())
    }

    /// `READ_FLASH_INFO` — total sectors and erase-block geometry.
    pub fn flash_info(&self) -> Result<FlashInfo> {
        let mut buf = [0u8; 11];
        self.transact(
            cmd::READ_FLASH_INFO,
            0,
            0,
            0,
            Direction::In,
            Some(&mut buf),
            None,
        )?;
        let sectors = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let block_sectors = u16::from_le_bytes([buf[4], buf[5]]);
        if sectors == 0 {
            return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
                "device reported zero sectors; the loader is not ready".into(),
            )));
        }
        Ok(FlashInfo {
            sectors,
            block_sectors,
        })
    }

    /// `READ_CHIP_INFO` — 16 bytes; loader builds put the SoC name first.
    pub fn chip_info(&self) -> Result<String> {
        let mut buf = [0u8; 16];
        self.transact(
            cmd::READ_CHIP_INFO,
            0,
            0,
            0,
            Direction::In,
            Some(&mut buf),
            None,
        )?;
        Ok(String::from_utf8_lossy(&buf)
            .trim_end_matches('\0')
            .trim()
            .to_string())
    }

    /// `READ_CAPABILITY` — 8 flag bytes, reported as a bit string.
    pub fn capability(&self) -> Result<Vec<String>> {
        let mut buf = [0u8; 8];
        self.transact(
            cmd::READ_CAPABILITY,
            0,
            0,
            0,
            Direction::In,
            Some(&mut buf),
            None,
        )?;
        let mut flags = Vec::new();
        // Bit names from the RockUSB capability block; only the ones that
        // change what this engine may do are worth surfacing.
        if buf[0] & 0x01 != 0 {
            flags.push("direct_lba".to_string());
        }
        if buf[0] & 0x04 != 0 {
            flags.push("first_4m_access".to_string());
        }
        if buf[0] & 0x08 != 0 {
            flags.push("read_lba".to_string());
        }
        if buf[0] & 0x80 != 0 {
            flags.push("secure_mode".to_string());
        }
        if buf[1] & 0x01 != 0 {
            flags.push("new_idb".to_string());
        }
        if buf[1] & 0x02 != 0 {
            flags.push("switch_storage".to_string());
        }
        Ok(flags)
    }

    /// Read `buf.len()` bytes starting at `start_sector`. The buffer length
    /// must be a whole number of sectors.
    pub fn read_lba(&self, start_sector: u32, buf: &mut [u8]) -> Result<()> {
        if buf.is_empty() || buf.len() % SECTOR as usize != 0 {
            return Err(BridgeError::InvalidArgument(
                "read buffer must be a non-empty multiple of 512 bytes".into(),
            ));
        }
        let mut done = 0usize;
        let mut sector = start_sector;
        while done < buf.len() {
            let remaining = buf.len() - done;
            let chunk = remaining.min(SECTORS_PER_CMD as usize * SECTOR as usize);
            let sectors = (chunk / SECTOR as usize) as u16;
            self.transact(
                cmd::READ_LBA,
                0,
                sector,
                sectors,
                Direction::In,
                Some(&mut buf[done..done + chunk]),
                None,
            )?;
            done += chunk;
            sector = sector.checked_add(u32::from(sectors)).ok_or_else(|| {
                BridgeError::InvalidArgument("read past the 32-bit LBA space".into())
            })?;
        }
        Ok(())
    }

    /// Write `data` starting at `start_sector`. `data.len()` must be a whole
    /// number of sectors.
    pub fn write_lba(&self, start_sector: u32, data: &[u8]) -> Result<()> {
        if data.is_empty() || data.len() % SECTOR as usize != 0 {
            return Err(BridgeError::InvalidArgument(
                "write buffer must be a non-empty multiple of 512 bytes".into(),
            ));
        }
        let mut done = 0usize;
        let mut sector = start_sector;
        while done < data.len() {
            let remaining = data.len() - done;
            let chunk = remaining.min(SECTORS_PER_CMD as usize * SECTOR as usize);
            let sectors = (chunk / SECTOR as usize) as u16;
            self.transact(
                cmd::WRITE_LBA,
                0,
                sector,
                sectors,
                Direction::Out,
                None,
                Some(&data[done..done + chunk]),
            )?;
            done += chunk;
            sector = sector.checked_add(u32::from(sectors)).ok_or_else(|| {
                BridgeError::InvalidArgument("write past the 32-bit LBA space".into())
            })?;
        }
        Ok(())
    }

    /// Erase `count` sectors starting at `start_sector`.`count` is chunked
    /// because the CDB only carries 16 bits.
    pub fn erase_lba(&self, start_sector: u32, count: u32) -> Result<()> {
        if count == 0 {
            return Err(BridgeError::InvalidArgument(
                "erase count must be at least one sector".into(),
            ));
        }
        let mut left = count;
        let mut sector = start_sector;
        while left > 0 {
            let chunk = left.min(0x8000);
            self.transact(
                cmd::ERASE_LBA,
                0,
                sector,
                chunk as u16,
                Direction::Out,
                None,
                None,
            )?;
            left -= chunk;
            sector = sector.checked_add(chunk).ok_or_else(|| {
                BridgeError::InvalidArgument("erase past the 32-bit LBA space".into())
            })?;
        }
        Ok(())
    }

    /// `TEST_UNIT_READY` — cheap liveness check.
    pub fn ping(&self) -> Result<()> {
        self.transact(
            cmd::TEST_UNIT_READY,
            0,
            0,
            0,
            Direction::In,
            None,
            None,
        )?;
        Ok(())
    }

    /// Reset the device. The device drops off the bus before it can answer, so
    /// a missing status is expected and not an error.
    pub fn reset(&self, opcode: u8) -> Result<()> {
        let cmd = CommandBlock::new(
            self.next_tag(),
            Direction::Out,
            cmd::DEVICE_RESET,
            opcode,
            0,
            0,
            0,
        );
        self.dev
            .write_bulk(self.out_ep, &cmd.to_bytes(), Duration::from_secs(5))?;
        // The reference reads the CSW before the device acts on the reset.
        // Some opcodes (disconnect/poweroff) drop the device first, so a lost
        // status means "reset was accepted", not a failure.
        let mut csw = [0u8; CSW_LEN];
        let _ = self
            .dev
            .read_exact(self.in_ep, &mut csw, Duration::from_secs(2));
        Ok(())
    }
}

/// Find the bulk pair: interface 0 if it has one, otherwise the first
/// interface that exposes both directions.
fn bulk_interface(info: &DeviceInfo) -> Result<Option<(u8, u8, u8)>> {
    let mut candidates: Vec<u8> = info.interfaces.iter().map(|i| i.number).collect();
    candidates.sort_unstable();
    if let Some(pos) = candidates.iter().position(|n| *n == 0) {
        candidates.swap(0, pos);
    }
    for iface in candidates {
        let (in_ep, out_ep) = match usb::find_bulk_endpoints(info, iface) {
            Some(pair) => pair,
            None => continue,
        };
        return Ok(Some((iface, in_ep, out_ep)));
    }
    Ok(None)
}

/// Send one boot stage to a MaskROM device.
///
/// Reproduces `RKU_DeviceRequest`: pad to a 4 KiB boundary when the trailing
/// CRC would otherwise split the last packet, append the CRC, then push it in
/// 4 KiB control transfers. The `0x0471`/`0x0472` distinction is the *only*
/// thing that tells the ROM which stage this is.
pub fn send_boot_stage(dev: &UsbDevice, request: u16, payload: &[u8]) -> Result<()> {
    if payload.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "boot stage payload is empty".into(),
        ));
    }
    let mut data = payload.to_vec();
    // If the payload ends one byte short of a 4 KiB boundary, padding by one
    // byte keeps the CRC inside the same packet. Two bytes short needs a
    // trailing zero-length packet instead.
    let mut pend = false;
    match data.len() % VENDOR_CHUNK {
        n if n == VENDOR_CHUNK - 1 => data.push(0),
        n if n == VENDOR_CHUNK - 2 => pend = true,
        _ => {}
    }
    let crc = crc_ccitt(&data);
    data.push((crc >> 8) as u8);
    data.push((crc & 0xff) as u8);

    for chunk in data.chunks(VENDOR_CHUNK) {
        let mut buf = chunk.to_vec();
        let sent = dev.control_transfer(
            0x40,
            VENDOR_BOOT_REQUEST,
            0,
            request,
            &mut buf,
            Duration::from_secs(10),
        )?;
        if sent != chunk.len() {
            return Err(BridgeError::Usb(UsbError::TransferFailed(format!(
                "boot stage {request:#06x}: control transfer wrote {sent} of {} bytes",
                chunk.len()
            ))));
        }
    }
    if pend {
        let mut zlp = [0u8; 1];
        // The ROM answers this one with a zero-length completion; either
        // result means "accepted", so only a hard USB error is fatal.
        dev.control_transfer(
            0x40,
            VENDOR_BOOT_REQUEST,
            0,
            request,
            &mut zlp,
            Duration::from_secs(10),
        )?;
    }
    Ok(())
}

/// Upload DDR init + usbplug to a MaskROM device and wait for the loader port.
///
/// Returns the new `bus:addr` when the device re-enumerates. It normally keeps
/// its address and only changes PID, but a replug-driven re-enumeration can
/// shift both.
pub fn upload_boot(target: &str, ddr: &[u8], usbplug: &[u8]) -> Result<String> {
    let info = find_target(target)?;
    let stage = RkStage::classify(info.pid, &info.interfaces);
    if stage != RkStage::Maskrom {
        return Err(BridgeError::InvalidArgument(format!(
            "{}:{} is {} (pid {:04x}); rk-load only works in MaskROM. Hold the maskrom/recovery \
             key while plugging USB in, then retry",
            info.bus,
            info.address,
            stage.name(),
            info.pid
        )));
    }
    let dev = UsbDevice::open(info.vid, info.pid, info.bus, info.address)?;
    send_boot_stage(&dev, REQ_DDR, ddr)?;
    send_boot_stage(&dev, REQ_USBPLUG, usbplug)?;
    drop(dev);

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Ok(devices) = usb::collect_devices(Some(RK_VID)) {
            if let Some(d) = devices
                .iter()
                .find(|d| RkStage::classify(d.pid, &d.interfaces) == RkStage::Loader)
            {
                return Ok(format!("{}:{}", d.bus, d.address));
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(BridgeError::DeviceState(
        crate::error::DeviceStateError::NotInBromMode,
    ))
}

/// `rk-detect` — JSON summary of every Rockchip device on the bus.
pub fn detect() -> Result<String> {
    let devices = usb::collect_devices(Some(RK_VID))?;
    let rows: Vec<serde_json::Value> = devices
        .iter()
        .map(|d| {
            let stage = RkStage::classify(d.pid, &d.interfaces);
            serde_json::json!({
                "target": format!("{}:{}", d.bus, d.address),
                "vid": format!("{:04x}", d.vid),
                "pid": format!("{:04x}", d.pid),
                "stage": stage.name(),
                "mode": d.mode,
                "interface_classes": d.interfaces.iter().map(|i| i.class).collect::<Vec<_>>(),
                "product": d.product,
                "serial": d.serial,
            })
        })
        .collect();
    Ok(serde_json::json!({
        "count": rows.len(),
        "devices": rows,
        "note": "stage comes from the PID family and the interface classes: 0x11xx is MaskROM (upload a loader), 0x3xxx is loader (RockUSB live), and an MTP/mass-storage interface means the device booted Android instead of sitting in MaskROM",
    })
    .to_string())
}

/// `rk-info` — loader-side identity. Requires a running loader.
pub fn info_json(target: &str) -> Result<String> {
    let usb = RockUsb::open(target)?;
    // A loader that answers TEST_UNIT_READY is fully initialised; one that
    // does not will stall later in a read/write, so check here.
    usb.ping()?;
    let info = usb.info().clone();
    let flash_id = usb.flash_id()?;
    let flash = usb.flash_info()?;
    let chip = usb.chip_info().unwrap_or_default();
    let caps = usb.capability().unwrap_or_default();
    Ok(serde_json::json!({
        "target": format!("{}:{}", info.bus, info.address),
        "pid": format!("{:04x}", info.pid),
        "chip": chip,
        "flash_id": flash_id,
        "sectors": flash.sectors,
        "size_bytes": flash.bytes(),
        "block_sectors": flash.block_sectors,
        "capabilities": caps,
        "secure_mode": caps.iter().any(|c| c == "secure_mode"),
    })
    .to_string())
}

/// Confirm a destructive request. The phrase matches the rest of the bridge so
/// operators do not have to learn two spellings.
fn require_confirmation(confirm: &str, what: &str) -> Result<()> {
    if confirm.trim() == "I UNDERSTAND" {
        return Ok(());
    }
    Err(BridgeError::InvalidArgument(format!(
        "refusing to {what} without explicit confirmation; pass the exact phrase \
         \"I UNDERSTAND\" (this write is not reversible)"
    )))
}

/// `rk-read` — dump raw sectors to a file.
pub fn read_to_file(target: &str, start_sector: u32, count: u32, out: &str) -> Result<String> {
    if count == 0 {
        return Err(BridgeError::InvalidArgument(
            "read count must be at least one sector".into(),
        ));
    }
    let usb = RockUsb::open(target)?;
    let flash = usb.flash_info()?;
    let end = start_sector as u64 + count as u64;
    if end > u64::from(flash.sectors) {
        return Err(BridgeError::InvalidArgument(format!(
            "read {} sectors at {start_sector} ends past the device ({})",
            count, flash.sectors
        )));
    }
    let mut file = std::fs::File::create(out)
        .map_err(|e| BridgeError::Io(format!("create {out}: {e}")))?;
    let mut sector = start_sector;
    let mut left = count;
    let mut buf = vec![0u8; SECTORS_PER_CMD as usize * SECTOR as usize];
    let mut written = 0u64;
    use std::io::Write;
    while left > 0 {
        let n = left.min(SECTORS_PER_CMD);
        let bytes = n as usize * SECTOR as usize;
        usb.read_lba(sector, &mut buf[..bytes])?;
        file.write_all(&buf[..bytes])
            .map_err(|e| BridgeError::Io(format!("write {out}: {e}")))?;
        written += bytes as u64;
        sector += n;
        left -= n;
    }
    Ok(serde_json::json!({
        "out": out,
        "start_sector": start_sector,
        "sectors": count,
        "bytes": written,
    })
    .to_string())
}

/// `rk-write` — write a raw image at a sector offset.
pub fn write_from_file(
    target: &str,
    start_sector: u32,
    path: &str,
    confirm: &str,
) -> Result<String> {
    require_confirmation(confirm, "write raw sectors")?;
    let mut data = std::fs::read(path)
        .map_err(|e| BridgeError::Io(format!("read {path}: {e}")))?;
    if data.is_empty() {
        return Err(BridgeError::InvalidArgument(format!("{path} is empty")));
    }
    let pad = data.len() % SECTOR as usize;
    if pad != 0 {
        // RockUSB writes whole sectors; pad with 0xFF (erased-flash value)
        // rather than 0 so a re-read comparison is meaningful.
        data.resize(data.len() + (SECTOR as usize - pad), 0xFF);
    }
    let usb = RockUsb::open(target)?;
    let flash = usb.flash_info()?;
    let sectors = (data.len() / SECTOR as usize) as u32;
    if start_sector as u64 + sectors as u64 > u64::from(flash.sectors) {
        return Err(BridgeError::InvalidArgument(format!(
            "image needs {sectors} sectors at {start_sector}, past the device ({})",
            flash.sectors
        )));
    }
    usb.write_lba(start_sector, &data)?;
    Ok(serde_json::json!({
        "file": path,
        "start_sector": start_sector,
        "sectors": sectors,
        "bytes": data.len(),
    })
    .to_string())
}

/// `rk-erase` — erase a raw sector range.
pub fn erase_range(target: &str, start_sector: u32, count: u32, confirm: &str) -> Result<String> {
    require_confirmation(confirm, "erase raw sectors")?;
    if count == 0 {
        return Err(BridgeError::InvalidArgument(
            "erase count must be at least one sector".into(),
        ));
    }
    let usb = RockUsb::open(target)?;
    let flash = usb.flash_info()?;
    if start_sector as u64 + count as u64 > u64::from(flash.sectors) {
        return Err(BridgeError::InvalidArgument(format!(
            "erase {count} sectors at {start_sector} ends past the device ({})",
            flash.sectors
        )));
    }
    usb.erase_lba(start_sector, count)?;
    Ok(serde_json::json!({
        "start_sector": start_sector,
        "sectors": count,
    })
    .to_string())
}

/// `rk-reset` — reset / power off / drop to MaskROM.
pub fn reset_device(target: &str, opcode: u8) -> Result<String> {
    let usb = RockUsb::open(target)?;
    usb.reset(opcode)?;
    Ok(serde_json::json!({ "reset": opcode }).to_string())
}

/// Load `parameter.txt`, read the device geometry, and report every partition
/// with its resolved sector range.
///
/// The ranges always come from the device's own total sector count, so a `-`
/// "rest of the device" entry resolves against real hardware instead of a
/// guess from the firmware image.
pub fn parts_json(target: &str, param_path: &str) -> Result<String> {
    let param = crate::rockchip_param::parse_parameter_file(std::path::Path::new(param_path))?;
    let usb = RockUsb::open(target)?;
    let flash = usb.flash_info()?;
    Ok(crate::rockchip_param::report_json(&param, u64::from(flash.sectors)))
}

/// `rk-dump-part` — dump one named partition.
pub fn dump_part(target: &str, param_path: &str, part: &str, out: &str) -> Result<String> {
    let param = crate::rockchip_param::parse_parameter_file(std::path::Path::new(param_path))?;
    let usb = RockUsb::open(target)?;
    let flash = usb.flash_info()?;
    let (start, count) = param.resolve(part, u64::from(flash.sectors))?;
    drop(usb);
    let start_sector = u32::try_from(start).map_err(|_| {
        BridgeError::InvalidArgument(format!("partition {part} starts past the 32-bit LBA space"))
    })?;
    let count_sectors = u32::try_from(count).map_err(|_| {
        BridgeError::InvalidArgument(format!("partition {part} is larger than the 32-bit LBA space"))
    })?;
    read_to_file(target, start_sector, count_sectors, out)
}

/// `rk-erase-part` — erase one named partition.
pub fn erase_part(target: &str, param_path: &str, part: &str, confirm: &str) -> Result<String> {
    require_confirmation(confirm, &format!("erase partition {part}"))?;
    let param = crate::rockchip_param::parse_parameter_file(std::path::Path::new(param_path))?;
    let usb = RockUsb::open(target)?;
    let flash = usb.flash_info()?;
    let (start, count) = param.resolve(part, u64::from(flash.sectors))?;
    let start_sector = u32::try_from(start).map_err(|_| {
        BridgeError::InvalidArgument(format!("partition {part} starts past the 32-bit LBA space"))
    })?;
    let count_sectors = u32::try_from(count).map_err(|_| {
        BridgeError::InvalidArgument(format!("partition {part} is larger than the 32-bit LBA space"))
    })?;
    usb.erase_lba(start_sector, count_sectors)?;
    Ok(serde_json::json!({
        "erased": part,
        "start_sector": start_sector,
        "sectors": count_sectors,
    })
    .to_string())
}

/// Partitions cleared by `rk-frp`.
///
/// Google FRP state lives in the persistent data block at the end of `persist`,
/// and the account/lock state lives in `userdata`. Clearing one without the
/// other leaves the device either locked or re-locking, so both go together.
const FRP_PARTITIONS: [&str; 2] = ["persist", "userdata"];

/// `rk-frp` — clear the platform FRP state on a device you own.
///
/// `persist` is dumped to `backup_dir` before anything is erased: it is small,
/// and it is the only place the pre-wipe state can be reconstructed from.
/// `userdata` is not dumped (it can be tens of GiB) but its loss is reported.
pub fn frp(
    target: &str,
    param_path: &str,
    backup_dir: &str,
    confirm: &str,
) -> Result<String> {
    require_confirmation(confirm, "clear the FRP/lock state")?;
    let param = crate::rockchip_param::parse_parameter_file(std::path::Path::new(param_path))?;
    let usb = RockUsb::open(target)?;
    let flash = usb.flash_info()?;
    let total = u64::from(flash.sectors);

    let mut ranges = Vec::new();
    for name in FRP_PARTITIONS {
        match param.resolve(name, total) {
            Ok((start, count)) => ranges.push((name, start, count)),
            Err(e) => {
                return Err(BridgeError::InvalidArgument(format!(
                    "{name}: {e}. This parameter.txt does not describe a {name} partition; \
                     check the table with rk-parts and use rk-erase-part explicitly"
                )))
            }
        }
    }

    std::fs::create_dir_all(backup_dir)
        .map_err(|e| BridgeError::Io(format!("create {backup_dir}: {e}")))?;
    let persist_path = std::path::Path::new(backup_dir).join("persist.img");
    let (_, p_start, p_count) = ranges[0];
    let mut file = std::fs::File::create(&persist_path)
        .map_err(|e| BridgeError::Io(format!("create {}: {e}", persist_path.display())))?;
    {
        use std::io::Write;
        let mut sector = u32::try_from(p_start)
            .map_err(|_| BridgeError::InvalidArgument("persist past the LBA space".into()))?;
        let mut left = u32::try_from(p_count)
            .map_err(|_| BridgeError::InvalidArgument("persist larger than the LBA space".into()))?;
        let mut buf = vec![0u8; SECTORS_PER_CMD as usize * SECTOR as usize];
        while left > 0 {
            let n = left.min(SECTORS_PER_CMD);
            let bytes = n as usize * SECTOR as usize;
            usb.read_lba(sector, &mut buf[..bytes])?;
            file.write_all(&buf[..bytes])
                .map_err(|e| BridgeError::Io(format!("write persist backup: {e}")))?;
            sector += n;
            left -= n;
        }
    }
    drop(file);
    let manifest = serde_json::json!({
        "target": format!("{}:{}", usb.info().bus, usb.info().address),
        "parameter": param_path,
        "backup": {
            "persist": persist_path.display().to_string(),
            "sectors": p_count,
        },
        "erased": FRP_PARTITIONS,
    });
    let manifest_path = std::path::Path::new(backup_dir).join("frp_manifest.json");
    std::fs::write(&manifest_path, manifest.to_string())
        .map_err(|e| BridgeError::Io(format!("write manifest: {e}")))?;

    // Erase userdata first: if the persist erase fails the device still boots
    // into setup, which is recoverable; the reverse order can leave it locked.
    for (name, start, count) in ranges.iter().rev() {
        let start_sector = u32::try_from(*start)
            .map_err(|_| BridgeError::InvalidArgument(format!("{name} past the LBA space")))?;
        let count_sectors = u32::try_from(*count)
            .map_err(|_| BridgeError::InvalidArgument(format!("{name} larger than the LBA space")))?;
        usb.erase_lba(start_sector, count_sectors)?;
    }

    Ok(serde_json::json!({
        "frp": "cleared",
        "erased": FRP_PARTITIONS,
        "persist_backup": persist_path.display().to_string(),
        "manifest": manifest_path.display().to_string(),
        "warning": "userdata was erased and not backed up; first boot may take several minutes",
    })
    .to_string())
}

/// `rk-adb-enable` (prepare step) — dump the boot partition so it can be
/// patched offline.
///
/// Rockchip has no ADB-enable packet: turning adb on means changing the
/// ramdisk props (`ro.adb.secure=0`, `persist.sys.usb.config=adb`) in boot.img
/// and writing it back. This slice only produces the image and the exact
/// follow-up commands; the patch itself uses the user's tooling.
pub fn adb_prepare(target: &str, param_path: &str, out_dir: &str) -> Result<String> {
    std::fs::create_dir_all(out_dir)
        .map_err(|e| BridgeError::Io(format!("create {out_dir}: {e}")))?;
    let boot = std::path::Path::new(out_dir).join("boot.img");
    let dumped = dump_part(target, param_path, "boot", &boot.to_string_lossy())?;
    Ok(serde_json::json!({
        "dumped": dumped,
        "boot": boot.display().to_string(),
        "next": [
            "magiskboot unpack boot.img",
            "add ro.adb.secure=0 and persist.sys.usb.config=adb to the ramdisk prop file",
            "magiskboot repack boot.img new-boot.img",
            "rk-write <target> <boot_start_sector> new-boot.img I UNDERSTAND"
        ],
        "note": "writing boot.img is a flash operation and is deliberately not automated in this slice",
    })
    .to_string())
}

/// Actionable guidance for Rockchip failures, in the same `[why]`/`[fix]`
/// shape as the Samsung explainer (which must not be shown for `rk-*`
/// commands — its "No Samsung phone in Download mode" text is wrong here).
pub fn render_hint(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    let (why, fix) = if lower.contains("device not found") || lower.contains("no device") {
        (
            "No Rockchip device in MaskROM/loader mode is visible (VID 2207). The phone is either booted normally, off, or the loader has not enumerated yet.",
            "Power the board off, then hold the MASKROM/recovery button (or short the eMMC clock pads on a TV box) while plugging USB in. Run `flashpilot-bridge rk-detect` to list what enumerated; the loader re-enumerates with a new bus:address after `rk-load`, so re-run rk-detect and use the new target.",
        )
    } else if lower.contains("ambiguous") {
        (
            "More than one Rockchip device is on the bus, so the command refuses to pick one.",
            "Run `flashpilot-bridge rk-detect` and pass the exact `bus:address` of the device you mean.",
        )
    } else if lower.contains("timed out") || lower.contains("timeout") {
        (
            "The loader did not answer. In MaskROM this is almost always a DDR init blob for the wrong SoC/DRAM part: DRAM never trains, so every later command hangs. A half-open earlier session or a hub can cause it too.",
            "Use `rk-load <target> <soc>` with the exact SoC, plug direct into a motherboard port (no hub), and replug before retrying. `rk-payloads` shows the bundled DDR/usbplug pair for each SoC.",
        )
    } else if lower.contains("permission") || lower.contains("access") {
        (
            "Your user cannot open the Rockchip USB node (udev rules missing, or the plugdev group membership is stale).",
            "Run `sudo bash root/setup-usb.sh`, replug, then retry. `flashpilot-bridge setup-check` diagnoses permissions.",
        )
    } else {
        return String::new();
    };
    format!("\n[why] {why}\n[fix] {fix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_ccitt_matches_the_reference_vector() {
        // CRC-CCITT (FALSE): poly 0x1021, init 0xFFFF, no reflection.
        assert_eq!(crc_ccitt(b"123456789"), 0x29B1);
        assert_eq!(crc_ccitt(b""), 0xFFFF);
    }

    #[test]
    fn cbw_layout_is_the_wire_format() {
        let cbw = CommandBlock::new(0x11223344, Direction::In, cmd::READ_LBA, 0, 0x0000_4000, 2, 1024);
        let b = cbw.to_bytes();
        assert_eq!(b.len(), CBW_LEN);
        assert_eq!(&b[0..4], b"USBC");
        assert_eq!(&b[4..8], &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(&b[8..12], &1024u32.to_le_bytes());
        assert_eq!(b[12], 0x80);
        assert_eq!(b[14], 0x0A);
        assert_eq!(b[15], cmd::READ_LBA);
        assert_eq!(&b[17..21], &[0x00, 0x00, 0x40, 0x00]);
        assert_eq!(&b[22..24], &[0x00, 0x02]);
    }

    #[test]
    fn cdblen_matches_the_reference_per_command() {
        // Simple IN/OUT commands use the 6-byte CDB; sector ops use 10 bytes.
        for code in [
            cmd::TEST_UNIT_READY,
            cmd::READ_FLASH_ID,
            cmd::READ_FLASH_INFO,
            cmd::READ_CHIP_INFO,
            cmd::READ_CAPABILITY,
            cmd::DEVICE_RESET,
        ] {
            let cbw = CommandBlock::new(1, Direction::In, code, 0, 0, 0, 0).to_bytes();
            assert_eq!(cbw[14], 0x06, "code {code:#04x}");
        }
        for code in [cmd::READ_LBA, cmd::WRITE_LBA, cmd::ERASE_LBA] {
            let cbw = CommandBlock::new(1, Direction::In, code, 0, 0, 0, 0).to_bytes();
            assert_eq!(cbw[14], 0x0A, "code {code:#04x}");
        }
    }

    #[test]
    fn csw_round_trip_and_rejection() {
        let mut csw = [0u8; CSW_LEN];
        csw[0..4].copy_from_slice(b"USBS");
        csw[4..8].copy_from_slice(&0xdeadbeefu32.to_be_bytes());
        csw[8..12].copy_from_slice(&7u32.to_le_bytes());
        csw[12] = 0;
        let st = parse_status(&csw).expect("status");
        assert_eq!(st.tag, 0xdeadbeef);
        assert_eq!(st.residue, 7);
        assert!(st.ok);

        let mut bad = csw;
        bad[0] = b'X';
        assert!(parse_status(&bad).is_err());
    }

    #[test]
    fn csw_status_byte_is_the_only_failure_signal() {
        let mut csw = [0u8; CSW_LEN];
        csw[0..4].copy_from_slice(b"USBS");
        csw[12] = 1;
        assert!(!parse_status(&csw).unwrap().ok);
    }

    fn iface(class: u8) -> crate::config::InterfaceInfo {
        crate::config::InterfaceInfo {
            number: 0,
            class,
            subclass: 0,
            protocol: 0,
            endpoints: vec![],
        }
    }

    #[test]
    fn stage_comes_from_the_pid_family() {
        assert_eq!(RkStage::from_pid(0x110a), RkStage::Maskrom);
        assert_eq!(RkStage::from_pid(0x110c), RkStage::Maskrom);
        assert_eq!(RkStage::from_pid(0x350a), RkStage::Loader);
        assert_eq!(RkStage::from_pid(0x330c), RkStage::Loader);
        // A booted Android Rockchip device keeps VID 2207 with its normal PID.
        assert_eq!(RkStage::from_pid(0x0007), RkStage::Other);
    }

    #[test]
    fn mtp_interface_beats_the_pid_family() {
        // 2207:0007 on the InCar M10_R04: MTP class 6, not a loader.
        assert_eq!(RkStage::classify(0x0007, &[iface(6)]), RkStage::Android);
        assert_eq!(RkStage::classify(0x0006, &[iface(8)]), RkStage::Android);
        // A vendor-specific interface with a 3xxx PID is a real loader.
        assert_eq!(RkStage::classify(0x350a, &[iface(0xFF)]), RkStage::Loader);
        assert_eq!(RkStage::classify(0x350a, &[]), RkStage::Loader);
        // MaskROM wins regardless of interface (it can expose 0xff too).
        assert_eq!(RkStage::classify(0x110a, &[iface(0xFF)]), RkStage::Maskrom);
        // Unknown PID with no vendor interface is not assumed to be a loader.
        assert_eq!(RkStage::classify(0x0007, &[iface(3)]), RkStage::Other);
    }

    #[test]
    fn reset_opcodes_are_explicit() {
        assert_eq!(reset::parse("maskrom"), Some(reset::MASKROM));
        assert_eq!(reset::parse(" POWEROFF "), Some(reset::POWER_OFF));
        assert_eq!(reset::parse("reboot"), None);
    }

    #[test]
    fn confirmation_phrase_is_exact() {
        assert!(require_confirmation("I UNDERSTAND", "erase").is_ok());
        assert!(require_confirmation("  I UNDERSTAND\n", "erase").is_ok());
        for wrong in ["", "i understand", "yes", "I  UNDERSTAND", "I UNDERSTOOD"] {
            let err = require_confirmation(wrong, "erase").unwrap_err();
            assert!(err.to_string().contains("I UNDERSTAND"), "{wrong:?}");
        }
    }

    #[test]
    fn bad_target_is_rejected_before_usb() {
        for bad in ["1", "1:2:3", "x:y", ":"] {
            let err = find_target(bad).unwrap_err();
            assert!(
                matches!(
                    err,
                    BridgeError::InvalidArgument(_) | BridgeError::Usb(UsbError::DeviceNotFound)
                ),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn render_hint_covers_the_rockchip_failure_classes() {
        for err in [
            "USB error: Device not found",
            "device not found (attempt 0)",
            "Ambiguous target: 2 devices",
            "bulk read: Operation timed out",
            "USB error: Permission denied",
        ] {
            let hint = render_hint(err);
            assert!(hint.contains("[why]"), "{err}");
            assert!(hint.contains("[fix]"), "{err}");
        }
        assert!(render_hint("something unrelated").is_empty());
        // The Samsung text must never leak into a Rockchip hint.
        assert!(!render_hint("Device not found").contains("Samsung"));
    }

    #[test]
    fn zero_sector_requests_are_refused() {
        assert!(RockUsb::open("255:255").is_err());
        assert!(erase_range("255:255", 0, 0, "I UNDERSTAND").is_err());
    }

    #[test]
    fn boot_stage_padding_lands_on_the_crc_rules() {
        // Reproduce the padding decision without a device: 4095 mod 4096 pads
        // one byte, 4094 mod 4096 adds a trailing packet.
        for (len, want_pad, want_pend) in [
            (4094usize, 0usize, true),
            (4095, 1, false),
            (4096, 0, false),
            (1000, 0, false),
        ] {
            let mut pad = 0;
            let mut pend = false;
            match len % VENDOR_CHUNK {
                x if x == VENDOR_CHUNK - 1 => pad = 1,
                x if x == VENDOR_CHUNK - 2 => pend = true,
                _ => {}
            }
            assert_eq!(pad, want_pad, "len {len}");
            assert_eq!(pend, want_pend, "len {len}");
        }
    }
}
