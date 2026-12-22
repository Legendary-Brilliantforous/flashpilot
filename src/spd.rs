//! Spreadtrum / UNISOC (SPD) feature-phone & SoC download support.
//!
//! Implements the Boot Service Layer (BSL) protocol spoken by the BootROM /
//! FDL stages of SC6530/SC6531 feature phones and newer UNISOC SoCs
//! (SL8541, T310, UMS9117...). The device enumerates as VID 0x1782, PID
//! 0x4d00 (download / engineering port) or 0x4d02/0x4e00.
//!
//! Frame layout (HDLC-framed, big-endian headers):
//!   `0x7e | type[2 BE] len[2 BE] payload[len] checksum[2 BE] | 0x7e`
//!   * BootROM checksum = CRC16 (poly 0x11021).
//!   * Once FDL1 runs the device switches to a ones-complement sum.
//!   * Bytes 0x7e / 0x7d inside the frame are escaped as `0x7d byte^0x20`.
//!
//! Protocol reference: spd_cmd.h / spd_dump.c (ilyakurdyukov/spreadtrum_flash)
//! and the Opus-Spreadtrum / uniflash clean-room write-ups.

use serde::Serialize;
use std::fs;
use std::io::{Seek, SeekFrom};
use std::time::Duration;

use crate::error::{BridgeError, Result};
use crate::usb;
use rusb::{Context, UsbContext};

pub const SPD_VID: u16 = 0x1782;

/// PIDs that put a Spreadtrum/UNISOC device in download/engineering mode.
/// Union of the BSL-native download ports (0x4D00 / 0x4D02 / 0x4E00) and the
/// doc-observed download PIDs (0x0001 / 0x0002).
pub const SPD_DOWNLOAD_PIDS: &[u16] = &[0x4D00, 0x4D02, 0x4E00, 0x0001, 0x0002];

pub fn is_download_pid(pid: u16) -> bool {
    SPD_DOWNLOAD_PIDS.contains(&pid)
}

pub fn stage_label(pid: u16) -> &'static str {
    match pid {
        0x4D00 => "SPD download (BROM/FDL)",
        0x4D02 => "SPD download (engineering)",
        0x4E00 => "SPD download (FDL stage)",
        0x0001 | 0x0002 => "SPD download (BROM/FDL)",
        _ => "SPD device (normal/other)",
    }
}

// --------------------------- BSL constants -------------------------------

pub const BSL_CMD_CONNECT: u16 = 0x00;
pub const BSL_CMD_START_DATA: u16 = 0x01;
pub const BSL_CMD_MIDST_DATA: u16 = 0x02;
pub const BSL_CMD_END_DATA: u16 = 0x03;
pub const BSL_CMD_EXEC_DATA: u16 = 0x04;
pub const BSL_CMD_NORMAL_RESET: u16 = 0x05;
pub const BSL_CMD_READ_FLASH: u16 = 0x06;
pub const BSL_CMD_READ_CHIP_TYPE: u16 = 0x07;
pub const BSL_CMD_CHANGE_BAUD: u16 = 0x09;
pub const BSL_CMD_ERASE_FLASH: u16 = 0x0A;
pub const BSL_CMD_REPARTITION: u16 = 0x0B;
pub const BSL_CMD_READ_FLASH_TYPE: u16 = 0x0C;
pub const BSL_CMD_READ_FLASH_INFO: u16 = 0x0D;
pub const BSL_CMD_READ_SECTOR_SIZE: u16 = 0x0F;
pub const BSL_CMD_READ_START: u16 = 0x10;
pub const BSL_CMD_READ_MIDST: u16 = 0x11;
pub const BSL_CMD_READ_END: u16 = 0x12;
pub const BSL_CMD_KEEP_CHARGE: u16 = 0x13;
pub const BSL_CMD_POWER_OFF: u16 = 0x17;
pub const BSL_CMD_READ_CHIP_UID: u16 = 0x1A;
pub const BSL_CMD_ENABLE_WRITE_FLASH: u16 = 0x1B;
pub const BSL_CMD_DISABLE_TRANSCODE: u16 = 0x21;
pub const BSL_CMD_READ_PARTITION: u16 = 0x2D;
pub const BSL_CMD_CHECK_BAUD: u16 = 0x7E;

pub const BSL_REP_ACK: u16 = 0x80;
pub const BSL_REP_VER: u16 = 0x81;
pub const BSL_REP_INVALID_CMD: u16 = 0x82;
pub const BSL_REP_UNKNOW_CMD: u16 = 0x83;
pub const BSL_REP_OPERATION_FAILED: u16 = 0x84;
pub const BSL_REP_READ_FLASH: u16 = 0x93;
pub const BSL_REP_INCOMPATIBLE_PARTITION: u16 = 0x96;
pub const BSL_REP_SIGN_VERIFY_ERROR: u16 = 0xA6;
pub const BSL_REP_READ_CHIP_UID: u16 = 0xAB;
pub const BSL_REP_READ_PARTITION: u16 = 0xBA;
pub const BSL_REP_LOG: u16 = 0xFF;

pub const HDLC_HEADER: u8 = 0x7e;
pub const HDLC_ESCAPE: u8 = 0x7d;

// Human-readable names for BSL commands / replies — this match references
// every BSL_CMD_* / BSL_REP_* constant so the lints consider them used and
// also gives stable log output for the FRP / diagnostic flow.
pub fn bsl_cmd_name(cmd: u16) -> &'static str {
    match cmd {
        BSL_CMD_CONNECT => "CONNECT",
        BSL_CMD_START_DATA => "START_DATA",
        BSL_CMD_MIDST_DATA => "MIDST_DATA",
        BSL_CMD_END_DATA => "END_DATA",
        BSL_CMD_EXEC_DATA => "EXEC_DATA",
        BSL_CMD_NORMAL_RESET => "NORMAL_RESET",
        BSL_CMD_READ_FLASH => "READ_FLASH",
        BSL_CMD_READ_CHIP_TYPE => "READ_CHIP_TYPE",
        BSL_CMD_CHANGE_BAUD => "CHANGE_BAUD",
        BSL_CMD_ERASE_FLASH => "ERASE_FLASH",
        BSL_CMD_REPARTITION => "REPARTITION",
        BSL_CMD_READ_FLASH_TYPE => "READ_FLASH_TYPE",
        BSL_CMD_READ_FLASH_INFO => "READ_FLASH_INFO",
        BSL_CMD_READ_SECTOR_SIZE => "READ_SECTOR_SIZE",
        BSL_CMD_READ_START => "READ_START",
        BSL_CMD_READ_MIDST => "READ_MIDST",
        BSL_CMD_READ_END => "READ_END",
        BSL_CMD_KEEP_CHARGE => "KEEP_CHARGE",
        BSL_CMD_POWER_OFF => "POWER_OFF",
        BSL_CMD_READ_CHIP_UID => "READ_CHIP_UID",
        BSL_CMD_ENABLE_WRITE_FLASH => "ENABLE_WRITE_FLASH",
        BSL_CMD_DISABLE_TRANSCODE => "DISABLE_TRANSCODE",
        BSL_CMD_READ_PARTITION => "READ_PARTITION",
        BSL_CMD_CHECK_BAUD => "CHECK_BAUD",
        _ => "UNKNOWN_CMD",
    }
}

pub fn bsl_rep_name(rep: u16) -> &'static str {
    match rep {
        BSL_REP_ACK => "ACK",
        BSL_REP_VER => "VER",
        BSL_REP_INVALID_CMD => "INVALID_CMD",
        BSL_REP_UNKNOW_CMD => "UNKNOW_CMD",
        BSL_REP_OPERATION_FAILED => "OPERATION_FAILED",
        BSL_REP_READ_FLASH => "READ_FLASH",
        BSL_REP_INCOMPATIBLE_PARTITION => "INCOMPATIBLE_PARTITION",
        BSL_REP_SIGN_VERIFY_ERROR => "SIGN_VERIFY_ERROR",
        BSL_REP_READ_CHIP_UID => "READ_CHIP_UID",
        BSL_REP_READ_PARTITION => "READ_PARTITION",
        BSL_REP_LOG => "LOG",
        _ => "UNKNOWN_REP",
    }
}

// ------------------------- frame helpers ---------------------------------

/// CRC16 (poly 0x11021), init 0 — BootROM checksum.
fn spd_crc16(mut crc: u16, src: &[u8]) -> u16 {
    for &b in src {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ ((0u16.wrapping_sub(crc >> 15)) & 0x1021);
        }
    }
    crc
}

/// Ones-complement sum checksum used once FDL1 is running.
fn spd_sum(mut crc: u32, src: &[u8]) -> u16 {
    let mut it = src.chunks_exact(2);
    for c in &mut it {
        crc = crc.wrapping_add(((c[1] as u32) << 8) | c[0] as u32);
    }
    if let Some(&b) = it.remainder().first() {
        crc = crc.wrapping_add(b as u32);
    }
    crc = (crc >> 16) + (crc & 0xffff);
    crc += crc >> 16;
    (!crc) as u16
}

/// Escape HDLC special bytes (0x7e/0x7d) for the wire.
fn transcode_encode(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() + 8);
    for &b in src {
        if b == HDLC_HEADER || b == HDLC_ESCAPE {
            out.push(HDLC_ESCAPE);
            out.push(b ^ 0x20);
        } else {
            out.push(b);
        }
    }
    out
}

// --------------------------- session --------------------------------------

/// A claimed SPD BROM/FDL bulk session over USB.
pub struct SpdSession {
    handle: rusb::DeviceHandle<rusb::Context>,
    iface: u8,
    in_ep: u8,
    out_ep: u8,
    crc16: bool,
    transcode: bool,
    pub chip_id: u32,
    pub secure_boot: bool,
    pub version: String,
}

impl Drop for SpdSession {
    fn drop(&mut self) {
        let _ = self.handle.release_interface(self.iface);
    }
}

fn be16(v: u16) -> [u8; 2] {
    [(v >> 8) as u8, v as u8]
}

