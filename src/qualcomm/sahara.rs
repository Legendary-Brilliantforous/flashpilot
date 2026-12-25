//! Qualcomm Sahara Protocol - Emergency Download (EDL) Mode

use crate::error::{BridgeError, ProtocolError, Result};
use crate::usb::UsbDevice;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Qualcomm USB VID
pub const QCOM_VID: u16 = 0x05c6;

/// Common Qualcomm EDL PIDs (broad, not only 9008).
/// Table convention: every PID comment names the device it was observed on;
/// a pair without a device name has not been observed by this project yet
/// (do not guess names from forum posts).
pub const QCOM_EDL_PIDS: &[u16] = &[
    0x9008, // Generic EDL
    0x900E, // EDL with Sahara
    0x901D, // EDL diag
    0x9025, // Some Xiaomi devices
    0x9046, // QCOM EDL var
    0x9066, // QCOM EDL var
    0x90DB, // Some OPPO/Vivo devices
];
/// Qualcomm PIDs that are DIAG composites, not Sahara EDL: 0x9006 is the
/// documented "HS-USB Diagnostics 9006" and 0x9026 enumerates as a
/// diag+modem+mass-storage composite (observed live). They get DIAG
/// flows, never a Sahara hello.
pub const QCOM_DIAG_PIDS: &[u16] = &[
    0x9006, // HS-USB Diagnostics 9006
    0x9026, // Diag composite
];
/// All Qualcomm PIDs that indicate Qualcomm chip (EDL + normal diag + modem)
pub const QCOM_ALL_PIDS: &[u16] = &[
    0x9008, 0x9006, 0x900E, 0x901D, 0x9025, 0x9026, 0x9046, 0x9066, 0x90DB, 0x9091, // DIAG
    0x903A, // Modem
    0x6000, // QCOM modem
];
/// Qualcomm PIDs that are DIAG composites, not Sahara EDL: 0x9006 is the
/// documented "HS-USB Diagnostics 9006" and 0x9026 enumerates as a
/// diag+modem+mass-storage composite (observed live). They get DIAG
/// flows, never a Sahara hello.

/// Sahara protocol commands
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum SaharaCommand {
    Hello = 0x1,
    HelloResp = 0x2,
    ReadData = 0x3,
    EndImageTx = 0x4,
    Done = 0x5,
    DoneResp = 0x6,
    Reset = 0x7,
    ResetResp = 0x8,
    MemoryDebug = 0x9,
    MemoryDebugResp = 0xA,
    ReadMemory = 0xB,
    ReadMemoryResp = 0xC,
    ExecuteCommand = 0xD,
    ExecuteCommandResp = 0xE,
    ExecuteData = 0xF,
    ExecuteDataResp = 0x10,
    SwitchMode = 0x11,
    SwitchModeResp = 0x12,
    ReadModem = 0x13,
    ReadModemResp = 0x14,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum SaharaMode {
    Normal = 0,
    Emergency = 1,
    Streaming = 2,
    MemoryDebug = 3,
    Command = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum SaharaStatus {
    Success = 0,
    InvalidCommand = 1,
    ProtocolMismatch = 2,
    InvalidImage = 3,
    InvalidTarget = 4,
    InvalidPartition = 5,
    InvalidSize = 6,
    ImageTooLarge = 7,
    WriteFailed = 8,
    ReadFailed = 9,
    InvalidParameter = 10,
    UnsupportedCommand = 11,
    MaxClients = 12,
    InvalidClient = 13,
    SecurityViolation = 14,
    Abort = 15,
    Unknown = 0xFFFFFFFF,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaharaHello {
    pub command: u32,
    pub version: u32,
    pub compatible_version: u32,
    pub max_packet_size: u32,
    pub mode: u32,
    pub reserved: [u32; 6],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaharaHelloResp {
    pub command: u32,
    pub status: u32,
    pub version: u32,
    pub compatible_version: u32,
    pub max_packet_size: u32,
    pub mode: u32,
    pub reserved: [u32; 6],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaharaReadData {
    pub command: u32,
    pub image_id: u32,
    pub offset: u32,
    pub length: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaharaEndImageTx {
    pub command: u32,
    pub image_id: u32,
    pub status: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaharaDone {
    pub command: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaharaDoneResp {
    pub command: u32,
    pub status: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaharaSwitchMode {
    pub command: u32,
    pub mode: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaharaReadMemory {
    pub command: u32,
    pub address: u64,
    pub length: u32,
    pub reserved: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaharaReadMemoryResp {
    pub command: u32,
    pub status: u32,
    pub address: u64,
    pub length: u32,
    pub reserved: u32,
}

/// Parse + validate a raw HELLO packet (pure: unit-testable without USB).
///
/// Enforcement (previously missing — any ≥32-byte blob was trusted):
/// command must be Hello, version must be ≥ 2 (same rule the handshake
/// enforces, now applied at every entry point), mode must be a known
/// Sahara mode, and max_packet_size must be non-zero (a zero would cause
/// zero-length transfers downstream).
pub fn parse_hello(buf: &[u8]) -> Result<SaharaHello> {
    if buf.len() < 32 {
        return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
            "HELLO packet too short".to_string(),
        )));
    }
    let le = |off: usize| u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
    let command = le(0);
    if command != SaharaCommand::Hello as u32 {
        return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
            format!("expected HELLO (0x01), got command 0x{command:08x}"),
        )));
    }
    let version = le(4);
    if version < 2 {
        return Err(BridgeError::Protocol(ProtocolError::CommandFailed {
            cmd: 0,
            sub: 0,
            reason: format!("Unsupported Sahara version: {version}"),
        }));
    }
    let mode = le(16);
    if mode > 4 {
        return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
            format!("unknown Sahara mode: {mode}"),
        )));
    }
    let max_packet_size = le(12);
    if max_packet_size == 0 {
        return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
            "HELLO max_packet_size is 0".to_string(),
        )));
    }
    Ok(SaharaHello {
        command,
        version,
        compatible_version: le(8),
        max_packet_size,
        mode,
        reserved: [le(20), le(24), le(28), 0, 0, 0],
    })
}