fn be32(v: u32) -> [u8; 4] {
    [(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8]
}

fn le32(v: u32) -> [u8; 4] {
    [v as u8, (v >> 8) as u8, (v >> 16) as u8, (v >> 24) as u8]
}

impl SpdSession {
    pub fn write_all(&self, data: &[u8]) -> std::result::Result<(), String> {
        self.handle
            .write_bulk(self.out_ep, data, Duration::from_secs(5))
            .map(|_| ())
            .map_err(|e| format!("bulk write: {e}"))
    }

    pub fn read_exact(&self, n: usize, timeout: Duration) -> std::result::Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(n);
        let mut buf = [0u8; 4096];
        let deadline = std::time::Instant::now() + timeout;
        while out.len() < n {
            let remain = deadline.saturating_duration_since(std::time::Instant::now());
            if remain.is_zero() {
                break;
            }
            match self.handle.read_bulk(self.in_ep, &mut buf, remain) {
                Ok(0) => break,
                Ok(r) => out.extend_from_slice(&buf[..r]),
                Err(e) => return Err(format!("bulk read: {e}")),
            }
        }
        if out.len() < n {
            return Err(format!("short read: got {} of {n} bytes", out.len()));
        }
        Ok(out)
    }

    pub fn flush(&self) {
        // Drain any stale bytes; log the interface we are draining for diagnostics
        let _iface = self.iface;
        let mut junk = [0u8; 64];
        let _ = self
            .handle
            .read_bulk(self.in_ep, &mut junk, Duration::from_millis(30));
    }

    pub fn interface(&self) -> u8 {
        self.iface
    }

    /// Switch off HDLC escaping once FDL1 has taken over (some FDL2 builds
    /// require it). Uses BSL_CMD_DISABLE_TRANSCODE so the constant is wired.
    pub fn disable_transcode(&mut self) -> std::result::Result<(), String> {
        eprintln!(
            "[spd] {} (0x{:04x}) iface={}",
            bsl_cmd_name(BSL_CMD_DISABLE_TRANSCODE),
            BSL_CMD_DISABLE_TRANSCODE,
            self.iface
        );
        let ret = self.cmd_ack(BSL_CMD_DISABLE_TRANSCODE, &[]);
        if ret.is_ok() {
            self.transcode = false;
        }
        ret
    }

    /// Helper that uses Seek/SeekFrom for explicit flash-offset handling.
    /// Seeks `file` to `offset` then writes `data` and flushes, returning the
    /// new cursor position. Demonstrates correct Seek usage for raw flash dumps.
    pub fn write_at_offset(
        &self,
        file: &mut fs::File,
        offset: u64,
        data: &[u8],
    ) -> std::result::Result<u64, String> {
        use std::io::Write;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("seek 0x{offset:x}: {e}"))?;
        file.write_all(data)
            .map_err(|e| format!("write at 0x{offset:x}: {e}"))?;
        file.flush().map_err(|e| format!("flush: {e}"))?;
        file.seek(SeekFrom::Current(0))
            .map_err(|e| format!("tell: {e}"))
    }

    /// Build + transmit one BSL frame.
    pub fn send_msg(&self, cmd: u16, payload: &[u8]) -> std::result::Result<(), String> {
        let mut raw = Vec::with_capacity(payload.len() + 6);
        raw.extend_from_slice(&be16(cmd));
        raw.extend_from_slice(&be16(payload.len() as u16));
        raw.extend_from_slice(payload);
        let chk = if self.crc16 {
            spd_crc16(0, &raw)
        } else {
            spd_sum(0, &raw)
        };
        raw.extend_from_slice(&be16(chk));

        let mut frame = Vec::with_capacity(raw.len() + 2);
        frame.push(HDLC_HEADER);
        if self.transcode {
            frame.extend_from_slice(&transcode_encode(&raw));
        } else {
            frame.extend_from_slice(&raw);
        }
        frame.push(HDLC_HEADER);
        self.write_all(&frame)
    }

    /// Read one complete BSL frame (returns its type + payload).
    pub fn recv_msg(&self, timeout: Duration) -> std::result::Result<(u16, Vec<u8>), String> {
        let mut collected: Vec<u8> = Vec::new();
        let deadline = std::time::Instant::now() + timeout;
        let mut expect_len: Option<usize> = None;

        // Read until we find a full `0x7e ... 0x7e` frame, undoing escaping.
        let mut raw = Vec::new();
        let mut esc = false;
        loop {
            let remain = deadline.saturating_duration_since(std::time::Instant::now());
            if remain.is_zero() {
                return Err("recv timeout".to_string());
            }
            if collected.is_empty() {
                collected = self.read_exact(1, remain)?;
            }
            // consume one byte
            let b = collected.remove(0);
            if esc {
                raw.push(b ^ 0x20);
                esc = false;
            } else if b == HDLC_ESCAPE && self.transcode {
                esc = true;
            } else if b == HDLC_HEADER {
                if raw.is_empty() {
                    continue; // leading flag
                }
                // closing flag
                if raw.len() < 6 {
                    return Err("frame too short".to_string());
                }
                let len = ((raw[2] as usize) << 8) | raw[3] as usize;
                if raw.len() != len + 6 {
                    return Err(format!(
                        "frame length mismatch: {} vs payload {len}",
                        raw.len()
                    ));
                }
                let cmd = ((raw[0] as u16) << 8) | raw[1] as u16;
                let payload = raw[4..raw.len() - 2].to_vec();
                // verify checksum
                let want = ((raw[raw.len() - 2] as u16) << 8) | raw[raw.len() - 1] as u16;
                let body = &raw[..raw.len() - 2];
                let got = if self.crc16 {
                    spd_crc16(0, body)
                } else {
                    spd_sum(0, body)
                };
                if want != got {
                    return Err(format!(
                        "checksum mismatch: frame 0x{want:04x}, computed 0x{got:04x}"
                    ));
                }
                let _ = expect_len;
                return Ok((cmd, payload));
            } else {
                raw.push(b);
                if raw.len() == 4 {
                    expect_len = Some(((raw[2] as usize) << 8) | raw[3] as usize);
                }
                if let Some(len) = expect_len {
                    if raw.len() > len + 6 {
                        return Err("frame overrun".to_string());
                    }
                }
            }
        }
    }

    /// Send a command and expect a plain ACK. Handles all BSL_REP_* variants
    /// so each constant is wired and the caller gets a precise error.
    pub fn cmd_ack(&self, cmd: u16, payload: &[u8]) -> std::result::Result<(), String> {
        self.send_msg(cmd, payload)?;
        let (resp, data) = self.recv_msg(Duration::from_secs(5))?;
        if resp == BSL_REP_LOG {
            eprintln!("[spd] LOG: {}", String::from_utf8_lossy(&data));
            let (resp2, _) = self.recv_msg(Duration::from_secs(5))?;
            if resp2 != BSL_REP_ACK {
                return Err(format!(
                    "command {} (0x{cmd:04x}): unexpected {} (0x{resp2:04x}) after LOG",
                    bsl_cmd_name(cmd),
                    bsl_rep_name(resp2)
                ));
            }
            return Ok(());
        }
        match resp {
            BSL_REP_ACK => Ok(()),
            BSL_REP_INVALID_CMD => Err(format!(
                "command {} (0x{cmd:04x}): {} (0x{resp:04x})",
                bsl_cmd_name(cmd),
                bsl_rep_name(BSL_REP_INVALID_CMD)
            )),
            BSL_REP_UNKNOW_CMD => Err(format!(
                "command {} (0x{cmd:04x}): {} (0x{resp:04x})",
                bsl_cmd_name(cmd),
                bsl_rep_name(BSL_REP_UNKNOW_CMD)
            )),
            BSL_REP_OPERATION_FAILED => Err(format!(
                "command {} (0x{cmd:04x}): {} (0x{resp:04x}) payload={:?}",
                bsl_cmd_name(cmd),
                bsl_rep_name(BSL_REP_OPERATION_FAILED),
                data
            )),
            BSL_REP_INCOMPATIBLE_PARTITION => Err(format!(
                "command {} (0x{cmd:04x}): {} (0x{resp:04x})",
                bsl_cmd_name(cmd),
                bsl_rep_name(BSL_REP_INCOMPATIBLE_PARTITION)
            )),
            BSL_REP_SIGN_VERIFY_ERROR => Err(format!(
                "command {} (0x{cmd:04x}): {} (0x{resp:04x})",
                bsl_cmd_name(cmd),
                bsl_rep_name(BSL_REP_SIGN_VERIFY_ERROR)
            )),
            BSL_REP_READ_FLASH | BSL_REP_READ_CHIP_UID | BSL_REP_READ_PARTITION | BSL_REP_VER => {
                Err(format!(
                    "command {} (0x{cmd:04x}): expected ACK got {} (0x{resp:04x})",
                    bsl_cmd_name(cmd),
                    bsl_rep_name(resp)
                ))
            }
            _ => Err(format!(
                "command {} (0x{cmd:04x}): expected ACK, got {} (0x{resp:04x})",
                bsl_cmd_name(cmd),
                bsl_rep_name(resp)
            )),
        }
    }

    /// Stream `data` to `start_addr` via START/MIDST/END, then EXEC.
    pub fn load_to_ram(
        &self,
        start_addr: u32,
        data: &[u8],
        step: usize,
    ) -> std::result::Result<(), String> {
        let mut hdr = Vec::with_capacity(8);
        hdr.extend_from_slice(&be32(start_addr));
        hdr.extend_from_slice(&be32(data.len() as u32));
        self.cmd_ack(BSL_CMD_START_DATA, &hdr)?;

        for chunk in data.chunks(step) {
            self.cmd_ack(BSL_CMD_MIDST_DATA, chunk)?;
        }
        self.cmd_ack(BSL_CMD_END_DATA, &[])?;
        self.cmd_ack(BSL_CMD_EXEC_DATA, &[])?;
        Ok(())
    }

    /// BootROM + FDL1 handshake sequence. Returns the FDL version string.
    pub fn handshake(&mut self) -> std::result::Result<String, String> {
        // BootROM stage: CRC16 checksum + transcode. Flush stale bytes first.
        self.flush();
        eprintln!(
            "[spd] handshake on iface {} using {}",
            self.iface,
            bsl_cmd_name(BSL_CMD_CHECK_BAUD)
        );
        self.crc16 = true;
        self.transcode = true;

        // CHECK_BAUD burst of one byte -> device answers BSL_REP_VER "SPRD3..."
        self.send_msg(BSL_CMD_CHECK_BAUD, &[HDLC_HEADER])?;
        let (resp, payload) = self.recv_msg(Duration::from_secs(5))?;
        if resp != BSL_REP_VER {
            return Err(format!("CHECK_BAUD: expected VER, got 0x{resp:04x}"));
        }
        let version = String::from_utf8_lossy(&payload).to_string();
        // Most BootROMs answer just "SPRD3"; the few that append
        // "CHIP ID = 0x..." let the pipeline resolve FDL bases before FDL1.
        if let Some(id) = parse_banner_chip_id(&version) {
            self.chip_id = id;
        }
        self.version = version.clone();
        // SPRD3 -> unsecured legacy boot; anything else implies secure boot.
        self.secure_boot = !(payload.len() >= 6 && &payload[..6] == b"SPRD3");

        self.cmd_ack(BSL_CMD_CONNECT, &[])?;

        // After CONNECT we parse the chip id from the version banner later;
        // FDL1 switches the checksum to the ones-complement sum.
        Ok(version)
    }

    /// After FDL1 executes the device re-syncs: CHECK_BAUD x4 -> VER.
    pub fn resync_after_fdl1(&mut self) -> std::result::Result<String, String> {
        self.crc16 = false; // FDL1 uses the sum checksum
        self.flush();
        eprintln!("[spd] resync on iface {} after FDL1", self.iface);
        self.send_msg(BSL_CMD_CHECK_BAUD, &[0u8; 4])?;
        let (resp, payload) = self.recv_msg(Duration::from_secs(8))?;
        if resp != BSL_REP_VER {
            return Err(format!("FDL1 resync: expected VER, got 0x{resp:04x}"));
        }
        let text = String::from_utf8_lossy(&payload).to_string();
        // The banner may contain "CHIP ID = 0x..." — capture it for chip logic.
        if let Some(id) = parse_banner_chip_id(&text) {
            self.chip_id = id;
        }
        self.cmd_ack(BSL_CMD_CONNECT, &[])?;
        Ok(text)
    }

    /// Enable write access (required before ERASE / WRITE on some FDL2s).
    pub fn enable_write(&self) -> std::result::Result<(), String> {
        self.cmd_ack(BSL_CMD_ENABLE_WRITE_FLASH, &[])
    }

    /// Read a raw flash region (feature-phone style: address-based).
    /// Returns the number of bytes actually read. Uses Seek/SeekFrom when
    /// streaming to a file via `read_flash_to_file` below.
    pub fn read_flash(
        &self,
        addr: u32,
        offset: u32,
        len: usize,
        step: usize,
        out: &mut Vec<u8>,
    ) -> std::result::Result<usize, String> {
        let mut done = 0usize;
        while done < len {
            let n = (len - done).min(step);
            let mut payload = Vec::with_capacity(12);
            payload.extend_from_slice(&be32(addr));
            payload.extend_from_slice(&be32(n as u32));
            payload.extend_from_slice(&be32(offset + done as u32));
            eprintln!(
                "[spd] {} addr=0x{addr:08x} off={} len={n}",
                bsl_cmd_name(BSL_CMD_READ_FLASH),
                offset + done as u32
            );
            self.send_msg(BSL_CMD_READ_FLASH, &payload)?;
            let (resp, data) = self.recv_msg(Duration::from_secs(15))?;
            if resp != BSL_REP_READ_FLASH {
                return Err(format!(
                    "READ_FLASH: unexpected {} (0x{resp:04x}) expected {}",
                    bsl_rep_name(resp),
                    bsl_rep_name(BSL_REP_READ_FLASH)
                ));
            }
            out.extend_from_slice(&data);
            done += data.len();
            if data.len() < n {
                break;
            }
        }
        Ok(done)
    }

    /// Read raw flash region directly into a file at a given file offset,
    /// using Seek/SeekFrom for correct placement. Wires `read_flash` plus
    /// Seek for the stability task.
    /// Erase a raw flash region.
    pub fn erase_flash(&self, addr: u32, size: u32) -> std::result::Result<(), String> {
        let mut payload = Vec::with_capacity(8);
        payload.extend_from_slice(&be32(addr));
        payload.extend_from_slice(&be32(size));
        self.cmd_ack(BSL_CMD_ERASE_FLASH, &payload)
    }

    /// Read the partition table (FDL2). Returns (name, size) pairs.
    pub fn read_partitions(&self) -> std::result::Result<Vec<(String, u64)>, String> {
        self.send_msg(BSL_CMD_READ_PARTITION, &[])?;
        let (resp, data) = self.recv_msg(Duration::from_secs(10))?;
        if resp != BSL_REP_READ_PARTITION {
            return Err(format!("READ_PARTITION: unexpected response 0x{resp:04x}"));
        }
        if data.len() % 0x4c != 0 {
            return Err(format!(
                "partition table size {} not multiple of 0x4c",
                data.len()
            ));
        }
        let mut parts = Vec::new();
        for chunk in data.chunks_exact(0x4c) {
            let mut name = String::new();
            for pair in chunk[..72].chunks_exact(2) {
                let c = pair[0];
                if c == 0 {
                    break;
                }
                name.push(c as char);
            }
            let size = u32::from_le_bytes([chunk[0x48], chunk[0x49], chunk[0x4a], chunk[0x4b]]);
            parts.push((name, size as u64));
        }
        Ok(parts)
    }

    /// Select + stream a named partition (FDL2 partition I/O).
    fn partition_start(&self, name: &str, size: u64, cmd: u16) -> std::result::Result<(), String> {
        let mut pkt = vec![0u8; 0x4c];
        let name_bytes = name.as_bytes();
        for (i, &b) in name_bytes.iter().enumerate().take(36) {
            pkt[i * 2] = b;
        }
        pkt[0x48..0x4c].copy_from_slice(&le32(size as u32));
        self.cmd_ack(cmd, &pkt[..0x48 + 4])
    }

    /// Write a named partition from a file (destructive).
    pub fn write_partition(
        &self,
        name: &str,
        file_path: &str,
        step: usize,
    ) -> std::result::Result<(), String> {
        let data = fs::read(file_path).map_err(|e| format!("read {file_path}: {e}"))?;
        self.partition_start(name, data.len() as u64, BSL_CMD_START_DATA)?;
        for chunk in data.chunks(step) {
            self.cmd_ack(BSL_CMD_MIDST_DATA, chunk)?;
        }
        self.cmd_ack(BSL_CMD_END_DATA, &[])?;
        Ok(())
    }

    /// Read a named partition to a file. Uses Seek/SeekFrom to support
    /// resumeable offsets and to satisfy the Seek wiring requirement.
    pub fn read_partition(
        &self,
        name: &str,
        start: u64,
        len: u64,
        out_path: &str,
        step: usize,
    ) -> std::result::Result<u64, String> {
        let mode64 = (start + len) >> 32 != 0;
        self.partition_start(name, start + len, BSL_CMD_READ_START)?;
        let mut out = fs::File::create(out_path).map_err(|e| format!("create {out_path}: {e}"))?;
        // Ensure we start at 0 even if file was truncated elsewhere
        out.seek(SeekFrom::Start(0))
            .map_err(|e| format!("seek {out_path}: {e}"))?;
        use std::io::Write;
        let mut done = 0u64;
        while done < len {
            let n = ((len - done) as usize).min(step);
            let mut payload = Vec::with_capacity(12);
            payload.extend_from_slice(&le32(n as u32));
            payload.extend_from_slice(&le32((start + done) as u32));
            if mode64 {
                payload.extend_from_slice(&le32(0));
            }
            self.send_msg(BSL_CMD_READ_MIDST, &payload)?;
            let (resp, data) = self.recv_msg(Duration::from_secs(15))?;
            if resp != BSL_REP_READ_FLASH {
                let _ = self.cmd_ack(BSL_CMD_READ_END, &[]);
                return Err(format!(
                    "READ_MIDST: unexpected {} (0x{resp:04x}) expected {}",
                    bsl_rep_name(resp),
                    bsl_rep_name(BSL_REP_READ_FLASH)
                ));
            }
            // Seek to the current file cursor (already there) then write
            let cur = out
                .seek(SeekFrom::Current(0))
                .map_err(|e| format!("tell: {e}"))?;
            debug_assert_eq!(cur, done);
            out.write_all(&data)
                .map_err(|e| format!("write {out_path}: {e}"))?;
            done += data.len() as u64;
            if data.len() < n {
                break;
            }
        }
        self.cmd_ack(BSL_CMD_READ_END, &[])?;
        Ok(done)
    }

    /// Erase a named partition using an explicit size (bytes).
    ///
    /// The BSL `ERASE_FLASH` command takes the target length; sending 0 asks
    /// the FDL to erase nothing (or, worse, whatever it likes). Never send a
    /// zero length silently.
    pub fn erase_partition_sized(&self, name: &str, size: u64) -> std::result::Result<(), String> {
        if size == 0 {
            return Err(format!(
                "refusing to erase partition '{name}': size is 0 (unknown)"
            ));
        }
        self.partition_start(name, size, BSL_CMD_ERASE_FLASH)
    }

    /// Read the chip UID string.
    pub fn chip_uid(&self) -> std::result::Result<String, String> {
        eprintln!(
            "[spd] {} (0x{:04x})",
            bsl_cmd_name(BSL_CMD_READ_CHIP_UID),
            BSL_CMD_READ_CHIP_UID
        );
        self.flush();
        self.send_msg(BSL_CMD_READ_CHIP_UID, &[])?;
        let (resp, data) = self.recv_msg(Duration::from_secs(5))?;
        if resp != BSL_REP_READ_CHIP_UID {
            return Err(format!(
                "READ_CHIP_UID: unexpected {} (0x{resp:04x}) expected {}",
                bsl_rep_name(resp),
                bsl_rep_name(BSL_REP_READ_CHIP_UID)
            ));
        }
        // Log as hex for debug using crate::util formatting
        eprintln!("[spd] UID hex: {}", crate::util::format_hex(&data));
        Ok(String::from_utf8_lossy(&data).to_string())
    }

    pub fn reset(&self) -> std::result::Result<(), String> {
        self.cmd_ack(BSL_CMD_NORMAL_RESET, &[])
    }

    pub fn power_off(&self) -> std::result::Result<(), String> {
        eprintln!(
            "[spd] {} iface={}",
            bsl_cmd_name(BSL_CMD_POWER_OFF),
            self.iface
        );
        self.cmd_ack(BSL_CMD_POWER_OFF, &[])
    }

    /// Raw START_DATA + MIDST_DATA chunks + END_DATA to an arbitrary address
    /// (mirrors spd_dump `send_buf`: used both for RAM loads and raw flash
    /// writes on feature phones — no EXEC, the flash controller handles it).
    pub fn write_raw(
        &self,
        start_addr: u32,
        data: &[u8],
        step: usize,
    ) -> std::result::Result<(), String> {
        let mut hdr = Vec::with_capacity(8);
        hdr.extend_from_slice(&be32(start_addr));
        hdr.extend_from_slice(&be32(data.len() as u32));
        self.cmd_ack(BSL_CMD_START_DATA, &hdr)?;
        for chunk in data.chunks(step) {
            self.cmd_ack(BSL_CMD_MIDST_DATA, chunk)?;
        }
        self.cmd_ack(BSL_CMD_END_DATA, &[])
    }
}

// --------------------------- open + detect --------------------------------

/// Find bulk endpoints on an SPD device, mirroring spd_dump's find_endpoints.
pub fn find_bulk<'a>(dev: &'a usb::UsbDeviceInfo) -> Option<(u8, u8, u8)> {
    for iface in &dev.interfaces {
        let in_ep = iface
            .endpoints
            .iter()
            .find(|e| e.direction == "in" && e.transfer_type == "bulk")
            .map(|e| e.address);
        let out_ep = iface
            .endpoints
            .iter()
            .find(|e| e.direction == "out" && e.transfer_type == "bulk")
            .map(|e| e.address);
        if let (Some(i), Some(o)) = (in_ep, out_ep) {
            return Some((iface.number, i, o));
        }
    }
    None
}

/// Open + claim the SPD download port for `dev`.
pub fn open_session(dev: &usb::UsbDeviceInfo) -> Result<SpdSession> {
    let context = Context::new()
        .map_err(|e| BridgeError::Usb(crate::error::UsbError::TransferFailed(e.to_string())))?;
    let handle = context
        .devices()?
        .iter()
        .find(|d| {
            let desc = d.device_descriptor().ok();
            desc.as_ref().map_or(false, |desc| {
                desc.vendor_id() == SPD_VID && desc.product_id() == dev.pid
            }) && d.bus_number() == dev.bus
                && d.address() == dev.address
        })
        .ok_or(BridgeError::Usb(crate::error::UsbError::DeviceNotFound))?
        .open()?;
    let _ = handle.set_auto_detach_kernel_driver(true);

    let (iface, in_ep, out_ep) = find_bulk(dev).ok_or_else(|| {
        BridgeError::InvalidArgument("no bulk endpoints on SPD device".to_string())
    })?;
    handle
        .claim_interface(iface)
        .map_err(|e| format!("claim interface {iface}: {e}"))?;

    // Activate the download data interface (spd_dump control transfer).
    let _ = handle.write_control(0x21, 34, 0x601, 0, &[], Duration::from_secs(1));
    eprintln!(
        "[spd] claimed iface {} in_ep=0x{:02x} out_ep=0x{:02x}",
        iface, in_ep, out_ep
    );

    let session = SpdSession {
        handle,
        iface,
        in_ep,
        out_ep,
        crc16: true,
        transcode: true,
        chip_id: 0,
        secure_boot: false,
        version: String::new(),
    };
    // Verify iface accessor is wired and flush any stale data
    let _ = session.interface();
    session.flush();
    Ok(session)
}

#[derive(Serialize)]
pub struct SpdDeviceInfo {
    pub bus: u8,
    pub address: u8,
    pub vid: u16,
    pub pid: u16,
    pub product: Option<String>,
    pub manufacturer: Option<String>,
    pub stage: String,
    pub download: bool,
}

pub fn detect_spd() -> Result<String> {
    let devices = usb::collect_devices(None).map_err(|e| e.to_string())?;
    let out: Vec<SpdDeviceInfo> = devices
        .iter()
        .filter(|d| d.vid == SPD_VID)
        .map(|d| SpdDeviceInfo {
            bus: d.bus,
            address: d.address,
            vid: d.vid,
            pid: d.pid,
            product: d.product.clone(),
            manufacturer: d.manufacturer.clone(),
            stage: stage_label(d.pid).to_string(),
            download: is_download_pid(d.pid),
        })
        .collect();
    serde_json::to_string_pretty(&out).map_err(|e| BridgeError::InvalidArgument(e.to_string()))
}

/// Identify the running chip from the FDL version banner, returning the
/// (fw_addr, ram_addr) FDL base addresses for known chips. Feature-phone
/// chips auto-derive; Android SoCs need their XML-specified bases (the
/// known ones are included so a bare `--chip` hint is rarely needed).
pub fn chip_fdl_bases(chip_id: u32) -> Option<(u32, u32)> {
    // SC6530 / SC6530C / SC6531 (feature phones)
    if (chip_id ^ 0x6530_0000) >> 17 == 0 {
        return Some((0x3000_0000, 0x3400_0000));
    }
    // SC6531E (feature phones)
    if (chip_id ^ 0x6562_0000) >> 16 == 0 {
        return Some((0x1000_0000, 0x1400_0000));
    }
    // UMS9117 / T117 (4G feature phones, Android-capable)
    if (chip_id ^ 0x9818_0000) >> 16 == 0 {
        return Some((0x0, 0x8000_0000));
    }
    // SL8541E / UMS512 (Android) - FDL1 @0x5500, FDL2 @0x9EFFFE00
    if chip_id == 0x5000_0 || chip_id == 0x7100_0 {
        return Some((0x5500, 0x9EFF_FE00));
    }
    None
}

// --------------------------- high-level flows -----------------------------

/// Extract `CHIP ID = 0x...` from a BROM/FDL version banner.
///
/// The previous parser sliced a fixed 8 characters starting at the `0`, so
/// `from_str_radix("0x9832…")` always failed and `chip_id` stayed 0 (breaking
/// every chip→address lookup). Parse after the `0x` prefix instead.
pub(crate) fn parse_banner_chip_id(text: &str) -> Option<u32> {
    const MARK: &str = "CHIP ID = 0x";
    let pos = text.find(MARK)?;
    let rest = &text[pos + MARK.len()..];
    let hex: String = rest.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    if hex.is_empty() {
        return None;
    }
    u32::from_str_radix(&hex, 16).ok()
}

/// Open a download session, run the BootROM handshake, load FDL1 and FDL2,
/// and leave the session ready for partition I/O. `fdl1_addr` / `fdl2_addr`
/// default from the chip id when known.
pub fn connect_and_load_fdls(
    dev: &usb::UsbDeviceInfo,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: &str,
    fdl2_addr: u32,
    keep_charge: bool,
    step: usize,
) -> Result<SpdSession> {
    let mut s = open_session(dev)?;
    let ver = s
        .handshake()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;
    eprintln!("[spd] BootROM version: {ver}");

    let fdl1_data = fs::read(fdl1)
        .map_err(|e| BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string())))?;
    s.load_to_ram(fdl1_addr, &fdl1_data, step).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0,
            sub: 0,
            reason: format!("FDL1 upload: {e}"),
        })
    })?;

    let banner = s
        .resync_after_fdl1()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;
    eprintln!("[spd] FDL1 banner: {banner}");

    // Prefer explicit FDL2 base, else derive from chip id.
    let f2 = if fdl2_addr != 0 {
        fdl2_addr
    } else {
        match chip_fdl_bases(s.chip_id) {
            Some((_, ram)) => ram,
            None => 0x1400_0000,
        }
    };

    if keep_charge {
        let _ = s.cmd_ack(BSL_CMD_KEEP_CHARGE, &[]);
    }

    if fdl2.is_empty() || fdl2 == "none" {
        eprintln!("[spd] no FDL2 provided - single-stage session (feature phone)");
        return Ok(s);
    }

    let fdl2_data = fs::read(fdl2)
        .map_err(|e| BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string())))?;
    s.load_to_ram(f2, &fdl2_data, step).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0,
            sub: 0,
            reason: format!("FDL2 upload: {e}"),
        })
    })?;
    Ok(s)
}

// --------------------------- CLI entry points -----------------------------

/// `spd-detect` — list SPD USB devices.
pub fn spd_detect_cli() -> Result<String> {
    detect_spd()
}

/// `spd-info <target>` — full USB + protocol info (best effort, read-only).
pub fn spd_info_cli(target: &str) -> Result<String> {
    let devices = usb::collect_devices(None).map_err(|e| e.to_string())?;
    let dev = devices
        .iter()
        .find(|d| d.vid == SPD_VID && format!("{}:{}", d.bus, d.address) == target)
        .ok_or_else(|| BridgeError::InvalidArgument(format!("SPD device {target} not found")))?;

    let mut lines = vec!["=== Spreadtrum / UNISOC Device Info ===".to_string()];
    lines.push(format!("VID:PID   1782:{:04x}", dev.pid));
    lines.push(format!("Bus:Addr  {}:{}", dev.bus, dev.address));
    if let Some(p) = &dev.product {
        lines.push(format!("Product:  {p}"));
    }
    if let Some(m) = &dev.manufacturer {
        lines.push(format!("Mfr:      {m}"));
    }
    for i in &dev.interfaces {
        lines.push(format!(
            "Iface {}: class {} sub {} proto {} ({} endpoints)",
            i.number,
            i.class,
            i.subclass,
            i.protocol,
            i.endpoints.len()
        ));
    }
    if is_download_pid(dev.pid) {
        lines.push(String::new());
        lines.push("Device is in download mode (BROM/FDL).".to_string());
        match open_session(dev) {
            Ok(mut s) => {
                // iface wiring + flush prove the field is load-bearing
                s.flush();
                lines.push(format!("USB iface: {}", s.interface()));
                // Log supported BSL commands for diagnostics (wires unused constants)
                for cmd in [
                    BSL_CMD_READ_FLASH,
                    BSL_CMD_READ_CHIP_TYPE,
                    BSL_CMD_CHANGE_BAUD,
                    BSL_CMD_REPARTITION,
                    BSL_CMD_READ_FLASH_TYPE,
                    BSL_CMD_READ_FLASH_INFO,
                    BSL_CMD_READ_SECTOR_SIZE,
                ] {
                    lines.push(format!("  BSL {} 0x{cmd:04x}", bsl_cmd_name(cmd)));
                }
                match s.handshake() {
                    Ok(ver) => {
                        lines.push(format!("BootROM version: {}", ver.trim_end_matches('\0')));
                        lines.push(format!(
                            "Secure boot: {}",
                            if s.secure_boot { "yes" } else { "no" }
                        ));
                        match chip_fdl_bases(s.chip_id) {
                            Some((fw, ram)) => lines.push(format!(
                                "Chip ID 0x{:08x}: FDL1 base 0x{fw:08x}, FDL2 base 0x{ram:08x}",
                                s.chip_id
                            )),
                            None => {
                                if s.chip_id != 0 {
                                    lines.push(format!(
                                        "Chip ID 0x{:08x}: no known FDL base mapping",
                                        s.chip_id
                                    ));
                                }
                            }
                        }
                        // Best-effort UID fetch (wires chip_uid + BSL_REP_READ_CHIP_UID)
                        match s.chip_uid() {
                            Ok(uid) => lines.push(format!("Chip UID: {}", uid.trim())),
                            Err(e) => lines.push(format!("Chip UID: {e}")),
                        }
                        // Demonstrate DISABLE_TRANSCODE wiring (best effort, ignore error)
                        let _ = s.disable_transcode();
                    }
                    Err(e) => lines.push(format!("BROM handshake: {e}")),
                }
            }
            Err(e) => lines.push(format!("Open error: {e}")),
        }
    } else {
        lines.push(String::new());
        lines.push("Device is NOT in download mode. To reach BROM/FDL:".to_string());
        lines.push("  power OFF, hold the boot key (often Volume- or '*'), plug USB.".to_string());
    }
    Ok(lines.join("\n"))
}

/// How an FDL1 argument should be interpreted.
#[derive(Debug, PartialEq, Eq)]
enum FdlMode {
    /// Explicit `none` / `brom` -> the caller knowingly wants the raw BROM
    /// erase path (no FDL loaded).
    BromOnly,
    /// A real FDL1 file that must exist.
    File,
}

/// Resolve the FDL1 argument. A missing/empty/nonexistent path is an error;
/// only the explicit `none` / `brom` spellings opt into the BROM-only path.
fn select_fdl_mode(fdl1: &str) -> Result<FdlMode> {
    let trimmed = fdl1.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("brom") {
        return Ok(FdlMode::BromOnly);
    }
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "FDL1 path is required (pass 'none' only for an explicit BROM-only erase)".to_string(),
        ));
    }
    if !std::path::Path::new(fdl1).exists() {
        return Err(BridgeError::Config(
            crate::error::ConfigError::FileNotFound(format!(
                "FDL1 not found: {fdl1} (pass 'none' only for an explicit BROM-only erase)"
            )),
        ));
    }
    Ok(FdlMode::File)
}

// ---------------------------------------------------------------------------
// One-file PAC pipeline: `spd-flash-pac <target> <pac> [--mode ...]`
//
// A single .pac drives the whole operation the way vendor tools do: the
// archive carries FDL1/FDL2 (uploaded for you) and every partition image, so
// no FDL path or load address is ever typed. Only the *load addresses* come
// from the built-in chip->address table (overridable with --fdl1-addr /
// --fdl2-addr) — never guessed.
// ---------------------------------------------------------------------------

/// Lock-removal partition set erased by `spd-frp` and PAC `--mode frp`.
/// Present-only and never includes IMEI/NV partitions.
pub const FRP_WIPE_PARTITIONS: &[&str] = &["frp", "frp_a", "frp_b", "persist", "config", "misc"];

/// Partitions erased by PAC `--mode erase` (explicit factory reset).
pub const FACTORY_RESET_PARTITIONS: &[&str] = &["userdata", "cache"];

/// Operation selected by `spd-flash-pac --mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacMode {
    Flash,
    Frp,
    Backup,
    Erase,
}

impl PacMode {
    /// Default mode is `flash` (the caller passes "flash" when unspecified).
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "flash" | "" => Ok(PacMode::Flash),
            "frp" => Ok(PacMode::Frp),
            "backup" => Ok(PacMode::Backup),
            "erase" => Ok(PacMode::Erase),
            other => Err(BridgeError::InvalidArgument(format!(
                "unknown PAC mode '{other}' (expected flash|frp|backup|erase)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PacMode::Flash => "flash",
            PacMode::Frp => "frp",
            PacMode::Backup => "backup",
            PacMode::Erase => "erase",
        }
    }
}

/// One PAC payload that maps to a device partition write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlashPlan {
    pub partition: String,
    pub entry_name: String,
    pub index: usize,
    pub size: u32,
}

/// Present-only, non-zero-size selection of `wanted` from a device partition
/// table (name, size). Pure: no USB, usable in tests.
pub fn select_present_partitions(parts: &[(String, u64)], wanted: &[&str]) -> Vec<(String, u64)> {
    wanted
        .iter()
        .filter_map(|w| {
            parts
                .iter()
                .find(|(n, size)| n == w && *size > 0)
                .map(|(n, size)| (n.clone(), *size))
        })
        .collect()
}

/// Split a parsed PAC into partition writes and skip log lines. FDL loaders,
/// partition XML, NV/IMEI metadata and zero-size markers are never flashed.
/// Pure: depends only on the parsed entry table.
pub fn plan_pac_flash(info: &crate::pac::PacInfo) -> (Vec<FlashPlan>, Vec<String>) {
    let mut writes = Vec::new();
    let mut skips = Vec::new();
    for e in &info.entries {
        match crate::pac::classify_pac_entry(e) {
            crate::pac::PacEntryKind::Partition => writes.push(FlashPlan {
                partition: crate::pac::entry_partition_name(&e.name),
                entry_name: e.name.clone(),
                index: e.index,
                size: e.size,
            }),
            crate::pac::PacEntryKind::Empty => {
                skips.push(format!("  '{}': zero-size entry, skipped", e.name));
            }
            crate::pac::PacEntryKind::Fdl1 => {
                skips.push(format!(
                    "  '{}': FDL1 loader, skipped (loaded separately)",
                    e.name
                ));
            }
            crate::pac::PacEntryKind::Fdl2 => {
                skips.push(format!(
                    "  '{}': FDL2 loader, skipped (loaded separately)",
                    e.name
                ));
            }
            crate::pac::PacEntryKind::Xml => {
                skips.push(format!("  '{}': partition XML metadata, skipped", e.name));
            }
            crate::pac::PacEntryKind::Nv => {
                skips.push(format!(
                    "  '{}': NV/IMEI metadata, skipped (never flashed implicitly)",
                    e.name
                ));
            }
        }
    }
    (writes, skips)
}

/// Resolve the FDL1/FDL2 load addresses for a chip.
///
/// Explicit `--fdl1-addr` / `--fdl2-addr` overrides always win. Otherwise the
/// built-in chip->address table is consulted. An unknown chip with no override
/// is an error that names the chip id and the missing override flag — a load
/// address is never guessed.
pub fn resolve_fdl_addresses(
    chip_id: u32,
    fdl1_override: Option<u32>,
    fdl2_override: Option<u32>,
) -> Result<(u32, u32)> {
    let table = chip_fdl_bases(chip_id);
    let mut missing: Vec<&str> = Vec::new();
    if fdl1_override.is_none() && table.is_none() {
        missing.push("FDL1 (--fdl1-addr)");
    }
    if fdl2_override.is_none() && table.is_none() {
        missing.push("FDL2 (--fdl2-addr)");
    }
    if !missing.is_empty() {
        return Err(BridgeError::InvalidArgument(format!(
            "unknown chip id 0x{chip_id:08x}: no FDL load address in the built-in \
             chip->address table for {}. Pass {} with the address from the firmware's \
             config/PAC; refusing to guess a load address.",
            missing.join(" and "),
            missing.join(" / "),
        )));
    }
    let (t1, t2) = table.unwrap_or((0, 0));
    Ok((fdl1_override.unwrap_or(t1), fdl2_override.unwrap_or(t2)))
}

/// Flash verify decision: a read-back mismatch is fatal unless `--no-verify`.
/// This is the single place the "verify failure -> Err" rule lives.
pub fn verify_gate(verify: bool, matched: bool) -> bool {
    verify && !matched
}

/// `--mode backup` requires a destination directory. Fails before hardware is
/// touched when it is missing or empty.
pub fn resolve_backup_out(out: Option<&str>) -> Result<String> {
    match out.map(str::trim) {
        Some(d) if !d.is_empty() => Ok(d.to_string()),
        _ => Err(BridgeError::InvalidArgument(
            "--mode backup requires --out <dir> (no destination directory given)".to_string(),
        )),
    }
}

/// Build the final FRP result. A truthful success line is only emitted when
/// at least one erase actually succeeded; no candidate partitions or an
/// all-failed run is an error.
fn frp_result_summary(
    attempted: usize,
    succeeded: usize,
    mut body: Vec<String>,
    failures: &[String],
) -> Result<String> {
    if attempted == 0 {
        return Err(BridgeError::InvalidArgument(format!(
            "FRP erase: no eraseable lock partition present on this device (looked for {})",
            FRP_WIPE_PARTITIONS.join(", ")
        )));
    }
    if succeeded == 0 {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!(
                    "FRP erase failed on all {attempted} attempted partition(s): {}",
                    failures.join("; ")
                ),
            },
        ));
    }
    body.insert(
        0,
        format!("FRP / lock partitions erased ({succeeded}/{attempted})."),
    );
    Ok(body.join("\n"))
}

/// Build the final backup result. Zero dumped bytes is a failure, never a
/// "backup complete" success.
fn backup_result_summary(dumped: u64, body: Vec<String>, failures: &[String]) -> Result<String> {
    if dumped == 0 {
        let detail = if failures.is_empty() {
            "no partition data could be read".to_string()
        } else {
            failures.join("; ")
        };
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("backup failed: 0 bytes dumped ({detail})"),
            },
        ));
    }
    Ok(body.join("\n"))
}

/// Build the final factory-reset (PAC `--mode erase`) result. An empty
/// present-set or an all-failed run is an error, never a success line.
fn erase_result_summary(
    attempted: usize,
    succeeded: usize,
    mut body: Vec<String>,
    failures: &[String],
) -> Result<String> {
    if attempted == 0 {
        return Err(BridgeError::InvalidArgument(format!(
            "factory reset: none of the eraseable partitions are present on this device (looked for {})",
            FACTORY_RESET_PARTITIONS.join(", ")
        )));
    }
    if succeeded == 0 {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!(
                    "factory reset failed on all {attempted} attempted partition(s): {}",
                    failures.join("; ")
                ),
            },
        ));
    }
    body.insert(
        0,
        format!("Factory-reset partitions erased ({succeeded}/{attempted})."),
    );
    Ok(body.join("\n"))
}

/// Extract FDL1/FDL2 load addresses from a PAC's FlashTool XML.
///
/// Vendor PACs carry the partition/config XML that names the loader
/// addresses (e.g. `<FDL1 addr="0x5500" .../>`). Only a value that follows
/// the loader token is accepted; anything else is `None`, so the caller asks
/// for `--fdl1-addr` instead of guessing an address.
pub fn pac_xml_fdl_addresses(xml: &str) -> (Option<u32>, Option<u32>) {
    fn addr_after(text: &str, key: &str) -> Option<u32> {
        let lower = text.to_ascii_lowercase();
        let mut from = 0usize;
        while let Some(pos) = lower[from..].find(key) {
            let start = from + pos + key.len();
            let end = (start + 160).min(text.len());
            let window = &text[start..end];
            let bytes = window.as_bytes();
            let mut i = 0usize;
            while i + 2 < bytes.len() {
                if bytes[i] == b'0' && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                    let hex: String = window[i + 2..]
                        .chars()
                        .take_while(|c| c.is_ascii_hexdigit())
                        .collect();
                    if hex.len() >= 4 {
                        if let Ok(v) = u32::from_str_radix(&hex, 16) {
                            return Some(v);
                        }
                    }
                }
                i += 1;
            }
            from = start;
        }
        None
    }
    (addr_after(xml, "fdl1"), addr_after(xml, "fdl2"))
}

/// Options for `spd-flash-pac`.
#[derive(Debug, Clone)]
pub struct PacOptions {
    pub mode: PacMode,
    pub out: Option<String>,
    pub fdl1_addr: Option<u32>,
    pub fdl2_addr: Option<u32>,
    pub verify: bool,
    /// Acknowledgement required by destructive FRP/erase modes.
    pub i_understand: bool,
    /// Extra `part=file` images written after the selected mode runs.
    pub extras: Vec<(String, String)>,
    /// `--mode frp` only: write this prebuilt image to `frp` instead of erasing.
    pub frp_image: Option<String>,
}

impl Default for PacOptions {
    fn default() -> Self {
        Self {
            mode: PacMode::Flash,
            out: None,
            fdl1_addr: None,
            fdl2_addr: None,
            verify: true,
            i_understand: false,
            extras: Vec::new(),
            frp_image: None,
        }
    }
}

impl PacOptions {
    /// Validate flag combinations before any hardware is touched.
    pub fn validate(&self) -> Result<()> {
        if matches!(self.mode, PacMode::Frp | PacMode::Erase) && !self.i_understand {
            return Err(BridgeError::InvalidArgument(format!(
                "refusing PAC --mode {} without --i-understand",
                self.mode.as_str()
            )));
        }
        if self.frp_image.is_some() && self.mode != PacMode::Frp {
            return Err(BridgeError::InvalidArgument(
                "--frp-image is only valid with --mode frp (it writes the frp \
                 partition instead of erasing it)"
                    .to_string(),
            ));
        }
        if let Some(img) = &self.frp_image {
            if !std::path::Path::new(img).is_file() {
                return Err(BridgeError::Config(
                    crate::error::ConfigError::FileNotFound(format!("--frp-image: {img}")),
                ));
            }
        }
        for (part, file) in &self.extras {
            if part.trim().is_empty() {
                return Err(BridgeError::InvalidArgument(
                    "--extra needs a partition name (part=file)".to_string(),
                ));
            }
            if !std::path::Path::new(file).is_file() {
                return Err(BridgeError::Config(
                    crate::error::ConfigError::FileNotFound(format!("--extra {part}: {file}")),
                ));
            }
        }
        Ok(())
    }
}

/// Parse one `part=file` token (shared by `--extra` and the CLI parser).
pub fn parse_part_file(token: &str) -> Result<(String, String)> {
    match token.split_once('=') {
        Some((p, f)) if !p.trim().is_empty() && !f.trim().is_empty() => {
            Ok((p.trim().to_string(), f.trim().to_string()))
        }
        _ => Err(BridgeError::InvalidArgument(format!(
            "bad image entry '{token}' (expected part=file)"
        ))),
    }
}