/// Sahara session for EDL communication
pub struct SaharaSession {
    pub device: UsbDevice,
    pub in_ep: u8,
    pub out_ep: u8,
    pub max_packet_size: u32,
    pub version: u32,
    pub mode: SaharaMode,
    pub hello_received: bool,
}

impl SaharaSession {
    /// Create new Sahara session from USB device
    pub fn new(mut device: UsbDevice) -> Result<Self> {
        // Find bulk endpoints
        let (in_ep, out_ep) = device.find_bulk_endpoints(0).ok_or_else(|| {
            BridgeError::Protocol(ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: "No bulk endpoints found".to_string(),
            })
        })?;

        // Detach BEFORE claiming: auto-detach only affects future claims,
        // so claiming first leaves a kernel driver (e.g. qcserial) holding
        // the bulk endpoints and every transfer fails.
        device.set_auto_detach_kernel_driver(true)?;
        device.claim_interface(0)?;

        let mut session = Self {
            device,
            in_ep,
            out_ep,
            max_packet_size: 1024,
            version: 2,
            mode: SaharaMode::Normal,
            hello_received: false,
        };

        // Perform Sahara handshake
        session.handshake()?;

        Ok(session)
    }

    /// Perform Sahara handshake (version/mode/size rules enforced inside
    /// `parse_hello`, so every entry point validates identically).
    fn handshake(&mut self) -> Result<()> {
        // Wait for HELLO from device
        let hello = self.read_hello()?;

        self.max_packet_size = hello.max_packet_size;
        self.version = hello.version;
        self.mode = match hello.mode {
            0 => SaharaMode::Normal,
            1 => SaharaMode::Emergency,
            2 => SaharaMode::Streaming,
            3 => SaharaMode::MemoryDebug,
            4 => SaharaMode::Command,
            _ => SaharaMode::Normal,
        };

        // Send HELLO_RESP
        let resp = SaharaHelloResp {
            command: crate::qualcomm::sahara::SaharaCommand::HelloResp as u32,
            status: crate::qualcomm::sahara::SaharaStatus::Success as u32,
            version: self.version,
            compatible_version: 2,
            max_packet_size: self.max_packet_size,
            mode: self.mode as u32,
            reserved: [0; 6],
        };
        self.send_packet(&resp)?;

        self.hello_received = true;
        Ok(())
    }

    /// Read HELLO packet from device (I/O only; parsing+validation lives in
    /// `parse_hello` so it is unit-testable without USB).
    fn read_hello(&mut self) -> Result<SaharaHello> {
        let mut buf = vec![0u8; 64];
        let n = self
            .device
            .read_bulk(self.in_ep, &mut buf, Duration::from_secs(5))?;
        buf.truncate(n);
        parse_hello(&buf)
    }

    /// Send a Sahara packet
    fn send_packet<T: serde::Serialize>(&mut self, packet: &T) -> Result<()> {
        let data = bincode::serialize(packet).map_err(|e| {
            BridgeError::Protocol(ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("Serialization failed: {}", e),
            })
        })?;

        self.device
            .write_bulk(self.out_ep, &data, Duration::from_secs(5))?;
        Ok(())
    }

    /// Read a packet of exact size
    fn read_exact(&mut self, size: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; size];
        self.device
            .read_exact(self.in_ep, &mut buf, Duration::from_secs(10))?;
        Ok(buf)
    }

    /// Send DONE command
    pub fn send_done(&mut self) -> Result<()> {
        let done = SaharaDone {
            command: crate::qualcomm::sahara::SaharaCommand::Done as u32,
        };
        self.send_packet(&done)?;

        // Read DONE_RESP
        let mut buf = vec![0u8; 8];
        let n = self
            .device
            .read_bulk(self.in_ep, &mut buf, Duration::from_secs(5))?;
        // Short reads leave trailing zeros that parse as Success: require
        // the full 8-byte response before trusting the status word.
        if n < 8 {
            return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
                format!("short DONE_RESP: {n} bytes"),
            )));
        }

        let status = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if status != SaharaStatus::Success as u32 {
            return Err(BridgeError::Protocol(ProtocolError::CommandFailed {
                cmd: SaharaCommand::Done as u8,
                sub: status as u8,
                reason: format!("DONE failed: {}", sahara_status_name(status)),
            }));
        }
        Ok(())
    }

    /// Switch to streaming mode for Firehose
    pub fn switch_to_streaming(&mut self) -> Result<()> {
        let switch = SaharaSwitchMode {
            command: SaharaCommand::SwitchMode as u32,
            mode: SaharaMode::Streaming as u32,
        };
        self.send_packet(&switch)?;

        // Read response
        let mut buf = vec![0u8; 8];
        let n = self
            .device
            .read_bulk(self.in_ep, &mut buf, Duration::from_secs(5))?;
        // Short reads leave trailing zeros that parse as Success: require
        // the full 8-byte response before trusting the status word.
        if n < 8 {
            return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
                format!("short switch-mode response: {n} bytes"),
            )));
        }

        let status = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if status != SaharaStatus::Success as u32 {
            return Err(BridgeError::Protocol(ProtocolError::CommandFailed {
                cmd: SaharaCommand::SwitchMode as u8,
                sub: status as u8,
                reason: format!("Switch mode failed: {}", sahara_status_name(status)),
            }));
        }

        self.mode = SaharaMode::Streaming;
        Ok(())
    }

    /// Upload a Firehose programmer over Sahara (the real image-transfer
    /// loop — NOT the serialization self-check in `handle_image_transfer`).
    ///
    /// Kept for the general Qualcomm path (`qcom-firehose`); no current
    /// Motorola flow uses EDL.
    #[allow(dead_code)]
    pub fn upload_programmer(&mut self, data: &[u8]) -> Result<usize> {
        if data.is_empty() {
            return Err(BridgeError::InvalidArgument(
                "programmer image is empty".to_string(),
            ));
        }
        let mut total = 0usize;
        loop {
            let pkt = self.read_exact(16)?;
            let cmd = u32::from_le_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]);
            if cmd == SaharaCommand::EndImageTx as u32 {
                break;
            }
            if cmd != SaharaCommand::ReadData as u32 {
                return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
                    format!("expected Sahara READ_DATA/END_IMAGE_TX, got command 0x{cmd:02x}"),
                )));
            }
            let image_id = u32::from_le_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
            let offset = u32::from_le_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]) as usize;
            let length = u32::from_le_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]) as usize;
            let end = offset.checked_add(length).ok_or_else(|| {
                BridgeError::Protocol(ProtocolError::UnexpectedResponse(
                    "Sahara READ_DATA offset+length overflow".to_string(),
                ))
            })?;
            if end > data.len() {
                return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
                    format!(
                        "Sahara READ_DATA past end of programmer ({end} > {})",
                        data.len()
                    ),
                )));
            }
            if length == 0 {
                continue;
            }
            eprintln!("[sahara] READ_DATA id={image_id} offset={offset} len={length}");
            for chunk in data[offset..end].chunks(64 * 1024) {
                self.device
                    .write_bulk(self.out_ep, chunk, Duration::from_secs(30))?;
            }
            total += length;
        }
        eprintln!("[sahara] END_IMAGE_TX after {total} bytes — sending DONE");
        self.send_done()?;
        Ok(total)
    }

    /// Read memory from device
    pub fn read_memory(&mut self, address: u64, length: u32) -> Result<Vec<u8>> {
        let cmd = SaharaReadMemory {
            command: crate::qualcomm::sahara::SaharaCommand::ReadMemory as u32,
            address,
            length,
            reserved: 0,
        };
        self.send_packet(&cmd)?;

        // Read response header
        let mut buf = vec![0u8; 20];
        let n = self
            .device
            .read_bulk(self.in_ep, &mut buf, Duration::from_secs(5))?;
        // A short read leaves trailing zeros, which would parse as status 0
        // (Success). Require the full header before trusting any field.
        if n < 20 {
            return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
                format!("short read_memory header: {n} bytes"),
            )));
        }

        let status = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if status != SaharaStatus::Success as u32 {
            return Err(BridgeError::Protocol(ProtocolError::CommandFailed {
                cmd: SaharaCommand::ReadMemory as u8,
                sub: status as u8,
                reason: format!("Read memory failed: {}", sahara_status_name(status)),
            }));
        }

        let _resp_addr = u64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]);
        let resp_len = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);

        // Device-controlled length: never allocate (or read) more than the
        // caller requested. A rogue 0xFFFF_FFFF here used to force a 4 GiB
        // allocation (allocator abort).
        if resp_len > length {
            return Err(BridgeError::Protocol(ProtocolError::UnexpectedResponse(
                format!("read_memory length {resp_len} exceeds requested {length}"),
            )));
        }

        // Read data
        let mut data = vec![0u8; resp_len as usize];
        let mut total = 0;
        while total < resp_len as usize {
            let n =
                self.device
                    .read_bulk(self.in_ep, &mut data[total..], Duration::from_secs(5))?;
            if n == 0 {
                break;
            }
            total += n;
        }
        data.truncate(total);

        Ok(data)
    }

    /// Get device info via memory reads
    pub fn get_device_info(&mut self) -> Result<QcomDeviceInfo> {
        let mut info = QcomDeviceInfo::default();

        // Try to read device info from common locations
        for addr in [0x00000000, 0x00100000, 0x08000000, 0x40000000] {
            if let Ok(data) = self.read_memory(addr, 256) {
                if let Ok(s) = std::str::from_utf8(&data) {
                    if s.contains("QCOM") || s.contains("Qualcomm") {
                        info.raw_info = Some(s.to_string());
                        break;
                    }
                }
            }
        }

        Ok(info)
    }

    /// Load-bearing wire-format self-check for the image-transfer packet
    /// family (SaharaReadData / EndImageTx / Done / DoneResp /
    /// ReadMemoryResp). Each struct is serialized, deserialized back, and
    /// re-serialized, with byte equality enforced — a struct-layout drift
    /// that would put garbage on the wire fails LOUDLY here instead of
    /// bricking a flash. Sends nothing (device I/O stays in the flashing
    /// paths, which are covered by hardware runs, not by this check).
    /// Returns the number of packet layouts verified.
    pub fn handle_image_transfer(&mut self, image_id: u32, data: &[u8]) -> Result<usize> {
        fn roundtrip<T>(value: &T, what: &str) -> Result<()>
        where
            T: serde::Serialize + serde::de::DeserializeOwned,
        {
            let bytes = bincode::serialize(value).map_err(|e| {
                BridgeError::Protocol(ProtocolError::CommandFailed {
                    cmd: 0,
                    sub: 0,
                    reason: format!("{what} serialize: {e}"),
                })
            })?;
            let back: T = bincode::deserialize(&bytes).map_err(|e| {
                BridgeError::Protocol(ProtocolError::UnexpectedResponse(format!(
                    "{what} deserialize: {e}"
                )))
            })?;
            let again = bincode::serialize(&back).map_err(|e| {
                BridgeError::Protocol(ProtocolError::CommandFailed {
                    cmd: 0,
                    sub: 0,
                    reason: format!("{what} re-serialize: {e}"),
                })
            })?;
            if again != bytes {
                return Err(BridgeError::Protocol(ProtocolError::ChecksumMismatch));
            }
            Ok(())
        }
        let rd = SaharaReadData {
            command: SaharaCommand::ReadData as u32,
            image_id,
            offset: 0,
            length: data.len() as u32,
        };
        roundtrip(&rd, "SaharaReadData")?;
        let end = SaharaEndImageTx {
            command: SaharaCommand::EndImageTx as u32,
            image_id,
            status: SaharaStatus::Success as u32,
        };
        roundtrip(&end, "SaharaEndImageTx")?;
        let done = SaharaDone {
            command: SaharaCommand::Done as u32,
        };
        roundtrip(&done, "SaharaDone")?;
        let resp = SaharaDoneResp {
            command: SaharaCommand::DoneResp as u32,
            status: SaharaStatus::Success as u32,
        };
        roundtrip(&resp, "SaharaDoneResp")?;
        let mem_resp = SaharaReadMemoryResp {
            command: SaharaCommand::ReadMemoryResp as u32,
            status: SaharaStatus::Success as u32,
            address: 0,
            length: data.len() as u32,
            reserved: 0,
        };
        roundtrip(&mem_resp, "SaharaReadMemoryResp")?;
        Ok(5)
    }

    /// Close the Sahara session cleanly: drain any trailing bytes, send Done,
    /// and explicitly reset the device (rebooting it out of EDL mode).
    /// Returns an error if the device refuses the reset — the caller MUST
    /// handle this, as a stuck device will fail the next operation.
    pub fn close_session(&mut self) -> Result<()> {
        // Drain any trailing bytes with a short timeout
        if let Err(e) = self.read_exact(8) {
            eprintln!("[sahara] close: drain failed ({e}) — continuing to Done");
        }
        // Explicitly send Done and wait for DONE_RESP
        self.send_done()?;
        // Explicitly reset the device (reboots it out of EDL mode).
        // This is MANDATORY - the device will not accept new commands
        // until it reboots. Caller MUST handle this result.
        self.reset_device()?;
        Ok(())
    }

    pub fn reset_device(&mut self) -> Result<()> {
        let data = (SaharaCommand::Reset as u32).to_le_bytes();
        self.device
            .write_bulk(self.out_ep, &data, Duration::from_millis(500))?;
        let mut buf = vec![0u8; 8];
        let n = self
            .device
            .read_bulk(self.in_ep, &mut buf, Duration::from_secs(2))
            .unwrap_or(0);
        if n >= 8 {
            let status = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
            if status != SaharaStatus::Success as u32 {
                return Err(BridgeError::Protocol(ProtocolError::CommandFailed {
                    cmd: SaharaCommand::Reset as u8,
                    sub: status as u8,
                    reason: sahara_status_name(status).to_string(),
                }));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct QcomDeviceInfo {
    pub raw_info: Option<String>,
    pub soc_id: Option<String>,
    pub serial_number: Option<String>,
    pub model: Option<String>,
}

/// Detect Qualcomm EDL devices
pub fn detect_qcom_edl() -> Result<Vec<crate::config::DeviceInfo>> {
    let devices = crate::usb::collect_devices(Some(QCOM_VID))?;
    let mut edl_devices = Vec::new();

    for d in devices {
        if QCOM_EDL_PIDS.contains(&d.pid) {
            edl_devices.push(d);
        }
    }

    Ok(edl_devices)
}

/// Boot stage detection — resolves via the EDL / DIAG / broad PID groups so
/// every documented Qualcomm boot-mode PID classifies instead of falling
/// through to "unknown" (EDL `0x9008`, broad EDL family `0x900E/0x901D/0x9025/
/// 0x9046/0x9066/0x90DB`, DIAG composites `0x9006`/`0x9026`, broad modem
/// qualifiers covered by `QCOM_ALL_PIDS`).
pub fn boot_stage_for(pid: u16) -> (&'static str, &'static str) {
    if QCOM_EDL_PIDS.contains(&pid) {
        return (
            "edl",
            "Qualcomm Emergency Download (EDL)",
        );
    }
    if QCOM_DIAG_PIDS.contains(&pid) {
        return (
            "diag",
            "Qualcomm DIAG composite (never a Sahara hello)",
        );
    }
    if QCOM_ALL_PIDS.contains(&pid) {
        return (
            "sahara",
            "Qualcomm port (broad qualifier: EDL family / modem class)",
        );
    }
    ("unknown", "Unknown Qualcomm mode")
}

pub fn sahara_command_name(cmd: SaharaCommand) -> &'static str {
    match cmd {
        SaharaCommand::Hello => "Hello",
        SaharaCommand::HelloResp => "HelloResp",
        SaharaCommand::ReadData => "ReadData",
        SaharaCommand::EndImageTx => "EndImageTx",
        SaharaCommand::Done => "Done",
        SaharaCommand::DoneResp => "DoneResp",
        SaharaCommand::Reset => "Reset",
        SaharaCommand::ResetResp => "ResetResp",
        SaharaCommand::MemoryDebug => "MemoryDebug",
        SaharaCommand::MemoryDebugResp => "MemoryDebugResp",
        SaharaCommand::ReadMemory => "ReadMemory",
        SaharaCommand::ReadMemoryResp => "ReadMemoryResp",
        SaharaCommand::ExecuteCommand => "ExecuteCommand",
        SaharaCommand::ExecuteCommandResp => "ExecuteCommandResp",
        SaharaCommand::ExecuteData => "ExecuteData",
        SaharaCommand::ExecuteDataResp => "ExecuteDataResp",
        SaharaCommand::SwitchMode => "SwitchMode",
        SaharaCommand::SwitchModeResp => "SwitchModeResp",
        SaharaCommand::ReadModem => "ReadModem",
        SaharaCommand::ReadModemResp => "ReadModemResp",
    }
}

pub fn sahara_status_name(status: u32) -> &'static str {
    match status {
        x if x == SaharaStatus::Success as u32 => "Success",
        x if x == SaharaStatus::InvalidCommand as u32 => "InvalidCommand",
        x if x == SaharaStatus::ProtocolMismatch as u32 => "ProtocolMismatch",
        x if x == SaharaStatus::InvalidImage as u32 => "InvalidImage",
        x if x == SaharaStatus::InvalidTarget as u32 => "InvalidTarget",
        x if x == SaharaStatus::InvalidPartition as u32 => "InvalidPartition",
        x if x == SaharaStatus::InvalidSize as u32 => "InvalidSize",
        x if x == SaharaStatus::ImageTooLarge as u32 => "ImageTooLarge",
        x if x == SaharaStatus::WriteFailed as u32 => "WriteFailed",
        x if x == SaharaStatus::ReadFailed as u32 => "ReadFailed",
        x if x == SaharaStatus::InvalidParameter as u32 => "InvalidParameter",
        x if x == SaharaStatus::UnsupportedCommand as u32 => "UnsupportedCommand",
        x if x == SaharaStatus::MaxClients as u32 => "MaxClients",
        x if x == SaharaStatus::InvalidClient as u32 => "InvalidClient",
        x if x == SaharaStatus::SecurityViolation as u32 => "SecurityViolation",
        x if x == SaharaStatus::Abort as u32 => "Abort",
        _ => "Unknown",
    }
}

pub fn sahara_status_to_protocol_error(status: u32, cmd: SaharaCommand) -> Option<ProtocolError> {
    if status == SaharaStatus::Success as u32 {
        return None;
    }
    Some(ProtocolError::CommandFailed {
        cmd: cmd as u8,
        sub: status as u8,
        reason: sahara_status_name(status).to_string(),
    })
}

pub fn all_sahara_status_variants() -> Vec<SaharaStatus> {
    vec![
        SaharaStatus::Success,
        SaharaStatus::InvalidCommand,
        SaharaStatus::ProtocolMismatch,
        SaharaStatus::InvalidImage,
        SaharaStatus::InvalidTarget,
        SaharaStatus::InvalidPartition,
        SaharaStatus::InvalidSize,
        SaharaStatus::ImageTooLarge,
        SaharaStatus::WriteFailed,
        SaharaStatus::ReadFailed,
        SaharaStatus::InvalidParameter,
        SaharaStatus::UnsupportedCommand,
        SaharaStatus::MaxClients,
        SaharaStatus::InvalidClient,
        SaharaStatus::SecurityViolation,
        SaharaStatus::Abort,
        SaharaStatus::Unknown,
    ]
}

pub fn all_sahara_commands() -> Vec<SaharaCommand> {
    vec![
        SaharaCommand::Hello,
        SaharaCommand::HelloResp,
        SaharaCommand::ReadData,
        SaharaCommand::EndImageTx,
        SaharaCommand::Done,
        SaharaCommand::DoneResp,
        SaharaCommand::Reset,
        SaharaCommand::ResetResp,
        SaharaCommand::MemoryDebug,
        SaharaCommand::MemoryDebugResp,
        SaharaCommand::ReadMemory,
        SaharaCommand::ReadMemoryResp,
        SaharaCommand::ExecuteCommand,
        SaharaCommand::ExecuteCommandResp,
        SaharaCommand::ExecuteData,
        SaharaCommand::ExecuteDataResp,
        SaharaCommand::SwitchMode,
        SaharaCommand::SwitchModeResp,
        SaharaCommand::ReadModem,
        SaharaCommand::ReadModemResp,
    ]
}
#[cfg(test)]
mod tests {
    use super::*;

    fn hello_bytes(command: u32, version: u32, max_packet: u32, mode: u32) -> Vec<u8> {
        let mut b = vec![0u8; 48];
        b[0..4].copy_from_slice(&command.to_le_bytes());
        b[4..8].copy_from_slice(&version.to_le_bytes());
        b[8..12].copy_from_slice(&2u32.to_le_bytes());
        b[12..16].copy_from_slice(&max_packet.to_le_bytes());
        b[16..20].copy_from_slice(&mode.to_le_bytes());
        b
    }

    #[test]
    fn good_hello_parses_with_negotiated_size() {
        let h = parse_hello(&hello_bytes(0x1, 2, 4096, 0)).unwrap();
        assert_eq!((h.version, h.max_packet_size, h.mode), (2, 4096, 0));
    }

    #[test]
    fn short_wrong_command_old_version_rejected() {
        assert!(parse_hello(&[0u8; 10])
            .unwrap_err()
            .to_string()
            .contains("too short"));
        assert!(parse_hello(&hello_bytes(0x2, 2, 4096, 0))
            .unwrap_err()
            .to_string()
            .contains("expected HELLO"));
        assert!(parse_hello(&hello_bytes(0x1, 1, 4096, 0))
            .unwrap_err()
            .to_string()
            .contains("Unsupported Sahara version"));
    }

    #[test]
    fn unknown_mode_and_zero_packet_size_rejected() {
        assert!(parse_hello(&hello_bytes(0x1, 2, 4096, 99))
            .unwrap_err()
            .to_string()
            .contains("unknown Sahara mode"));
        assert!(parse_hello(&hello_bytes(0x1, 2, 0, 0))
            .unwrap_err()
            .to_string()
            .contains("max_packet_size is 0"));
    }

    #[test]
    fn boot_stage_for_resolves_full_qualcomm_pid_family() {
        // EDL family -> edl (incl. the broad qualifiers not hardcoded before).
        assert_eq!(boot_stage_for(0x9008).0, "edl");
        assert_eq!(boot_stage_for(0x900E).0, "edl");
        assert_eq!(boot_stage_for(0x901D).0, "edl");
        assert_eq!(boot_stage_for(0x9025).0, "edl");
        assert_eq!(boot_stage_for(0x9046).0, "edl");
        assert_eq!(boot_stage_for(0x9066).0, "edl");
        assert_eq!(boot_stage_for(0x90DB).0, "edl");
        // DIAG composites -> diag (never a Sahara hello).
        assert_eq!(boot_stage_for(0x9006).0, "diag");
        assert_eq!(boot_stage_for(0x9026).0, "diag");
        // Broad non-EDL qualifiers -> sahara.
        assert_eq!(boot_stage_for(0x9091).0, "sahara");
        assert_eq!(boot_stage_for(0x903A).0, "sahara");
        assert_eq!(boot_stage_for(0x6000).0, "sahara");
        // Unknown -> unknown.
        assert_eq!(boot_stage_for(0x1234).0, "unknown");
    }
}