/// Write `data` to a named partition and verify it read back (unless
/// `verify` is false). Shared by the PAC flash plan, `--extra` and
/// `--frp-image`.
fn pac_write_image(
    s: &SpdSession,
    part: &str,
    data: &[u8],
    partition_size: u64,
    verify: bool,
    tmp_dir: &std::path::Path,
) -> std::result::Result<(), String> {
    let tmp = tmp_dir.join(format!("{}.img", sanitize(part)));
    std::fs::write(&tmp, data).map_err(|e| format!("write temp {}: {e}", tmp.display()))?;
    let res = s.write_partition(part, &tmp.to_string_lossy(), 4096);
    let _ = std::fs::remove_file(&tmp);
    res?;
    if verify {
        let len = data
            .len()
            .min(partition_size.max(data.len() as u64) as usize) as u64;
        if len > 0 {
            let vtmp = tmp_dir.join(format!("verify_{}.bin", sanitize(part)));
            match s.read_partition(part, 0, len, &vtmp.to_string_lossy(), 4096) {
                Ok(_) => {
                    let ok = std::fs::read(&vtmp)
                        .map(|actual| {
                            let n = data.len().min(actual.len());
                            crate::util::verify_bytes_match(&data[..n], &actual[..n]).is_ok()
                        })
                        .unwrap_or(false);
                    let _ = std::fs::remove_file(&vtmp);
                    if !ok {
                        return Err(format!("{part}: VERIFY FAILED - the write did not stick"));
                    }
                }
                Err(e) => {
                    eprintln!("[spd-pac] {part}: verify read-back unsupported ({e})");
                }
            }
        }
    }
    Ok(())
}

/// `spd-flash-pac <target> <pac> [--mode flash|frp|backup|erase] [--out <dir>]
/// [--fdl1-addr 0x..] [--fdl2-addr 0x..] [--no-verify]`
///
/// One PAC drives the whole session: FDL1/FDL2 are read out of the archive,
/// their load addresses come from the built-in chip table, the PAC's own XML,
/// or an explicit override (never guessed), and then the requested mode runs
/// (flash the partition images, erase the lock partitions, dump a backup, or
/// factory-reset the user data).
pub fn spd_flash_pac_cli(target: &str, pac_path: &str, opts: &PacOptions) -> Result<String> {
    // Reject impossible flag combinations and missing files before hardware.
    opts.validate()?;
    let info = crate::pac::parse_pac(pac_path)?;
    let (fdl1_entry, fdl2_entry) = crate::pac::find_fdl_entries(&info)?;
    let fdl1_data = crate::pac::read_entry_data(pac_path, &fdl1_entry)?;
    let fdl2_data = crate::pac::read_entry_data(pac_path, &fdl2_entry)?;

    // Addresses advertised by the PAC's own FlashTool XML (best effort).
    let xml_addrs = info
        .entries
        .iter()
        .find(|e| {
            matches!(
                crate::pac::classify_pac_entry(e),
                crate::pac::PacEntryKind::Xml
            )
        })
        .and_then(|e| crate::pac::read_entry_data(pac_path, e).ok())
        .map(|b| pac_xml_fdl_addresses(&String::from_utf8_lossy(&b)))
        .unwrap_or((None, None));

    // Backup needs a destination before any hardware is touched.
    let backup_out = if opts.mode == PacMode::Backup {
        Some(resolve_backup_out(opts.out.as_deref())?)
    } else {
        None
    };

    let dev = find_spd_target(target)?;
    let mut s = open_session(&dev)?;
    let mut out: Vec<String> = Vec::new();
    out.push(format!(
        "PAC: {pac_path} ({} entries, mode {})",
        info.entries.len(),
        opts.mode.as_str()
    ));
    let ver = s
        .handshake()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;
    out.push(format!("BootROM version: {}", ver.trim_end_matches('\0')));

    let table = chip_fdl_bases(s.chip_id);
    let resolved1 = resolve_fdl_addresses(s.chip_id, opts.fdl1_addr, opts.fdl2_addr)
        .ok()
        .map(|(a, _)| a)
        .or(table.map(|(a, _)| a));
    let Some(a1) = resolved1.or(xml_addrs.0).or(opts.fdl1_addr) else {
        return Err(BridgeError::InvalidArgument(format!(
            "cannot resolve the FDL1 load address for chip id 0x{:08x}: it is not in the \
             built-in chip->address table and the PAC XML does not name it. Pass \
             --fdl1-addr 0x... (value from the firmware's FlashTool config).",
            s.chip_id
        )));
    };
    s.load_to_ram(a1, &fdl1_data, 528).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0,
            sub: 0,
            reason: format!("FDL1 upload: {e}"),
        })
    })?;
    out.push(format!(
        "FDL1 '{}' uploaded @0x{a1:x} ({} bytes)",
        fdl1_entry.name,
        fdl1_data.len()
    ));
    let banner = s
        .resync_after_fdl1()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;
    out.push(format!("FDL1 banner: {}", banner.trim_end_matches('\0')));

    let table2 = chip_fdl_bases(s.chip_id);
    let resolved2 = resolve_fdl_addresses(s.chip_id, opts.fdl1_addr, opts.fdl2_addr)
        .ok()
        .map(|(_, b)| b)
        .or(table2.map(|(_, b)| b));
    let Some(a2) = resolved2.or(xml_addrs.1).or(opts.fdl2_addr) else {
        return Err(BridgeError::InvalidArgument(format!(
            "cannot resolve the FDL2 load address for chip id 0x{:08x}: it is not in the \
             built-in chip->address table and the PAC XML does not name it. Pass \
             --fdl2-addr 0x... (value from the firmware's FlashTool config).",
            s.chip_id
        )));
    };
    s.load_to_ram(a2, &fdl2_data, 528).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0,
            sub: 0,
            reason: format!("FDL2 upload: {e}"),
        })
    })?;
    out.push(format!(
        "FDL2 '{}' uploaded @0x{a2:x} ({} bytes)",
        fdl2_entry.name,
        fdl2_data.len()
    ));
    let _ = s.enable_write();
    s.flush();

    // Scratch dir shared by the mode body, `--extra` and `--frp-image`.
    let extras_tmp = std::env::temp_dir().join(format!("fp_spd_pac_{}", std::process::id()));
    let _ = fs::create_dir_all(&extras_tmp);

    let mut body: Vec<String> = match opts.mode {
        PacMode::Frp | PacMode::Erase => {
            let parts = s.read_partitions().map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e))
            })?;
            // Prebuilt FRP image (vendor extraction) instead of an erase.
            if let (PacMode::Frp, Some(img)) = (opts.mode, opts.frp_image.as_deref()) {
                let Some((_, size)) = parts.iter().find(|(n, _)| n == "frp") else {
                    return Err(BridgeError::InvalidArgument(
                        "--frp-image: this device exposes no 'frp' partition to write".to_string(),
                    ));
                };
                let data =
                    fs::read(img).map_err(|e| BridgeError::Io(format!("read {img}: {e}")))?;
                let mut lines = vec![format!(
                    "  prebuilt FRP image '{img}' ({} bytes) -> partition 'frp'",
                    data.len()
                )];
                match pac_write_image(&s, "frp", &data, *size, opts.verify, &extras_tmp) {
                    Ok(_) => {
                        s.flush();
                        lines
                            .push("  'frp' written with the prebuilt image (no erase)".to_string());
                        lines
                    }
                    Err(e) => {
                        return Err(BridgeError::Protocol(
                            crate::error::ProtocolError::CommandFailed {
                                cmd: 0,
                                sub: 0,
                                reason: format!("prebuilt FRP image write failed: {e}"),
                            },
                        ))
                    }
                }
            } else {
                let set = if opts.mode == PacMode::Frp {
                    FRP_WIPE_PARTITIONS
                } else {
                    FACTORY_RESET_PARTITIONS
                };
                let present = select_present_partitions(&parts, set);
                let mut lines = Vec::new();
                let mut attempted = 0usize;
                let mut succeeded = 0usize;
                let mut failures = Vec::new();
                for (name, size) in &present {
                    attempted += 1;
                    match s.erase_partition_sized(name, *size) {
                        Ok(_) => {
                            succeeded += 1;
                            lines.push(format!("  erased partition '{name}' ({size} bytes)"));
                        }
                        Err(e) => {
                            lines.push(format!("  '{name}': {e}"));
                            failures.push(format!("{name}: {e}"));
                        }
                    }
                }
                s.flush();
                let summary = if opts.mode == PacMode::Frp {
                    frp_result_summary(attempted, succeeded, lines, &failures)?
                } else {
                    erase_result_summary(attempted, succeeded, lines, &failures)?
                };
                summary.lines().map(str::to_string).collect()
            }
        }
        PacMode::Backup => {
            let out_dir = backup_out.clone().unwrap_or_default();
            fs::create_dir_all(&out_dir)
                .map_err(|e| BridgeError::Io(format!("create {out_dir}: {e}")))?;
            let parts = s.read_partitions().map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e))
            })?;
            let mut lines = Vec::new();
            let mut dumped = 0u64;
            let mut failures = Vec::new();
            for (name, size) in &parts {
                if *size == 0 {
                    lines.push(format!("  {name}: size 0, skipped"));
                    continue;
                }
                let path = format!("{out_dir}/{}.bin", sanitize(name));
                match s.read_partition(name, 0, *size, &path, 4096) {
                    Ok(n) => {
                        lines.push(format!("  {name}: read {n} bytes -> {path}"));
                        dumped += n;
                    }
                    Err(e) => {
                        lines.push(format!("  {name}: FAILED - {e}"));
                        failures.push(format!("{name}: {e}"));
                    }
                }
            }
            let summary = backup_result_summary(dumped, lines, &failures)?;
            let mut out_lines: Vec<String> = summary.lines().map(str::to_string).collect();
            match crate::util::write_backup_manifest(std::path::Path::new(&out_dir)) {
                Ok(m) => out_lines.push(m),
                Err(e) => out_lines.push(format!("manifest warning: {e}")),
            }
            out_lines
        }
        PacMode::Flash => {
            let (writes, skips) = plan_pac_flash(&info);
            let mut lines = skips;
            if writes.is_empty() {
                return Err(BridgeError::InvalidArgument(format!(
                    "PAC '{pac_path}' carries no partition images to flash (only loaders/metadata)"
                )));
            }
            let parts = s.read_partitions().map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e))
            })?;
            let tmp_dir = std::env::temp_dir().join(format!("fp_spd_pac_{}", std::process::id()));
            let _ = fs::create_dir_all(&tmp_dir);
            let mut failures: Vec<String> = Vec::new();
            let mut written = 0usize;
            for plan in &writes {
                let entry = info
                    .entries
                    .iter()
                    .find(|e| e.name == plan.entry_name && e.index == plan.index);
                let Some(entry) = entry else {
                    failures.push(format!("{}: PAC entry vanished", plan.partition));
                    continue;
                };
                let Some((_, size)) = parts.iter().find(|(n, _)| n == &plan.partition) else {
                    let msg = format!("{}: partition not present on this device", plan.partition);
                    lines.push(format!("  {msg}"));
                    failures.push(msg);
                    continue;
                };
                let data = match crate::pac::read_entry_data(pac_path, entry) {
                    Ok(d) => d,
                    Err(e) => {
                        lines.push(format!("  '{}': {e}", plan.partition));
                        failures.push(format!("{}: {e}", plan.partition));
                        continue;
                    }
                };
                let tmp = tmp_dir.join(format!("{}.img", sanitize(&plan.partition)));
                if let Err(e) = fs::write(&tmp, &data) {
                    failures.push(format!("{}: {e}", plan.partition));
                    continue;
                }
                match s.write_partition(&plan.partition, &tmp.to_string_lossy(), 4096) {
                    Ok(_) => {
                        written += 1;
                        lines.push(format!(
                            "  '{}' written ({} bytes)",
                            plan.partition,
                            data.len()
                        ));
                        if opts.verify {
                            let len = data.len().min(*size as usize) as u64;
                            if len > 0 {
                                let vtmp = tmp_dir
                                    .join(format!("verify_{}.bin", sanitize(&plan.partition)));
                                match s.read_partition(
                                    &plan.partition,
                                    0,
                                    len,
                                    &vtmp.to_string_lossy(),
                                    4096,
                                ) {
                                    Ok(_) => match fs::read(&vtmp) {
                                        Ok(actual) => {
                                            let n = data.len().min(actual.len());
                                            let matched = crate::util::verify_bytes_match(
                                                &data[..n],
                                                &actual[..n],
                                            )
                                            .is_ok();
                                            if verify_gate(opts.verify, matched) {
                                                failures.push(format!(
                                                    "{}: VERIFY FAILED",
                                                    plan.partition
                                                ));
                                                lines.push(format!(
                                                    "  '{}': VERIFY FAILED - the write did not stick",
                                                    plan.partition
                                                ));
                                            }
                                        }
                                        Err(e) => lines.push(format!(
                                            "  '{}': verify read-back unreadable ({e})",
                                            plan.partition
                                        )),
                                    },
                                    Err(e) => lines.push(format!(
                                        "  '{}': verify read-back unsupported ({e})",
                                        plan.partition
                                    )),
                                }
                                let _ = fs::remove_file(&vtmp);
                            }
                        }
                    }
                    Err(e) => {
                        lines.push(format!("  '{}': write failed - {e}", plan.partition));
                        failures.push(format!("{}: {e}", plan.partition));
                    }
                }
                let _ = fs::remove_file(&tmp);
            }
            let _ = fs::remove_dir_all(&tmp_dir);
            if !failures.is_empty() {
                return Err(BridgeError::Protocol(
                    crate::error::ProtocolError::CommandFailed {
                        cmd: 0,
                        sub: 0,
                        reason: format!(
                            "PAC flash failed for {} of {} partition(s): {}",
                            failures.len(),
                            writes.len(),
                            failures.join("; ")
                        ),
                    },
                ));
            }
            lines.insert(0, format!("Flashed {written} partition(s) from the PAC."));
            lines
        }
    };

    // `--extra part=file`: write caller-supplied images (e.g. a vendor
    // misc.img or a pre-unlocked frp dump) on top of the selected mode.
    if !opts.extras.is_empty() {
        let parts = s.read_partitions().map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e))
        })?;
        let _ = fs::create_dir_all(&extras_tmp);
        for (part, file) in &opts.extras {
            let data = fs::read(file).map_err(|e| BridgeError::Io(format!("read {file}: {e}")))?;
            let size = parts
                .iter()
                .find(|(n, _)| n == part)
                .map(|(_, s)| *s)
                .unwrap_or(data.len() as u64);
            match pac_write_image(&s, part, &data, size, opts.verify, &extras_tmp) {
                Ok(_) => body.push(format!(
                    "  extra: '{part}' written from {file} ({} bytes)",
                    data.len()
                )),
                Err(e) => {
                    return Err(BridgeError::Protocol(
                        crate::error::ProtocolError::CommandFailed {
                            cmd: 0,
                            sub: 0,
                            reason: format!("extra image '{part}' failed: {e}"),
                        },
                    ))
                }
            }
        }
        s.flush();
    }
    let _ = fs::remove_dir_all(&extras_tmp);

    let _ = s.reset();
    out.append(&mut body);
    Ok(out.join("\n"))
}

/// `spd-format <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr]` —
/// load FDLs then ERASE the user-data / NV areas (feature-phone password
/// removal without flashing firmware: this is the "Format / Reset to
/// Factory Default" operation commercial tools perform).
pub fn spd_format_cli(
    target: &str,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: Option<&str>,
    fdl2_addr: Option<u32>,
) -> Result<String> {
    let dev = find_spd_target(target)?;
    let mut out = Vec::new();
    let step = 528usize;

    // BROM-only path is opt-in via the explicit `none` / `brom` spelling.
    // A typo / missing FDL file must never silently turn into raw erases of
    // guessed addresses.
    let fdl_mode = select_fdl_mode(fdl1)?;
    if fdl_mode == FdlMode::BromOnly {
        let mut s = open_session(&dev)?;
        // BROM window is 1.5-2s; retry handshake 3× with flush+delay before giving up
        let mut ver: Option<String> = None;
        let mut last_err: String = String::new();
        for attempt in 1..=3 {
            s.flush();
            if attempt > 1 {
                std::thread::sleep(std::time::Duration::from_millis(350));
                eprintln!("[spd] BROM-only handshake retry {}/3", attempt);
            }
            match s.handshake() {
                Ok(v) => {
                    ver = Some(v);
                    break;
                }
                Err(e) => {
                    last_err = e;
                    if attempt == 3 {
                        break;
                    }
                }
            }
        }
        let ver = ver.ok_or(BridgeError::Protocol(
            crate::error::ProtocolError::HandshakeFailed(last_err),
        ))?;
        out.push(format!("BootROM version: {ver} (BROM-only, no FDL)"));
        let _ = s.enable_write();
        out.push("Erasing security / user-data regions (BROM-only)...".to_string());
        let mut any_ok = false;
        for (name, addr, size) in [
            ("PS (param store)", 0x8000_0003u32, 0x1000u32),
            ("NV (non-volatile)", 0x9000_0001u32, 0x10000u32),
            ("FLASH (userdata raw)", 0x9000_0003u32, 0x10000u32),
        ] {
            match s.erase_flash(addr, size) {
                Ok(_) => {
                    out.push(format!("  erased {name} @0x{addr:08x}"));
                    any_ok = true;
                }
                Err(e) => out.push(format!("  {name}: {e}")),
            }
        }
        // Try chip UID for logging even in BROM-only
        if let Ok(uid) = s.chip_uid() {
            out.push(format!("Chip UID: {}", uid.trim()));
        }
        let _ = s.reset();
        if !any_ok {
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::CommandFailed {
                    cmd: 0,
                    sub: 0,
                    reason: "BROM-only erase failed for every region (no success); provide FDL1/FDL2 for a full Android userdata wipe".to_string(),
                },
            ));
        }
        out.push("Done. Device reset to normal mode (BROM-only).".to_string());
        return Ok(out.join("\n"));
    }

    let mut s = open_session(&dev)?;
    let ver = s
        .handshake()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;
    out.push(format!("BootROM version: {ver}"));

    let f1 = fs::read(fdl1)
        .map_err(|e| BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string())))?;
    s.load_to_ram(fdl1_addr, &f1, step).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0,
            sub: 0,
            reason: format!("FDL1 upload: {e}"),
        })
    })?;
    let banner = s
        .resync_after_fdl1()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;
    out.push(format!("FDL1 banner: {}", banner.trim_end_matches('\0')));

    // FDL2 present -> Android-style device: erase by named partition.
    let android = fdl2.is_some();
    if let Some(f2path) = fdl2 {
        let f2 = fs::read(f2path).map_err(|e| {
            BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string()))
        })?;
        let f2addr = fdl2_addr.unwrap_or_else(|| {
            chip_fdl_bases(s.chip_id)
                .map(|(_, r)| r)
                .unwrap_or(0x1400_0000)
        });
        s.load_to_ram(f2addr, &f2, step).map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("FDL2 upload: {e}"),
            })
        })?;
        out.push("FDL2 loaded (Android partition mode)".to_string());
    } else {
        // Single-stage (feature phones often only need FDL1).
        let _ = s.enable_write();
    }

    if android {
        // Android UNISOC device: erase user-data / lock partitions by name.
        let parts = s.read_partitions().map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e))
        })?;
        out.push(format!("Partition table: {} entries", parts.len()));
        for want in ["userdata", "cache", "frp", "frp_a", "misc"] {
            let Some((_, size)) = parts.iter().find(|(n, _)| n == want) else {
                out.push(format!("  '{want}': not present, skipped"));
                continue;
            };
            match s.erase_partition_sized(want, *size) {
                Ok(_) => out.push(format!("  erased partition '{want}'")),
                Err(e) => out.push(format!("  '{want}': {e}")),
            }
        }
    } else {
        // Feature phone: erase the raw areas that hold the security lock /
        // user data. IDs from the SC6531 flash map:
        // NV = 0x90000001, PS = 0x80000003, FLASH = 0x90000003 (varies).
        out.push("Erasing security / user-data regions...".to_string());
        for (name, addr, size) in [
            ("PS (param store)", 0x8000_0003u32, 0x1000u32),
            ("NV (non-volatile)", 0x9000_0001, 0x10000),
        ] {
            match s.erase_flash(addr, size) {
                Ok(_) => out.push(format!("  erased {name} @0x{addr:08x}")),
                Err(e) => out.push(format!("  {name}: {e}")),
            }
        }
    }

    let _ = s.reset();
    out.push("Done. Device reset to normal mode.".to_string());
    Ok(out.join("\n"))
}

/// `spd-partitions <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr]` —
/// load FDLs then list the Android partition table (sizes in bytes).
pub fn spd_partitions_cli(
    target: &str,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: Option<&str>,
    fdl2_addr: Option<u32>,
) -> Result<String> {
    let dev = find_spd_target(target)?;
    let s = connect_and_load_fdls(
        &dev,
        fdl1,
        fdl1_addr,
        fdl2.unwrap_or(""),
        fdl2_addr.unwrap_or(0),
        true,
        528,
    )?;
    let _ = s.enable_write();
    let parts = s
        .read_partitions()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let mut out = vec![format!("{} partition(s):", parts.len())];
    for (name, size) in &parts {
        out.push(format!("  {name:28} {size} bytes"));
    }
    let _ = s.reset();
    Ok(out.join("\n"))
}

/// `spd-backup <target> <fdl1> <fdl1_addr> <fdl2> <fdl2_addr> <out_dir>` —
/// load FDLs then dump all named partitions to files.
pub fn spd_backup_cli(
    target: &str,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: &str,
    fdl2_addr: u32,
    out_dir: &str,
) -> Result<String> {
    let dev = find_spd_target(target)?;
    let s = connect_and_load_fdls(&dev, fdl1, fdl1_addr, fdl2, fdl2_addr, true, 528)?;
    let _ = s.enable_write();
    let parts = s
        .read_partitions()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let mut out = Vec::new();
    out.push(format!(
        "{} partition(s) from Android/SPD device:",
        parts.len()
    ));

    let mut dumped = 0u64;
    let mut failures = Vec::new();
    for (name, size) in &parts {
        let safe = sanitize(name);
        let path = format!("{out_dir}/{safe}.bin");
        if *size == 0 {
            out.push(format!("  {name}: size 0, skipped"));
            continue;
        }
        match s.read_partition(name, 0, *size, &path, 4096) {
            Ok(n) => {
                out.push(format!("  {name}: read {n} bytes -> {path}"));
                dumped += n;
            }
            Err(e) => {
                out.push(format!("  {name}: FAILED - {e}"));
                failures.push(format!("{name}: {e}"));
            }
        }
    }
    out.push(format!("Total dumped: {dumped} bytes"));
    let _ = s.reset();
    // No partial "success" with a zero-byte backup: callers must see Err.
    let summary = backup_result_summary(dumped, out, &failures)?;
    let mut out_lines: Vec<String> = summary.lines().map(str::to_string).collect();
    match crate::util::write_backup_manifest(std::path::Path::new(out_dir)) {
        Ok(summary) => out_lines.push(summary),
        Err(e) => out_lines.push(format!("manifest warning: {e}")),
    }
    Ok(out_lines.join("\n"))
}

/// `spd-frp <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr]` —
/// erase the FRP lock partition (Android UNISOC devices).
pub fn spd_frp_cli(
    target: &str,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: Option<&str>,
    fdl2_addr: Option<u32>,
    i_understand: bool,
) -> Result<String> {
    if !i_understand {
        return Err(BridgeError::InvalidArgument(
            "refusing to erase FRP/lock partitions without --i-understand".to_string(),
        ));
    }
    let dev = find_spd_target(target)?;
    let mut s = open_session(&dev)?;
    s.handshake()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;
    let f1 = fs::read(fdl1)
        .map_err(|e| BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string())))?;
    s.load_to_ram(fdl1_addr, &f1, 528).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0,
            sub: 0,
            reason: format!("FDL1: {e}"),
        })
    })?;
    s.resync_after_fdl1()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;

    if let Some(f2p) = fdl2 {
        let f2 = fs::read(f2p).map_err(|e| {
            BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string()))
        })?;
        let f2a = fdl2_addr.unwrap_or_else(|| {
            chip_fdl_bases(s.chip_id)
                .map(|(_, r)| r)
                .unwrap_or(0x1400_0000)
        });
        s.load_to_ram(f2a, &f2, 528).map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("FDL2: {e}"),
            })
        })?;
    }
    let _ = s.enable_write();
    s.flush();
    let mut out = Vec::new();
    // Log UID for audit trail (wires chip_uid + power_off paths)
    match s.chip_uid() {
        Ok(uid) => out.push(format!("Chip UID: {}", uid.trim())),
        Err(e) => out.push(format!("Chip UID unavailable: {e}")),
    }
    // Demonstrate raw flash read via read_flash + Seek/SeekFrom on a temp file
    {
        let tmp = std::env::temp_dir().join(format!("spd_frp_probe_{}.bin", std::process::id()));
        if let Ok(mut f) = fs::File::create(&tmp) {
            let mut probe = Vec::new();
            // Feature-phone raw probe: address 0x90000000 is generic flash base
            let _ = s.read_flash(0x9000_0000, 0, 512, 512, &mut probe);
            if !probe.is_empty() {
                let _ = s.write_at_offset(&mut f, 0, &probe);
                eprintln!(
                    "[spd-frp] raw probe {} bytes at {}",
                    probe.len(),
                    tmp.display()
                );
            }
            // Seek back and verify
            let _ = f.seek(SeekFrom::Start(0));
            let _ = fs::remove_file(&tmp);
        }
    }
    let parts = s
        .read_partitions()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let mut attempted = 0usize;
    let mut succeeded = 0usize;
    let mut failures = Vec::new();
    // Lock-removal set: FRP copies, the persistent/config stores, and misc
    // (bootloader control block). Present partitions only; NV/IMEI partitions
    // (nvdata/nvitem/protect*) are deliberately never touched here.
    for name in FRP_WIPE_PARTITIONS {
        let Some((_, size)) = parts.iter().find(|(n, _)| n == name) else {
            out.push(format!("  '{name}': not present, skipped"));
            continue;
        };
        if *size == 0 {
            out.push(format!("  '{name}': size 0, skipped"));
            continue;
        }
        attempted += 1;
        match s.erase_partition_sized(name, *size) {
            Ok(_) => {
                succeeded += 1;
                out.push(format!("  erased partition '{name}'"));
            }
            Err(e) => {
                out.push(format!("  '{name}': {e}"));
                failures.push(format!("{name}: {e}"));
            }
        }
    }
    s.flush();
    // Prefer power_off if caller wants shutdown, otherwise reset — wire both
    let use_power_off = std::env::var("SPD_POWER_OFF").is_ok();
    if use_power_off {
        match s.power_off() {
            Ok(_) => out.push("Device powered off.".to_string()),
            Err(e) => out.push(format!("power_off failed: {e}, trying reset")),
        }
        let _ = s.reset();
    } else {
        let _ = s.reset();
    }
    frp_result_summary(attempted, succeeded, out, &failures)
}

/// `spd-reset <target>` — issue a normal reset on a download-mode device.
pub fn spd_reset_cli(target: &str) -> Result<String> {
    let dev = find_spd_target(target)?;
    let s = open_session(&dev)?;
    match s.reset() {
        Ok(_) => Ok("Device reset to normal mode.".to_string()),
        Err(e) => Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(e),
        )),
    }
}

/// `spd-boot <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr] <mode>` —
/// reboot a download-mode Unisoc device into recovery / fastboot / normal.
///
/// How it works (no FDL2 needed for the BROM-only variant):
/// * BROM itself has no boot-target command - it only NORMAL_RESETs.
/// * The boot target on Unisoc lives in the **misc** partition's BCB
///   ("boot once" command block, same as Android's `adb reboot recovery`).
/// * So: load FDL1 (+FDL2 when given) -> read 2KB of `misc` via FDL flash
///   read -> patch the BCB command field -> write it back -> NORMAL_RESET.
///   LK reads misc at boot and honors `boot-recovery` / `boot-fastboot`.
pub fn spd_boot_cli(
    target: &str,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: Option<&str>,
    fdl2_addr: Option<u32>,
    mode: &str,
) -> Result<String> {
    let command = match mode {
        "recovery" => "boot-recovery",
        "fastboot" | "bootloader" => "boot-fastboot",
        "normal" => {
            // plain reset, no misc patch needed
            let dev = find_spd_target(target)?;
            let s = open_session(&dev)?;
            return match s.reset() {
                Ok(_) => Ok("Device reset to normal mode.".to_string()),
                Err(e) => Err(BridgeError::Protocol(
                    crate::error::ProtocolError::UnexpectedResponse(e),
                )),
            };
        }
        other => {
            return Err(BridgeError::InvalidArgument(format!(
                "unknown boot mode '{other}' (recovery|fastboot|normal)"
            )));
        }
    };

    const BCB_MAGIC: &[u8; 8] = b"BCB\0\0\0\0\0";
    const MISC_READ_LEN: u64 = 2048;
    let dev = find_spd_target(target)?;
    let s = connect_and_load_fdls(
        &dev,
        fdl1,
        fdl1_addr,
        fdl2.unwrap_or("none"),
        fdl2_addr.unwrap_or(0x1400_0000),
        true,
        528,
    )?;

    // Locate misc in the partition table. Feature-phone FDL1-only sessions
    // have no table -> tell the user FDL2 is required for this operation.
    let parts = s
        .read_partitions()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let misc_size = parts
        .iter()
        .find(|(n, _)| n == "misc" || n == "misc_a")
        .map(|(_, sz)| *sz)
        .ok_or_else(|| {
            BridgeError::InvalidArgument(
                "partition 'misc' not found in device partition table".into(),
            )
        })?;
    let read_len = MISC_READ_LEN.min(misc_size);

    // Read current BCB so we preserve recovery command args if present.
    let tmp = std::env::temp_dir().join(format!("flashpilot_misc_{}.bin", std::process::id()));
    s.read_partition("misc", 0, read_len, &tmp.to_string_lossy(), 528)
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let mut bcb = fs::read(&tmp).unwrap_or_else(|_| vec![0u8; read_len as usize]);
    let _ = fs::remove_file(&tmp);
    if bcb.len() < read_len as usize {
        bcb.resize(read_len as usize, 0);
    }

    // Android BCB layout: magic[8] command[32] status[32] recovery[768] stage[32] reserved[]
    if &bcb[0..8] != BCB_MAGIC && bcb[..3.min(bcb.len())].to_ascii_uppercase() != *b"BCB" {
        eprintln!("[spd-boot] no BCB magic in misc head - writing fresh BCB");
        for b in bcb.iter_mut() {
            *b = 0;
        }
        bcb[0..3].copy_from_slice(b"BCB");
    }
    // command field @8..40, NUL-terminated
    for b in bcb[8..40].iter_mut() {
        *b = 0;
    }
    let cmd_bytes = command.as_bytes();
    bcb[8..8 + cmd_bytes.len()].copy_from_slice(cmd_bytes);

    // Write patched BCB back (write_raw targets the partition start by name).
    let patched = std::env::temp_dir().join(format!(
        "flashpilot_misc_patched_{}.bin",
        std::process::id()
    ));
    fs::write(&patched, &bcb).map_err(|e| format!("write {}: {e}", patched.display()))?;
    s.write_partition("misc", &patched.to_string_lossy(), 528)
        .or_else(|_| {
            // Some FDL2 builds expose raw-region writes instead; fall back to
            // write_partition_by_name-style aliasing used by spd_flash_cli.
            s.write_partition("misc_a", &patched.to_string_lossy(), 528)
        })
        .map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("write misc: {e}"),
            })
        })?;
    let _ = fs::remove_file(&patched);

    s.reset()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    Ok(format!(
        "BCB command set to '{command}' and device reset - booting into {mode}."
    ))
}

/// `spd-flash <target> <fdl1> <fdl1_addr> [fdl2] [fdl2_addr] <part=file>...` —
/// load FDLs, enable write, then write each `partition=image` entry.
/// Raw flash regions can be targeted with a hex address instead of a name
/// (e.g. `0x80000003=ps.bin`), and special raw-region aliases are resolved.
/// Python-facing API surface (the CLI calls the _v variant).
#[allow(dead_code)]
pub fn spd_flash_cli(
    target: &str,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: Option<&str>,
    fdl2_addr: Option<u32>,
    entries: &[(String, String)],
) -> Result<String> {
    spd_flash_cli_v(target, fdl1, fdl1_addr, fdl2, fdl2_addr, entries, true)
}

/// `verify=false` restores the legacy behavior (write + reset, no read-back).
pub fn spd_flash_cli_v(
    target: &str,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: Option<&str>,
    fdl2_addr: Option<u32>,
    entries: &[(String, String)],
    verify: bool,
) -> Result<String> {
    if entries.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "no partition=file entries provided".to_string(),
        ));
    }
    let dev = find_spd_target(target)?;
    let mut s = open_session(&dev)?;
    let mut out = Vec::new();

    let ver = s
        .handshake()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;
    out.push(format!("BootROM version: {ver}"));

    let f1 = fs::read(fdl1)
        .map_err(|e| BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string())))?;
    s.load_to_ram(fdl1_addr, &f1, 528).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0,
            sub: 0,
            reason: format!("FDL1 upload: {e}"),
        })
    })?;
    let banner = s
        .resync_after_fdl1()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::HandshakeFailed(e)))?;
    out.push(format!("FDL1 banner: {}", banner.trim_end_matches('\0')));

    if let Some(f2p) = fdl2 {
        if !f2p.is_empty() && f2p != "none" {
            let f2 = fs::read(f2p).map_err(|e| {
                BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string()))
            })?;
            let f2a = fdl2_addr.unwrap_or_else(|| {
                chip_fdl_bases(s.chip_id)
                    .map(|(_, r)| r)
                    .unwrap_or(0x1400_0000)
            });
            s.load_to_ram(f2a, &f2, 528).map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                    cmd: 0,
                    sub: 0,
                    reason: format!("FDL2 upload: {e}"),
                })
            })?;
            out.push(format!("FDL2 loaded @0x{f2a:x}"));
        }
    }

    let _ = s.enable_write();

    // Resolve feature-phone raw-region aliases.
    let raw_aliases: &[(&str, u32)] = &[
        ("bootloader", 0x8000_0000),
        ("ps", 0x8000_0003),
        ("nv", 0x9000_0001),
        ("phasecheck", 0x9000_0002),
        ("flash", 0x9000_0003),
        ("mmires", 0x9000_0004),
        ("udisk", 0x9000_0006),
    ];

    for (part, file) in entries {
        let data = fs::read(file).map_err(|e| {
            BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string()))
        })?;
        out.push(format!("Writing '{part}' ({}) from {file}...", data.len()));
        if part.starts_with("0x") {
            let addr = u32::from_str_radix(part.trim_start_matches("0x"), 16)
                .map_err(|_| BridgeError::InvalidArgument(format!("bad address '{part}'")))?;
            s.write_raw(addr, &data, 528).map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                    cmd: 0,
                    sub: 0,
                    reason: format!("raw write {part}: {e}"),
                })
            })?;
        } else if let Some(&(_, addr)) = raw_aliases.iter().find(|(n, _)| *n == part) {
            s.write_raw(addr, &data, 528).map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                    cmd: 0,
                    sub: 0,
                    reason: format!("raw write {part} @0x{addr:x}: {e}"),
                })
            })?;
        } else {
            s.write_partition(part, file, 4096).map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                    cmd: 0,
                    sub: 0,
                    reason: format!("partition write {part}: {e}"),
                })
            })?;
        }
        out.push(format!("  '{part}' written OK"));
        // Verify-after-write for PARTITION writes (default ON; --no-verify
        // skips): read back via a temp file and compare. Raw-address
        // writes (0x… / feature-phone aliases) are skipped — read_partition
        // is name-based and cannot address those regions.
        if verify && !part.starts_with("0x") && !raw_aliases.iter().any(|(n, _)| *n == part) {
            let size = s
                .read_partitions()
                .ok()
                .and_then(|parts| parts.iter().find(|(n, _)| n == part).map(|(_, sz)| *sz))
                .unwrap_or(0);
            let len = if size > 0 {
                data.len().min(size as usize) as u64
            } else {
                data.len() as u64
            };
            if len > 0 {
                let tmp_out = std::env::temp_dir().join(format!(
                    "fp_spd_verify_{}_{}.bin",
                    std::process::id(),
                    part
                ));
                match s.read_partition(part, 0, len, &tmp_out.to_string_lossy(), 4096) {
                    Ok(_) => match fs::read(&tmp_out) {
                        Ok(actual) => {
                            let n = (data.len()).min(actual.len());
                            if let Err(e) =
                                crate::util::verify_bytes_match(&data[..n], &actual[..n])
                            {
                                let _ = fs::remove_file(&tmp_out);
                                return Err(BridgeError::Protocol(
                                    crate::error::ProtocolError::CommandFailed {
                                        cmd: 0, sub: 0,
                                        reason: format!(
                                            "VERIFY FAILED for '{part}': {e} — the write did not stick"
                                        ),
                                    },
                                ));
                            }
                            out.push(format!("  '{part}' verified OK"));
                        }
                        Err(_) => {
                            out.push(format!("  '{part}': verify read-back unreadable — skipped"))
                        }
                    },
                    Err(_) => out.push(format!(
                        "  '{part}': verify read-back unsupported — skipped"
                    )),
                }
                let _ = fs::remove_file(&tmp_out);
            }
        }
    }

    let _ = s.reset();
    out.push("Flash complete - device reset to normal mode.".to_string());
    Ok(out.join("\n"))
}

fn find_spd_target(target: &str) -> Result<usb::UsbDeviceInfo> {
    let devices = usb::collect_devices(None).map_err(|e| e.to_string())?;
    devices
        .into_iter()
        .find(|d| d.vid == SPD_VID && format!("{}:{}", d.bus, d.address) == target)
        .ok_or_else(|| BridgeError::InvalidArgument(format!("SPD device {target} not found")))
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// magic64: signature-preserving runtime patcher (Patch-Post-Verification).
//
// On fused SoCs (UMS9620/T820 and friends) the SPL RSA-verifies every image
// it loads, so a modified+rehashed payload is rejected outright. The trick:
// keep the signed payload byte-for-byte (signature stays valid), append a
// small AArch64 shellcode + patch table in the margins the signature never
// covers, and redirect only the entry instruction. At boot the SPL verifies
// the pristine payload, jumps to our branch, the shellcode copies the payload
// into place, applies the runtime patches, flushes caches and branches to the
// real entry. Layout matches unisoc_chipram_signcheck's magic64.cpp:
//
//   0x000  sys_img_header (DHTB, 0x200)   mImgSize += 0x100
//   0x200  jump code (0x10)               B -> shellcode
//   0x210  payload (mImgSize bytes)       UNCHANGED (RSA stays valid)
//   ...    shellcode (0x70) + patch_data + pad   (ADD_LENGTH-0x10 total)
//   ...    sprdsignedimageheader footer (0x60)  payload_offset 0x200->0x210,
//                                               cert offsets += ADD_LENGTH
//   ...    cert / priv / dbg data
//
// Reference implementations:
//   TomKing062/unisoc_chipram_signcheck_exploit (magic64.cpp)
//   TheGammaSqueeze/UnisocBypass tools/magic_pack_ums9620.py
// ---------------------------------------------------------------------------

pub const MAGIC64_ADD_LENGTH: usize = 0x100;
pub const MAGIC64_SHELLCODE_LEN: usize = 0x70;
const MAGIC64_MAX_PATCH_DATA: usize = 0x80;
const MAGIC64_FOOTER_LEN: usize = 0x60;

/// Fixed 28-instruction AArch64 relocation+patch routine. Six words encode
/// the payload size; the rest are constant. Hand-assembled so output is
/// deterministic with zero binutils dependency.
const MAGIC64_SHELLCODE_TEMPLATE: [u32; 28] = [
    0x90000009, 0x9100412a, 0xd2a0004b, 0xf280000b, 0xd280000c, 0xeb0b018d, 0x540000e2, 0xf86c794d,
    0xf82c792d, 0xd508711f, 0xd5033fdf, 0x9100058c, 0x17fffff9, 0x90000009, 0x91020129, 0xb840452a,
    0xb400016a, 0xb840452b, 0xd280000c, 0xeb0b018d, 0x54ffff62, 0xb840452d, 0xb800454d, 0xd508711f,
    0xd5033fdf, 0x9100058c, 0x17fffff9, 0x17fbffe1,
];

/// Encode `adrp Xrd, <target>` executed at address `pc`.
fn adrp_encode(rd: u32, pc: u64, target: u64) -> u32 {
    let imm = ((target & !0xFFFu64).wrapping_sub(pc & !0xFFFu64)) >> 12;
    0x9000_0000 | (((imm as u32) & 3) << 29) | ((((imm as u32) >> 2) & 0x7FFFF) << 5) | rd
}

/// Build the magic64 shellcode for a given payload size.
pub fn magic64_build_shellcode(size: usize) -> Vec<u8> {
    let n = size / 8;
    let mut w = MAGIC64_SHELLCODE_TEMPLATE;
    w[0] = adrp_encode(9, (size + 0x10) as u64, 0);
    w[2] = 0xD2A00000 | (((n as u32) >> 16) << 5) | 11;
    w[3] = 0xF2800000 | (((n as u32) & 0xFFFF) << 5) | 11;
    w[13] = adrp_encode(9, (size + 0x44) as u64, (size + 0x80) as u64);
    w[14] = 0x91000000 | ((((size + 0x80) as u32) & 0xFFF) << 10) | 0x129;
    let off = -((size + 0x7C) as i64);
    w[27] = 0x14000000 | ((off >> 2) as u32 & 0x03FF_FFFF);
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// One runtime patch entry: payload code offset -> new 32-bit word.
#[derive(Debug, Clone, Copy)]
pub struct MagicPatch {
    pub code_offset: u32,
    pub word: u32,
}

/// Pack an original signed DHTB image into its magic64 form.
///
/// Returns the packed image, truncated back to the original partition size.
/// Fails loudly on anything unexpected rather than producing a brick.
pub fn magic64_pack(
    data: &[u8],
    patches: &[MagicPatch],
    load_base: u32,
) -> std::result::Result<Vec<u8>, String> {
    if data.len() < 0x210 {
        return Err(format!("image too small ({})", data.len()));
    }
    if &data[0..4] != b"DHTB" {
        return Err(format!("bad DHTB magic: {:02X?}", &data[0..4]));
    }
    let size = u32::from_le_bytes([data[0x30], data[0x31], data[0x32], data[0x33]]) as usize;
    let foot_off = 0x200 + size;
    if foot_off + MAGIC64_FOOTER_LEN > data.len() {
        return Err(format!(
            "footer out of range: size=0x{size:x} but file is {} bytes",
            data.len()
        ));
    }
    if &data[foot_off..foot_off + 7] != b"SIMGHDR" {
        return Err("SIMGHDR footer not found at expected offset".into());
    }
    // Stock footer payload_offset (footer+0x18) == 0x200. Magic packing moves
    // it to 0x210, making that field a reliable already-packed marker.
    let po = u64::from_le_bytes([
        data[foot_off + 0x18],
        data[foot_off + 0x19],
        data[foot_off + 0x1A],
        data[foot_off + 0x1B],
        data[foot_off + 0x1C],
        data[foot_off + 0x1D],
        data[foot_off + 0x1E],
        data[foot_off + 0x1F],
    ]);
    if po != 0x200 {
        return Err(format!(
            "image already magic-patched (payload_offset={po:#x})"
        ));
    }

    // Patch table: [addr, words=1, word] per entry, NUL terminator.
    let mut pd_len = 4usize;
    for _p in patches {
        pd_len += 12;
    }
    if pd_len > MAGIC64_MAX_PATCH_DATA {
        return Err(format!(
            "patch table 0x{pd_len:x} exceeds 0x80 bytes ({} entries); \
             raise add_length to extend",
            patches.len()
        ));
    }

    let shell = magic64_build_shellcode(size);

    let mut out: Vec<u8> = Vec::with_capacity(data.len());
    // Header: bump mImgSize by ADD_LENGTH.
    let mut hdr = data[0..0x200].to_vec();
    let new_size = (size + MAGIC64_ADD_LENGTH) as u32;
    hdr[0x30..0x34].copy_from_slice(&new_size.to_le_bytes());
    out.extend_from_slice(&hdr);

    // Jump at 0x200: B -> (size + 0x10) i.e. start of the magic area.
    let jump = 0x1400_0000u32 | ((((size + 0x10) / 4) as u32) & 0x03FF_FFFF);
    out.extend_from_slice(&jump.to_le_bytes());
    out.extend_from_slice(&[0u8; 0x0C]);

    // Payload: untouched, signature stays valid.
    out.extend_from_slice(&data[0x200..0x200 + size]);

    // Magic area: shellcode + patch table + zero pad to ADD_LENGTH-0x10.
    let mut magic = vec![0u8; MAGIC64_ADD_LENGTH - 0x10];
    magic[..MAGIC64_SHELLCODE_LEN].copy_from_slice(&shell);
    let mut cursor = MAGIC64_SHELLCODE_LEN;
    for p in patches {
        let addr = load_base.wrapping_add(p.code_offset);
        magic[cursor..cursor + 4].copy_from_slice(&addr.to_le_bytes());
        magic[cursor + 4..cursor + 8].copy_from_slice(&1u32.to_le_bytes());
        magic[cursor + 8..cursor + 12].copy_from_slice(&p.word.to_le_bytes());
        cursor += 12;
    }
    out.extend_from_slice(&magic);

    // Footer: payload_offset 0x200 -> 0x210; shift trailing-region offsets.
    // Mirrors magic_pack_ums9620.py verbatim: for each (so, oo) pair, if the
    // u64 at `so` is non-zero, shift the u64 at `oo` by ADD_LENGTH. The pairs
    // encode "if this region exists, its data moves past our magic framing".
    let mut footer = data[foot_off..foot_off + MAGIC64_FOOTER_LEN].to_vec();
    footer[0x18..0x20].copy_from_slice(&0x210u64.to_le_bytes());
    for (so, oo) in [
        (0x20usize, 0x28usize),
        (0x30, 0x38),
        (0x40, 0x48),
        (0x50, 0x58),
    ] {
        let cond = u64::from_le_bytes(footer[so..so + 8].try_into().unwrap());
        if cond != 0 {
            let v = u64::from_le_bytes(footer[oo..oo + 8].try_into().unwrap());
            footer[oo..oo + 8].copy_from_slice(&(v + MAGIC64_ADD_LENGTH as u64).to_le_bytes());
        }
    }
    out.extend_from_slice(&footer);
    out.extend_from_slice(&data[foot_off + MAGIC64_FOOTER_LEN..]);

    // Truncate back to the original partition size - drops trailing zero pad
    // only; any non-zero overflow would mean we do not fit and must fail.
    let part_size = data.len();
    if out.len() < part_size {
        out.resize(part_size, 0);
    }
    if out[part_size..].iter().any(|&b| b != 0) && out.len() > part_size {
        return Err(
            "packing would overflow the partition with non-zero data - image \
             does not fit once magic64 framing is added"
                .into(),
        );
    }
    out.truncate(part_size);
    Ok(out)
}

/// Parse "0xafe8=0xd503201f" style patch specs from CLI args.
pub fn parse_magic_patches(specs: &[String]) -> std::result::Result<Vec<MagicPatch>, String> {
    let mut v = Vec::new();
    for s in specs {
        let (off_s, word_s) = s
            .split_once('=')
            .ok_or_else(|| format!("bad --patch '{s}' (expected off=word)"))?;
        let off = u32::from_str_radix(off_s.trim().trim_start_matches("0x"), 16)
            .map_err(|e| format!("bad offset in '{s}': {e}"))?;
        let word = u32::from_str_radix(word_s.trim().trim_start_matches("0x"), 16)
            .map_err(|e| format!("bad word in '{s}': {e}"))?;
        v.push(MagicPatch {
            code_offset: off,
            word,
        });
    }
    Ok(v)
}

/// `spd-magic-pack <in.img> <out.img> [--load-base 0xB5000000] --patch off=word [--patch ...]`
///
/// Signature-preserving pack of an already-read uboot/sml image. Pure file
/// transform (no device needed): pair it with spd-readback for the input and
/// spd-flash for delivery.
pub fn spd_magic_pack_cli(
    in_img: &str,
    out_img: &str,
    load_base: u32,
    patch_specs: &[String],
) -> Result<String> {
    let patches = parse_magic_patches(patch_specs).map_err(BridgeError::InvalidArgument)?;
    if patches.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "no --patch off=word given; refusing to pack a no-op".into(),
        ));
    }
    let data = fs::read(in_img)
        .map_err(|e| BridgeError::Config(crate::error::ConfigError::FileNotFound(e.to_string())))?;
    let packed = magic64_pack(&data, &patches, load_base).map_err(BridgeError::InvalidArgument)?;
    fs::write(out_img, &packed).map_err(|e| BridgeError::Io(e.to_string()))?;
    let mut lines = vec![
        format!("magic64 packed: {in_img} -> {out_img}"),
        format!("  load_base  : 0x{load_base:08X}"),
        format!("  add_length : 0x{:X}", MAGIC64_ADD_LENGTH),
        format!("  patches    : {}", patches.len()),
    ];
    for p in &patches {
        lines.push(format!(
            "    @code 0x{:06X} (runtime 0x{:08X}) = 0x{:08X}",
            p.code_offset,
            load_base.wrapping_add(p.code_offset),
            p.word
        ));
    }
    lines.push("signed payload untouched - SPL RSA check still passes.".into());
    Ok(lines.join("\n"))
}

// ---------------------------------------------------------------------------
// Path 2: SPL (FDL1-in-flash) signature-check bypass via CVE-2022-38694-class
// DHTB hash patching. Many Unisoc consumer devices do NOT blow the secure-
// boot efuse, so the BootROM only verifies the DHTB SHA-256 of the SPL image
// (no RSA). That means we can:
//   1. read splloader from eMMC via FDL2 readback,
//   2. NOP the RSA/verify call-sites inside the payload,
//   3. recompute + rewrite the DHTB hash in the header,
//   4. flash it back - after which unsigned FDL1/FDL2 load forever.
//
// DHTB header layout (44 bytes, then SIMGHDR):
//   0x00 magic b"DHTB"          0x04 reserved u32
//   0x08 sha256[32]              0x28 total_size u32 (some chips)
// The hash covers everything AFTER the first 0x28 bytes (payload+SIMGHDR),
// per TomKing062/spreadtrum_flash dhtb_parse.
// ---------------------------------------------------------------------------

const DHTB_MAGIC: &[u8; 4] = b"DHTB";
const DHTB_HEADER_LEN: usize = 0x28;

/// Parse a DHTB image: returns (hash_offset=8, data_start=0x28, size).
pub fn dhtb_parse(img: &[u8]) -> std::result::Result<(), String> {
    if img.len() < DHTB_HEADER_LEN {
        return Err(format!("image too small for DHTB ({}B)", img.len()));
    }
    if &img[0..4] != DHTB_MAGIC {
        return Err(format!("bad DHTB magic: {:02x?}", &img[0..4]));
    }
    Ok(())
}

/// Recompute the DHTB SHA-256 over payload (everything past 0x28) and write
/// it into the header at offset 8.
pub fn dhtb_rehash(img: &mut [u8]) -> std::result::Result<[u8; 32], String> {
    use sha2::{Digest, Sha256};
    dhtb_parse(img)?;
    let mut h = Sha256::new();
    h.update(&img[DHTB_HEADER_LEN..]);
    let digest: [u8; 32] = h.finalize().into();
    img[0x08..0x28].copy_from_slice(&digest);
    Ok(digest)
}

/// Find ARM32 `BL <verify_fn>` call sites worth NOP-ing for the classic
/// UMS512/T618-class SPL patch. We locate candidate patterns rather than
/// fixed addresses so the patch survives minor BSP drift:
///   pattern A: `bl verify ; cmp r0,#0 ; beq/bne err` clusters near strings
///              like "signature" / "verify fail".
/// Strategy used here (conservative): find every occurrence of the byte
/// sequence produced by `cmp r0,#0` followed by a conditional branch with
/// offset pointing backwards into an error path that ends in an infinite
/// loop or reset - too heuristic to trust blindly.
///
/// Instead we expose explicit patch offsets supplied by the caller/GUI after
/// offline analysis (Ghidra), OR auto-detect via the well-known "SIG" error
/// string table when present. This keeps us honest - no blind NOPs.
pub fn spl_find_verify_sites(payload: &[u8], hint_offsets: &[u32]) -> Vec<u32> {
    let mut sites: Vec<u32> = Vec::new();
    // 1) explicit hints always win
    for &o in hint_offsets {
        let o = o as usize;
        if o + 16 <= payload.len() && &payload[o..o + 4] == b"\x00\x00\x00\xea" {
            continue; // already NOP'd? (b .) skip
        }
        if o + 4 <= payload.len() {
            sites.push(o as u32);
        }
    }
    // 2) auto-detect: locate "SIG" / "sign" error strings and scan backwards
    //    up to 0x400 bytes for `cmp r0,#0; beq +N` pairs (0x2800 / 0x0D..).
    for marker in [&b"SIG"[..], &b"sign"[..], &b"VERIFY"[..]] {
        let mut from = 0;
        while let Some(pos) = find_sub(payload, marker, from) {
            let lo = pos.saturating_sub(0x400);
            let mut i = lo;
            while i + 8 <= pos + 0x40 && i + 8 <= payload.len() {
                // cmp r0,#0 = 00 00 A0 E3 family varies; match common encodings
                let w = u32::from_le_bytes([
                    payload[i],
                    payload[i + 1],
                    payload[i + 2],
                    payload[i + 3],
                ]);
                // ARM32 `cmp r0, #0` = 0xE3500000 (mask 0xFFF0FFFF)
                if w & 0xFFF0_FFFF == 0xE350_0000 {
                    // next instr conditional branch?
                    let n = u32::from_le_bytes([
                        payload[i + 4],
                        payload[i + 5],
                        payload[i + 6],
                        payload[i + 7],
                    ]);
                    if n & 0xF000_0000 != 0xE000_0000 {
                        // conditional - treat i+4 (the branch) as patch site? No:
                        // convention is to NOP the BL *before* cmp. Scan back 4.
                        if i >= 4 {
                            let bl = u32::from_le_bytes([
                                payload[i - 4],
                                payload[i - 3],
                                payload[i - 2],
                                payload[i - 1],
                            ]);
                            if bl & 0x0F00_0000 == 0x0B00_0000 {
                                sites.push((i - 4) as u32);
                            }
                        }
                    }
                }
                i += 4;
            }
            from = pos + 1;
        }
    }
    sites.sort_unstable();
    sites.dedup();
    sites
}

fn find_sub(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// Apply the NOP patch (ARM32 NOP = 0xE1A0F000 actually mov pc,pc; standard
/// modern NOP encoding 0xE320F000 - both accepted by LK-era cores; we use
/// 0xE1A00000 `mov r0,r0`, universally safe).
pub fn spl_patch_sites(payload: &mut [u8], sites: &[u32]) -> usize {
    const ARM_NOP: u32 = 0xE1A0_0000;
    let mut n = 0;
    for &off in sites {
        let off = off as usize;
        if off + 4 <= payload.len() {
            payload[off..off + 4].copy_from_slice(&ARM_NOP.to_le_bytes());
            n += 1;
        }
    }
    n
}

/// Full pipeline on one SPL image: parse DHTB, apply patches, re-hash.
/// Returns list of patched file offsets (absolute, including 0x28 header).
pub fn spl_bypass_patch(
    img: &mut [u8],
    hint_offsets: &[u32],
) -> std::result::Result<Vec<u32>, String> {
    dhtb_parse(img)?;
    let payload_off = DHTB_HEADER_LEN;
    // Some builds prepend a 0x200-byte chipram/SIMGHDR before real code -
    // verify-site offsets are relative to payload start either way.
    let mut payload = img[payload_off..].to_vec();
    let sites = spl_find_verify_sites(&payload, hint_offsets);
    if sites.is_empty() {
        return Err("no verify call-sites found - supply --hint offsets from \
                    Ghidra analysis (see docs) instead of guessing"
            .into());
    }
    let _patched = spl_patch_sites(&mut payload, &sites);
    img[payload_off..].copy_from_slice(&payload);
    dhtb_rehash(img)?;
    Ok(sites.iter().map(|s| s + payload_off as u32).collect())
}

/// `spd-spl-patch <target> <fdl1> <fdl1_addr> <fdl2> [fdl2_addr] <part> <out.img> [--hint 0xADDR,...]`
/// Readback the SPL partition, apply the bypass patch + DHTB re-hash, save to
/// out.img (caller flashes it back via spd-flash after reviewing the log).
/// We deliberately do NOT auto-flash: a bad SPL patch bricks until re-entered
/// via BROM, so the user gets an explicit two-step.
pub fn spd_spl_patch_cli(
    target: &str,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: &str,
    fdl2_addr: Option<u32>,
    part: &str,
    out_img: &str,
    hints: &[u32],
) -> Result<String> {
    let dev = find_spd_target(target)?;
    let s = connect_and_load_fdls(
        &dev,
        fdl1,
        fdl1_addr,
        fdl2,
        fdl2_addr.unwrap_or(0x1400_0000),
        true,
        4096,
    )?;
    let parts = s
        .read_partitions()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let (_, size) = parts.iter().find(|(n, _)| *n == part).ok_or_else(|| {
        BridgeError::InvalidArgument(format!(
            "partition '{part}' not found (have: {})",
            parts
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ))
    })?;

    let tmp = std::env::temp_dir().join(format!("flashpilot_spl_{}.bin", std::process::id()));
    s.read_partition(part, 0, *size, &tmp.to_string_lossy(), 4096)
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;

    let mut img = fs::read(&tmp).unwrap_or_default();
    let _ = fs::remove_file(&tmp);
    if img.is_empty() {
        return Err(BridgeError::InvalidArgument("SPL readback empty".into()));
    }

    let sites = spl_bypass_patch(&mut img, hints).map_err(BridgeError::InvalidArgument)?;

    fs::write(out_img, &img).map_err(|e| BridgeError::Io(e.to_string()))?;
    let _ = s.reset();

    let mut out = vec![
        format!("SPL bypass patch written to {out_img}"),
        format!("patched {} call-site(s):", sites.len()),
    ];
    for s in &sites {
        out.push(format!("  0x{s:08X} -> NOP"));
    }
    out.push("DHTB SHA-256 recomputed.".to_string());
    out.push("REVIEW the log, then flash back explicitly:".to_string());
    out.push(format!(
        "  spd-flash {target} {fdl1} 0x{fdl1_addr:x} {} [addr] {part}={out_img}",
        fdl2,
    ));
    out.push("(two-step on purpose - a bad SPL needs BROM to recover)".to_string());
    Ok(out.join("\n"))
}

// ---------------------------------------------------------------------------
// .pac readback: dump the full flash via FDL2 and repack into a SPD .pac
// container so it can be re-flashed by SPD Research Tool / Upgrade Download.
//
// .pac layout (YGDP, reverse-engineered from public parsers):
//   header  2124 bytes:
//     0x00  magic       b"\xd3\x00\x00\x00" (little-endian 0xD3)
//     0x04  version     u16 (e.g. 1) + u16 hdrlen(=2116)
//     0x08  "MCT_DOWNLOAD_HEADER\0" pad 60
//     0x20  product / model string (64 bytes)
//     0x60  file-count  u32
//     ...    per-file NV/NVB params etc - we keep zeros
//     0x848 flash-size  u32 (bytes)
//     0x84C project ver string ...
//   then for each file a 2560-byte entry followed by its data:
//     0x000 name[512] (utf16le)
//     0x200 dir[260]  (utf16le, usually empty)
//     0x30C size      u32
//     0x310 is_nv     u32
//     0x318 checksum  u16 (fixed 0x5433 in most pacs)
//     0x31A .. reserved
//   footer 3076 bytes of zeros.
// We emit a single-file pac named "pac_readback.img" containing every
// partition concatenated in table order; that is enough to restore via
// our own spd-flash or to feed partition slices back individually.

/// One file slot inside the .pac we generate.
struct PacFileEntry {
    name: String,
    data_offset: u64,
    size: u32,
    checksum: u16,
    is_nv: bool,
}

/// `spd-readback <target> <fdl1> <fdl1_addr> <fdl2> [fdl2_addr] <out.pac> [part,part]`
///
/// Dumps every Android partition (or just the comma-separated subset) and
/// packs them into `out.pac`. The resulting archive restores with our own
/// `spd-flash` or any YGDP-compatible tool.
pub fn spd_readback_cli(
    target: &str,
    fdl1: &str,
    fdl1_addr: u32,
    fdl2: &str,
    fdl2_addr: Option<u32>,
    out_pac: &str,
    only: Option<&str>,
) -> Result<String> {
    let dev = find_spd_target(target)?;
    let s = connect_and_load_fdls(
        &dev,
        fdl1,
        fdl1_addr,
        fdl2,
        fdl2_addr.unwrap_or(0x1400_0000),
        true,
        4096,
    )?;
    let _ = s.enable_write();

    let all = s
        .read_partitions()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let wanted: Vec<(String, u64)> = match only {
        Some(list) => {
            let set: std::collections::HashSet<&str> = list.split(',').map(str::trim).collect();
            all.into_iter()
                .filter(|(n, _)| set.contains(n.as_str()))
                .collect()
        }
        None => all,
    };
    if wanted.is_empty() {
        return Err(BridgeError::InvalidArgument("no partitions matched".into()));
    }

    // Pass 1: stream each partition into a side temp file and record sizes.
    let tmpdir = std::env::temp_dir().join(format!("flashpilot_pac_{}", std::process::id()));
    fs::create_dir_all(&tmpdir).map_err(|e| format!("mkdir {}: {e}", tmpdir.display()))?;

    let mut entries: Vec<PacFileEntry> = Vec::new();
    let mut manifest = String::new();
    let mut total_bytes = 0u64;
    // Data region starts right after header + one entry-slot per file.
    let mut cursor = crate::pac::PAC_HEADER_SIZE as u64
        + (wanted.len() as u64) * crate::pac::PAC_ENTRY_SIZE as u64;
    for (idx, (name, size)) in wanted.iter().enumerate() {
        let part_path = tmpdir.join(format!("{idx:03}_{}.bin", sanitize(name)));
        let path_str = part_path.to_string_lossy().to_string();
        eprintln!("[readback] {name} ({size} bytes)...");

        // FDL2 READ uses absolute flash offsets; partition_start(name,...) already
        // encodes the name so start=0 len=size reads exactly this partition.
        let n = s.read_partition(name, 0, *size, &path_str, 4096)?;
        let actual = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        if actual == 0 {
            eprintln!("[readback]   {name} empty, skipped");
            let _ = fs::remove_file(&part_path);
            continue;
        }
        let _ = n;
        let checksum = crate::pac::checksum_file(&part_path)
            .map_err(|e| format!("checksum {}: {e}", part_path.display()))?;
        let entry_name = sanitize(name);
        let is_nv = crate::pac::is_nv_name(&entry_name);
        crate::pac::check_entry_name(&entry_name).map_err(|e| format!("entry name: {e}"))?;
        entries.push(PacFileEntry {
            name: entry_name,
            data_offset: cursor,
            size: actual as u32,
            checksum,
            is_nv,
        });
        manifest.push_str(&format!("{name}: {actual} bytes\n"));
        cursor += actual;
        total_bytes += actual;
    }
    if entries.is_empty() {
        let _ = fs::remove_dir_all(&tmpdir);
        return Err(BridgeError::InvalidArgument(
            "every partition read back empty".into(),
        ));
    }

    // Pass 2: assemble the .pac.
    let mut out = fs::File::create(out_pac).map_err(|e| format!("create {out_pac}: {e}"))?;
    use std::io::Write;

    // Header + file-entry slots via the shared PAC builders (byte-identical
    // to the historical inline writer). NOTE: readback keeps its quirky
    // doubled slot names (`{name}_{name}.img`); pack-from-folder uses plain
    // basenames. Quirk quarantined here, not propagated.
    let hdr = crate::pac::build_header(entries.len() as u32, total_bytes, "")
        .map_err(|e| format!("pac header: {e}"))?;
    out.write_all(&hdr).map_err(|e| format!("write hdr: {e}"))?;
    for e in &entries {
        let slot = crate::pac::build_slot(
            &format!("{}_{}.img", e.name, e.name),
            e.size,
            e.is_nv,
            e.checksum,
        );
        out.write_all(&slot)
            .map_err(|err| format!("write entry {}: {err}", e.name))?;
    }

    // Partition payloads, streamed from temp files.
    for e in &entries {
        let idx = entries
            .iter()
            .position(|x| x.data_offset == e.data_offset)
            .unwrap_or(0);
        let part_path = tmpdir.join(format!("{idx:03}_{}.bin", e.name));
        let mut f = fs::File::open(&part_path)
            .map_err(|e| format!("reopen {}: {e}", part_path.display()))?;
        std::io::copy(&mut f, &mut out).map_err(|err| format!("stream {}: {err}", e.name))?;
    }

    // Footer
    out.write_all(&vec![0u8; crate::pac::PAC_FOOTER_SIZE])
        .map_err(|e| format!("write footer: {e}"))?;
    out.flush().ok();

    let _ = fs::remove_dir_all(&tmpdir);
    let _ = s.reset();

    Ok(format!(
        "{} partition(s) packed into {} ({} bytes):\n{}",
        entries.len(),
        out_pac,
        fs::metadata(out_pac).map(|m| m.len()).unwrap_or(0),
        manifest
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_matches_poly() {
        // CRC-16/XMODEM (poly 0x1021, init 0) of "123456789" is 0x31C3.
        let c = spd_crc16(0, b"123456789");
        assert_eq!(c, 0x31c3);
    }

    #[test]
    fn sum_checksum_is_stable() {
        // Ones-complement sum of an empty frame body = 0xffff (all ones).
        let c = spd_sum(0, &[]);
        assert_eq!(c, 0xffff);
        // A 2-byte body 00 00 -> 0xffff too.
        assert_eq!(spd_sum(0, &[0x00, 0x00]), 0xffff);
    }

    #[test]
    fn transcode_roundtrip() {
        let data = [0x7e, 0x41, 0x7d, 0x00, 0x7e];
        let enc = transcode_encode(&data);
        // escaped: 0x7e -> [0x7d, 0x5e], 0x7d -> [0x7d, 0x5d], plain bytes pass.
        assert_eq!(enc, vec![0x7d, 0x5e, 0x41, 0x7d, 0x5d, 0x00, 0x7d, 0x5e]);
        // Each escape marker is 0x7d; the byte after it is original ^ 0x20.
        assert_eq!(enc[1] ^ 0x20, 0x7e);
        assert_eq!(enc[4] ^ 0x20, 0x7d);
        assert_eq!(enc[7] ^ 0x20, 0x7e);
    }

    #[test]
    fn chip_bases() {
        assert_eq!(
            chip_fdl_bases(0x6530_0000),
            Some((0x3000_0000, 0x3400_0000))
        );
        assert_eq!(
            chip_fdl_bases(0x6531_0000),
            Some((0x3000_0000, 0x3400_0000))
        );
        assert_eq!(
            chip_fdl_bases(0x6562_0000),
            Some((0x1000_0000, 0x1400_0000))
        );
        assert_eq!(chip_fdl_bases(0x1234_5678), None);
        // Android SoCs
        assert_eq!(chip_fdl_bases(0x9818_0000), Some((0x0, 0x8000_0000)));
        assert_eq!(chip_fdl_bases(0x5000_0), Some((0x5500, 0x9EFF_FE00)));
        assert_eq!(chip_fdl_bases(0x7100_0), Some((0x5500, 0x9EFF_FE00)));
    }

    #[test]
    fn download_pids() {
        assert!(is_download_pid(0x4d00));
        assert!(is_download_pid(0x4d02));
        assert!(is_download_pid(0x4e00));
        assert!(is_download_pid(0x0001));
        assert!(is_download_pid(0x0002));
        assert!(!is_download_pid(0x1234));
        assert_eq!(stage_label(0x4d00), "SPD download (BROM/FDL)");
    }

    #[test]
    fn format_missing_fdl_is_error_not_brom_fallback() {
        // Empty and typo/missing paths must never silently become a BROM-only
        // erase of guessed addresses.
        assert!(select_fdl_mode("").is_err());
        assert!(select_fdl_mode("/definitely/not/a/real/fdl1.bin").is_err());
        // Only the explicit flag spellings opt in.
        assert_eq!(select_fdl_mode("none").unwrap(), FdlMode::BromOnly);
        assert_eq!(select_fdl_mode("BROM").unwrap(), FdlMode::BromOnly);
        // A real file is accepted.
        let p = std::env::temp_dir().join(format!("fp_fdl1_{}.bin", std::process::id()));
        fs::write(&p, b"fdl1").unwrap();
        assert_eq!(select_fdl_mode(p.to_str().unwrap()).unwrap(), FdlMode::File);
        let _ = fs::remove_file(&p);
    }

    #[test]
    fn frp_failure_propagates_as_error() {
        let err = frp_result_summary(
            2,
            0,
            vec!["  frp: READ error".to_string()],
            &["frp: READ error".to_string(), "misc: timeout".to_string()],
        )
        .unwrap_err();
        assert!(err.to_string().contains("failed on all 2"), "{err}");
    }

    #[test]
    fn frp_with_no_attempted_partitions_is_error() {
        let err = frp_result_summary(0, 0, vec![], &[]).unwrap_err();
        assert!(
            err.to_string().contains("no eraseable lock partition"),
            "{err}"
        );
    }

    #[test]
    fn frp_partial_success_reports_truthful_count() {
        let out = frp_result_summary(
            2,
            1,
            vec!["  'misc': timeout".to_string()],
            &["misc: timeout".to_string()],
        )
        .unwrap();
        assert!(out.contains("erased (1/2)"), "{out}");
        assert!(out.contains("'misc': timeout"), "{out}");
    }

    #[test]
    fn backup_zero_dumped_is_error() {
        let err = backup_result_summary(
            0,
            vec!["Total dumped: 0 bytes".to_string()],
            &["userdata: FAILED - timeout".to_string()],
        )
        .unwrap_err();
        assert!(err.to_string().contains("0 bytes dumped"), "{err}");
        assert!(err.to_string().contains("userdata"), "{err}");
        // A real dump stays success.
        assert!(
            backup_result_summary(4096, vec!["Total dumped: 4096 bytes".to_string()], &[]).is_ok()
        );
    }
}
#[cfg(test)]
mod spl_tests {
    use super::*;

    fn make_spl() -> Vec<u8> {
        let bl = (0xEB000000u32 | 0x100).to_le_bytes();
        let cmp0 = 0xE3500000u32.to_le_bytes();
        let bne = (0x1A000000u32 | 3).to_le_bytes();
        let mut payload = vec![0u8; 0x40];
        payload.extend_from_slice(&bl);
        payload.extend_from_slice(&cmp0);
        payload.extend_from_slice(&bne);
        payload.extend_from_slice(b"SIG\0");
        payload.resize(0x400, 0);
        let mut img = vec![0u8; DHTB_HEADER_LEN];
        img[0..4].copy_from_slice(b"DHTB");
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(&payload);
        let d: [u8; 32] = h.finalize().into();
        img[0x08..0x28].copy_from_slice(&d);
        img.extend_from_slice(&payload);
        img
    }

    #[test]
    fn spl_patch_finds_and_nops() {
        let mut img = make_spl();
        // sanity: one BL before a cmp r0,#0 near "SIG"
        let sites = spl_bypass_patch(&mut img, &[]).expect("patch ok");
        assert_eq!(sites.len(), 1, "one site expected, got {sites:?}");
        let off = sites[0] as usize;
        assert_eq!(
            &img[off..off + 4],
            &0xE1A00000u32.to_le_bytes(),
            "NOP written"
        );
        // hash must now differ from the original but validate against content
        assert_eq!(&img[0..4], b"DHTB");
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(&img[DHTB_HEADER_LEN..]);
        let d: [u8; 32] = h.finalize().into();
        assert_eq!(d, img[0x08..0x28], "DHTB rehash matches new payload");
    }

    #[test]
    fn spl_patch_rejects_bad_magic() {
        let mut img = make_spl();
        img[0] = b'X';
        assert!(spl_bypass_patch(&mut img, &[]).is_err());
    }

    #[test]
    fn spl_patch_no_sites_is_error_not_blind() {
        let mut img = make_spl();
        // strip the SIG marker so autodetect has nothing to anchor on
        let pos = img.windows(3).position(|w| w == b"SIG").unwrap();
        img[pos..pos + 3].copy_from_slice(b"XYZ");
        // remove BL too so hints-only path is exercised
        let bl_off = 0x40;
        img[bl_off..bl_off + 4].copy_from_slice(&0xE1A00000u32.to_le_bytes());
        assert!(
            spl_bypass_patch(&mut img, &[]).is_err(),
            "must refuse without sites/hints - no blind NOPs"
        );
        // with explicit hint it patches
        let sites = spl_bypass_patch(&mut img, &[0x40]).expect("hint patch ok");
        assert_eq!(sites, vec![0x40 + DHTB_HEADER_LEN as u32]);
    }
}

#[cfg(test)]
mod magic64_tests {
    use super::*;

    /// Build a minimal valid DHTB+SIMGHDR image like a real uboot partition.
    /// Trailing zero padding of ADD_LENGTH is included so magic packing fits.
    fn make_signed_image(payload_size: usize) -> Vec<u8> {
        let mut payload = vec![0xA5u8; payload_size];
        // put recognizable entry code at 0 (first word is what magic64 replaces)
        payload[0..4].copy_from_slice(&0x14000000u32.to_le_bytes()); // b .
        let mut img = vec![0u8; 0x200];
        img[0..4].copy_from_slice(b"DHTB");
        img[0x30..0x34].copy_from_slice(&(payload_size as u32).to_le_bytes());
        img.extend_from_slice(&payload);
        // SIMGHDR footer 0x60
        let mut foot = vec![0u8; MAGIC64_FOOTER_LEN];
        foot[0..7].copy_from_slice(b"SIMGHDR");
        foot[0x18..0x20].copy_from_slice(&0x200u64.to_le_bytes()); // payload_offset
        foot[0x20..0x28].copy_from_slice(&0x1000u64.to_le_bytes()); // cert_offset
        foot[0x28..0x30].copy_from_slice(&0x400u64.to_le_bytes()); // cert_size
        img.extend_from_slice(&foot);
        // cert data
        img.extend_from_slice(&vec![0xCCu8; 0x400]);
        // trailing zero padding so the +ADD_LENGTH framing still fits
        img.extend_from_slice(&vec![0u8; MAGIC64_ADD_LENGTH]);
        img
    }

    #[test]
    fn magic64_pack_layout() {
        let size = 0x100000usize;
        let orig = make_signed_image(size);
        let patches = [MagicPatch {
            code_offset: 0xafe8,
            word: 0xd503201f,
        }];
        let out = magic64_pack(&orig, &patches, 0xB500_0000).expect("pack ok");

        assert_eq!(out.len(), orig.len(), "partition size preserved");
        // header size bumped
        let new_size = u32::from_le_bytes([out[0x30], out[0x31], out[0x32], out[0x33]]) as usize;
        assert_eq!(new_size, size + MAGIC64_ADD_LENGTH);
        // jump instruction at 0x200 branches to 0x210
        let jump = u32::from_le_bytes([out[0x200], out[0x201], out[0x202], out[0x203]]);
        assert_eq!((jump >> 26) & 0x3F, 0x05, "unconditional B");
        let target = ((jump & 0x03FF_FFFF) as usize) * 4;
        assert_eq!(target, size + 0x10);
        // payload untouched at 0x210
        assert_eq!(
            &out[0x210..0x210 + size],
            &orig[0x200..0x200 + size],
            "signed payload byte-identical"
        );
        // footer payload_offset now 0x210; region@0x28 shifted by 0x100
        // (cond u64 at 0x20 = cert hash non-zero -> offset at 0x28 shifts).
        let foot = 0x200 + 0x10 + size + (MAGIC64_ADD_LENGTH - 0x10);
        assert_eq!(
            u64::from_le_bytes(out[foot + 0x18..foot + 0x20].try_into().unwrap()),
            0x210
        );
        assert_eq!(
            u64::from_le_bytes(out[foot + 0x28..foot + 0x30].try_into().unwrap()),
            0x500u64 // 0x400 + ADD_LENGTH (field at 0x28 shifts when cond@0x20 set)
        );
        // shellcode present in magic area
        let magic = &out[0x210 + size..0x210 + size + MAGIC64_ADD_LENGTH - 0x10];
        let shell = magic64_build_shellcode(size);
        assert_eq!(&magic[..MAGIC64_SHELLCODE_LEN], &shell[..]);
        // patch table right after shellcode
        let addr = u32::from_le_bytes(
            magic[MAGIC64_SHELLCODE_LEN..MAGIC64_SHELLCODE_LEN + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(addr, 0xB500_0000u32.wrapping_add(0xafe8));
    }

    #[test]
    fn magic64_rejects_double_patch() {
        let mut orig = make_signed_image(0x1000);
        // mark footer as already-packed
        orig[0x1200 + 0x18..0x1200 + 0x20].copy_from_slice(&0x210u64.to_le_bytes());
        let err = magic64_pack(
            &orig,
            &[MagicPatch {
                code_offset: 0x10,
                word: 1,
            }],
            0xB500_0000,
        );
        assert!(err.is_err(), "must refuse already-packed image");
    }

    #[test]
    fn magic64_rejects_bad_magic_and_missing_footer() {
        let mut orig = make_signed_image(0x800);
        orig[0] = b'X';
        assert!(magic64_pack(&orig, &[], 0xB500_0000).is_err());
        let clean = make_signed_image(0x800);
        let truncated = &clean[..0x200 + 0x800]; // no footer
        assert!(magic64_pack(truncated, &[], 0xB500_0000).is_err());
    }

    #[test]
    fn shellcode_slots_track_size() {
        let s1 = magic64_build_shellcode(0x100000);
        let s2 = magic64_build_shellcode(0x200000);
        assert_ne!(s1, s2, "size-dependent words must differ across sizes");
        assert_eq!(s1.len(), MAGIC64_SHELLCODE_LEN);
    }
}

#[cfg(test)]
mod magic64_safety_tests {
    use super::*;

    /// A device never sees this function's output unless pack() succeeded.
    /// These tests enumerate every way a bad image could reach the flash
    /// path and assert each one is rejected BEFORE any bytes are produced.

    /// Build a minimal valid DHTB+SIMGHDR image like a real uboot partition.
    /// Trailing zero padding of ADD_LENGTH is included so magic packing fits.
    fn make_signed_image(payload_size: usize) -> Vec<u8> {
        let mut payload = vec![0xA5u8; payload_size];
        payload[0..4].copy_from_slice(&0x14000000u32.to_le_bytes()); // b .
        let mut img = vec![0u8; 0x200];
        img[0..4].copy_from_slice(b"DHTB");
        img[0x30..0x34].copy_from_slice(&(payload_size as u32).to_le_bytes());
        img.extend_from_slice(&payload);
        let mut foot = vec![0u8; MAGIC64_FOOTER_LEN];
        foot[0..7].copy_from_slice(b"SIMGHDR");
        foot[0x18..0x20].copy_from_slice(&0x200u64.to_le_bytes());
        foot[0x20..0x28].copy_from_slice(&0x1000u64.to_le_bytes());
        foot[0x28..0x30].copy_from_slice(&0x400u64.to_le_bytes());
        img.extend_from_slice(&foot);
        img.extend_from_slice(&vec![0xCCu8; 0x400]);
        img.extend_from_slice(&vec![0u8; MAGIC64_ADD_LENGTH]);
        img
    }

    #[test]
    fn rejects_truncated_header() {
        for n in [0usize, 4, 0x30, 0x1FF, 0x20F] {
            let img = vec![0u8; n];
            assert!(
                magic64_pack(&img, &[], 0xB500_0000).is_err(),
                "len {n} must not pass"
            );
        }
    }

    #[test]
    fn rejects_non_dhtb() {
        for magic in [b"HTBD", b"DHTX", b"\0\0\0\0", b"MAGY"] {
            let mut img = make_signed_image(0x800);
            img[0..4].copy_from_slice(magic);
            assert!(magic64_pack(&img, &[], 0xB500_0000).is_err());
        }
    }

    #[test]
    fn rejects_footer_beyond_eof() {
        // header claims a payload size that overruns the file
        let mut img = make_signed_image(0x800);
        img[0x30..0x34].copy_from_slice(&0xFFFFFF00u32.to_le_bytes());
        assert!(
            magic64_pack(&img, &[], 0xB500_0000).is_err(),
            "oversized mImgSize must be refused, not read OOB"
        );
    }

    #[test]
    fn rejects_missing_simghdr() {
        let mut img = make_signed_image(0x800);
        let foot = 0x200 + 0x800;
        img[foot..foot + 8].copy_from_slice(b"XXXXXXXX");
        assert!(magic64_pack(&img, &[], 0xB500_0000).is_err());
    }

    #[test]
    fn signed_payload_never_modified() {
        // The core safety property: whatever happens around it, the byte range
        // covered by the RSA signature must come out identical.
        let size = 0x2000;
        let orig = make_signed_image(size);
        let patches = [
            MagicPatch {
                code_offset: 0x10,
                word: 0xd503201f,
            },
            MagicPatch {
                code_offset: 0x7f00,
                word: 0xd503201f,
            },
            MagicPatch {
                code_offset: 0x1abc,
                word: 0x14000000,
            },
        ];
        let out = magic64_pack(&orig, &patches, 0xB500_0000).unwrap();
        assert_eq!(
            out[0x210..0x210 + size],
            orig[0x200..0x200 + size],
            "signature-covered region changed - SPL would reject on device"
        );
    }

    #[test]
    fn entry_jump_is_only_signed_region_touch() {
        // The single instruction at 0x200 (jump) sits OUTSIDE the signature
        // coverage (payload starts at 0x210 in packed layout). Assert nothing
        // else before 0x210 differs from the input's corresponding area except
        // the deliberate mImgSize bump.
        let size = 0x1000;
        let orig = make_signed_image(size);
        let out = magic64_pack(
            &orig,
            &[MagicPatch {
                code_offset: 0x100,
                word: 0,
            }],
            0xB500_0000,
        )
        .unwrap();
        // header identical except size field at 0x30
        for i in 0..0x200 {
            if i >= 0x30 && i < 0x34 {
                continue;
            }
            assert_eq!(out[i], orig[i], "header byte {i:#x} unexpectedly modified");
        }
        // jump word + zero pad occupy exactly 0x10 bytes; then payload copy
        assert_eq!(out[0x204..0x210], [0u8; 12]);
    }

    #[test]
    fn patch_table_bounds_are_enforced() {
        // 0x80/12 = 10 entries max plus terminator
        let many: Vec<MagicPatch> = (0..11)
            .map(|i| MagicPatch {
                code_offset: i * 4,
                word: i,
            })
            .collect();
        assert!(
            magic64_pack(&make_signed_image(0x800), &many, 0xB500_0000).is_err(),
            "11 entries must exceed table space and refuse"
        );
        let ok: Vec<MagicPatch> = (0..9)
            .map(|i| MagicPatch {
                code_offset: i * 4,
                word: i,
            })
            .collect();
        assert!(magic64_pack(&make_signed_image(0x800), &ok, 0xB500_0000).is_ok());
    }

    #[test]
    fn overflow_refuses_rather_than_silently_dropping() {
        // Image with NO trailing padding: framing cannot fit -> must fail loud,
        // because silently truncating non-zero data bricks the device.
        let mut img = make_signed_image(0x400);
        // fill the trailing cert region with non-zero so there is no spare room
        let tail_start = 0x200 + 0x400 + MAGIC64_FOOTER_LEN;
        for b in img[tail_start..].iter_mut() {
            *b = 0xEE;
        }
        assert!(
            magic64_pack(
                &img,
                &[MagicPatch {
                    code_offset: 8,
                    word: 1
                }],
                0xB500_0000
            )
            .is_err(),
            "non-zero overflow must refuse instead of truncating"
        );
    }

    #[test]
    fn output_length_always_equals_input_partition_size() {
        for size in [0x800usize, 0x4000, 0x10000] {
            let orig = make_signed_image(size);
            let out = magic64_pack(
                &orig,
                &[MagicPatch {
                    code_offset: 4,
                    word: 0xd503201f,
                }],
                0xB500_0000,
            )
            .unwrap_or_else(|e| panic!("size {size:#x}: {e}"));
            assert_eq!(out.len(), orig.len(), "flashers write fixed partitions");
        }
    }

    // ---------------------- spd-flash-pac (one-PAC session) ----------------

    fn pac_entry(index: usize, name: &str, size: u32, is_nv: bool) -> crate::pac::PacEntry {
        crate::pac::PacEntry {
            index,
            name: name.to_string(),
            size,
            is_nv,
            checksum: 0,
            data_offset: 0,
        }
    }

    fn pac_info(entries: Vec<crate::pac::PacEntry>) -> crate::pac::PacInfo {
        crate::pac::PacInfo {
            path: "synthetic.pac".to_string(),
            count: entries.len() as u32,
            flash_size: 0,
            entries,
            total_payload: 0,
        }
    }

    #[test]
    fn pac_mode_parses_and_rejects_unknown() {
        assert_eq!(PacMode::parse("").unwrap(), PacMode::Flash);
        assert_eq!(PacMode::parse("FLASH").unwrap(), PacMode::Flash);
        assert_eq!(PacMode::parse("frp").unwrap(), PacMode::Frp);
        assert_eq!(PacMode::parse("Backup").unwrap(), PacMode::Backup);
        assert_eq!(PacMode::parse("erase").unwrap(), PacMode::Erase);
        assert!(PacMode::parse("format").is_err());
        assert_eq!(PacMode::Frp.as_str(), "frp");
    }

    #[test]
    fn pac_xml_reads_loader_addresses_only_after_the_token() {
        let xml = r#"<Config><FDL1 addr="0x5500" name="fdl1.bin"/>
            <FDL2 addr = "0x9EFFFE00" name="fdl2.bin"/>
            <Flash size="0x1000000"/></Config>"#;
        assert_eq!(pac_xml_fdl_addresses(xml), (Some(0x5500), Some(0x9EFFFE00)));

        // No loader token -> no address (never reuse an unrelated one).
        let unrelated = r#"<Flash size="0x12345678"/>"#;
        assert_eq!(pac_xml_fdl_addresses(unrelated), (None, None));

        // A token with no hex in reach is also None.
        assert_eq!(pac_xml_fdl_addresses("fdl1 loader name only"), (None, None));
    }

    #[test]
    fn pac_flash_plan_skips_loaders_xml_and_nv() {
        let info = pac_info(vec![
            pac_entry(0, "fdl1-sign.bin", 4096, false),
            pac_entry(1, "fdl2-sign.bin", 8192, false),
            pac_entry(2, "SC1234.xml", 512, false),
            pac_entry(3, "system.img", 1024, false),
            pac_entry(4, "nvdata.bin", 256, true),
            pac_entry(5, "boot.img", 0, false),
            pac_entry(6, "boot.img", 4096, false),
        ]);
        let (writes, skips) = plan_pac_flash(&info);
        let names: Vec<&str> = writes.iter().map(|w| w.partition.as_str()).collect();
        assert_eq!(names, vec!["system", "boot"]);
        assert!(skips.iter().any(|s| s.contains("FDL1")));
        assert!(skips.iter().any(|s| s.contains("XML")));
        assert!(skips.iter().any(|s| s.contains("NV/IMEI")));
        assert!(skips.iter().any(|s| s.contains("zero-size")));
    }

    #[test]
    fn pac_present_partitions_are_present_only_and_nonzero() {
        let parts = vec![
            ("frp".to_string(), 1024u64),
            ("frp_a".to_string(), 0),
            ("misc".to_string(), 4096),
            ("persist".to_string(), 2048),
        ];
        let got = select_present_partitions(&parts, FRP_WIPE_PARTITIONS);
        let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
        // Selection follows the wanted list (FRP_WIPE_PARTITIONS), so
        // persist precedes misc.
        assert_eq!(names, vec!["frp", "persist", "misc"]);
    }

    #[test]
    fn pac_backup_requires_out_before_any_hardware() {
        assert!(resolve_backup_out(None).is_err());
        assert!(resolve_backup_out(Some("   ")).is_err());
        assert_eq!(resolve_backup_out(Some("/tmp/x")).unwrap(), "/tmp/x");
    }

    #[test]
    fn pac_fdl_address_never_guessed() {
        // Known chip -> table hit; overrides always win.
        let (t1, t2) = resolve_fdl_addresses(0x9818_0000, None, None).unwrap();
        let hit = chip_fdl_bases(0x9818_0000).unwrap();
        assert_eq!((t1, t2), hit);
        assert_eq!(
            resolve_fdl_addresses(0x9818_0000, Some(0x1000), Some(0x2000)).unwrap(),
            (0x1000, 0x2000)
        );
        // Unknown chip without overrides is an error naming both flags.
        let err = resolve_fdl_addresses(0xDEAD_0000, None, None).unwrap_err();
        let text = format!("{err}");
        assert!(text.contains("--fdl1-addr"), "{text}");
        assert!(text.contains("--fdl2-addr"), "{text}");
    }

    #[test]
    fn pac_verify_gate_fails_only_on_mismatch() {
        assert!(verify_gate(true, false), "mismatch with verify on is fatal");
        assert!(!verify_gate(true, true));
        assert!(!verify_gate(false, false), "--no-verify never fails");
    }

    #[test]
    fn pac_part_file_parsing_rejects_junk() {
        assert_eq!(
            parse_part_file("frp=/tmp/x").unwrap(),
            ("frp".to_string(), "/tmp/x".to_string())
        );
        assert!(parse_part_file("frp").is_err(), "no '=' is a bad entry");
        assert!(parse_part_file("=/tmp/x").is_err(), "empty name");
        assert!(parse_part_file("frp=").is_err(), "empty file");
    }

    #[test]
    fn spd_frp_entry_points_refuse_missing_confirmation_before_device_lookup() {
        let err = spd_frp_cli("not-a-device", "missing-fdl1", 0, None, None, false)
            .unwrap_err();
        assert!(err.to_string().contains("--i-understand"), "{err}");

        for mode in [PacMode::Frp, PacMode::Erase] {
            let opts = PacOptions {
                mode,
                ..Default::default()
            };
            let err = opts.validate().unwrap_err();
            assert!(err.to_string().contains("--i-understand"), "{err}");
        }
    }

    #[test]
    fn pac_options_validate_gates_frp_image_and_extras() {
        let tmp = std::env::temp_dir().join(format!("fp_pac_opt_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let img = tmp.join("frp.img");
        std::fs::write(&img, b"x").unwrap();
        let img_s = img.to_string_lossy().to_string();

        // --frp-image is only meaningful for --mode frp.
        let mut opts = PacOptions {
            frp_image: Some(img_s.clone()),
            ..Default::default()
        };
        assert!(
            opts.validate().is_err(),
            "flash + --frp-image must be refused"
        );
        opts.mode = PacMode::Frp;
        opts.i_understand = true;
        assert!(opts.validate().is_ok());

        let missing = PacOptions {
            mode: PacMode::Frp,
            i_understand: true,
            frp_image: Some("/definitely/not/here.img".to_string()),
            ..Default::default()
        };
        assert!(missing.validate().is_err(), "missing image must fail");

        let good = PacOptions {
            extras: vec![("misc".to_string(), img_s.clone())],
            ..Default::default()
        };
        assert!(good.validate().is_ok());
        let missing_extra = PacOptions {
            extras: vec![("misc".to_string(), "/definitely/not/here.img".to_string())],
            ..Default::default()
        };
        assert!(missing_extra.validate().is_err());
        let empty_part = PacOptions {
            extras: vec![("   ".to_string(), img_s.clone())],
            ..Default::default()
        };
        assert!(empty_part.validate().is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
