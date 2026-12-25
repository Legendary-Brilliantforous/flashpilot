use serde::Serialize;
use std::time::{Duration, Instant};

use crate::error::{BridgeError, ProtocolError, Result, UsbError};
use crate::usb;
use rusb::Context;

const OP_OPEN_SESSION: u16 = 0x1002;
const OP_CLOSE_SESSION: u16 = 0x1003;
const OP_GET_DEVICE_INFO: u16 = 0x1001;
const OP_GET_STORAGE_IDS: u16 = 0x1004;
const OP_SEND_OBJECT_INFO: u16 = 0x100C;
const OP_SEND_OBJECT: u16 = 0x100D;
const RSP_OK: u16 = 0x2001;
/// GeneralError — the documented Samsung "OpenSession refused" signature on
/// FRP / setup screens (see python/core/mtp.py `read_mtp_info`).
const RSP_GENERAL_ERROR: u16 = 0x2002;
const TYPE_CMD: u16 = 0x0001;
const TYPE_DATA: u16 = 0x0002;
const TYPE_RSP: u16 = 0x0003;
#[allow(dead_code)]
const TYPE_EVENT: u16 = 0x0004;

/// PTP object format code for an HTML document (SendObjectInfo dataset).
const OFC_HTML: u16 = 0x3005;
/// Parent-object handle for "store root" in SendObjectInfo.
const PARENT_ROOT: u32 = 0xFFFF_FFFF;

/// The repo-documented Samsung MTP vendor operation commercial tools use to
/// open the browser without ADB (python/core/mtp.py
/// `mtp_bypass_try_browser_via_adb`: "MTP vendor extension 0x101B").
///
/// NOTE: 0x101B is also the standard MTP `GetPartialObject` code. An OK
/// response therefore means *accepted*, not *verified* — the transcript says
/// exactly that. Unsupported firmwares answer 0x2005 OperationNotSupported,
/// which is harmless and logged.
const OP_SAMSUNG_BROWSER_LAUNCH: u16 = 0x101B;

/// Stable marker token embedded in session-refusal errors so the Python layer
/// (python/core/mtp.py) can map the failure to the "locked / FRP screen"
/// hint without fragile error-class sniffing.
pub const SESSION_REFUSED_MARKER: &str = "mtp-session-refused";

/// Small HTML pushed via SendObject: a meta-refresh to the Settings intent
/// (same payload as the gio/mtp-tools fallback in python/core/mtp.py).
const BYPASS_HTML: &str = "<html><head><meta http-equiv=\"refresh\" content=\"0; \
url=intent:#Intent;action=android.settings.SETTINGS;end\"></head><body>\
FlashPilot MTP probe — open Settings</body></html>";
const BYPASS_FILENAME: &str = "flashpilot_bypass.html";

/// Structured, panic-free error for an OpenSession refusal. 0x2002 is the
/// documented locked/FRP-screen signature and carries the marker token the
/// Python layer maps to the "unlock the screen" hint; other non-OK codes are
/// reported honestly without that claim.
fn open_session_refusal(code: u16) -> BridgeError {
    if code == RSP_GENERAL_ERROR {
        BridgeError::Protocol(ProtocolError::HandshakeFailed(format!(
            "{SESSION_REFUSED_MARKER} (OpenSession response 0x{code:04X} GeneralError) — \
MTP session refused: the phone is on a locked/FRP screen"
        )))
    } else {
        BridgeError::Protocol(ProtocolError::HandshakeFailed(format!(
            "MTP OpenSession rejected with 0x{code:04X} ({}) — session not open",
            response_name(code)
        )))
    }
}

/// Human-readable PTP response code names for the transcript.
fn response_name(code: u16) -> &'static str {
    match code {
        0x2000 => "Undefined",
        0x2001 => "OK",
        0x2002 => "GeneralError",
        0x2003 => "SessionNotOpen",
        0x2004 => "InvalidTransactionId",
        0x2005 => "OperationNotSupported",
        0x2006 => "ParameterNotSupported",
        0x2007 => "IncompleteTransfer",
        0x2008 => "InvalidStorageId",
        0x2009 => "InvalidObjectHandle",
        0x200A => "DevicePropNotSupported",
        0x200B => "InvalidObjectFormatCode",
        0x200C => "StoreFull",
        0x200D => "ObjectWriteProtected",
        0x200E => "StoreReadOnly",
        0x200F => "AccessDenied",
        0x2013 => "StoreNotAvailable",
        0x2019 => "DeviceBusy",
        0x201A => "InvalidParentObject",
        0x201D => "InvalidParameter",
        0x201E => "SessionAlreadyOpened",
        0x201F => "TransactionCanceled",
        _ => "Unknown",
    }
}

fn fmt_rsp(code: u16) -> String {
    format!("0x{code:04X} {}", response_name(code))
}

#[derive(Serialize)]
struct MtpDeviceInfo {
    standard_version: u16,
    vendor_extension_id: u32,
    mtp_version: u16,
    mtp_extensions: String,
    functional_mode: u16,
    operations_supported: Vec<u32>,
    vendor_operations: Vec<u32>,
    events_supported: Vec<u32>,
    device_properties_supported: Vec<u16>,
    manufacturer: String,
    model: String,
    device_version: String,
    serial_number: String,
    session_response: u16,
    raw_hex: String,
}

fn u16_at(d: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([d[off], d[off + 1]])
}

fn u32_at(d: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([d[off], d[off + 1], d[off + 2], d[off + 3]])
}

/// MTP string: 1-byte length (in bytes) followed by UTF-8 chars.
fn read_string(d: &[u8], off: &mut usize) -> String {
    if *off >= d.len() {
        return String::new();
    }
    let len = d[*off] as usize;
    *off += 1;
    let end = (*off + len).min(d.len());
    let raw = &d[*off..end];
    *off = end;
    String::from_utf8_lossy(raw)
        .trim_matches('\0')
        .trim()
        .to_string()
}

fn read_u32_array(d: &[u8], off: &mut usize) -> Vec<u32> {
    if *off + 4 > d.len() {
        return Vec::new();
    }
    let count = u32_at(d, *off) as usize;
    *off += 4;
    let mut out = Vec::new();
    for _ in 0..count {
        if *off + 4 > d.len() {
            break;
        }
        out.push(u32_at(d, *off));
        *off += 4;
    }
    out
}

fn read_u16_array(d: &[u8], off: &mut usize) -> Vec<u16> {
    if *off + 4 > d.len() {
        return Vec::new();
    }
    let count = u32_at(d, *off) as usize;
    *off += 4;
    let mut out = Vec::new();
    for _ in 0..count {
        if *off + 2 > d.len() {
            break;
        }
        out.push(u16_at(d, *off));
        *off += 2;
    }
    out
}

fn hex_dump(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// PTP/MTP container wire format
// ---------------------------------------------------------------------------

/// Build a PTP container: u32 total length, u16 type, u16 code, u32
/// transaction id, then parameters (little-endian throughout).
fn container(typ: u16, code: u16, tx: u32, params: &[u32], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + params.len() * 4 + payload.len());
    out.extend_from_slice(((12 + params.len() * 4 + payload.len()) as u32).to_le_bytes().as_slice());
    out.extend_from_slice(&typ.to_le_bytes());
    out.extend_from_slice(&code.to_le_bytes());
    out.extend_from_slice(&tx.to_le_bytes());
    for p in params {
        out.extend_from_slice(&p.to_le_bytes());
    }
    out.extend_from_slice(payload);
    out
}

#[allow(dead_code)]
fn command_container(code: u16, tx: u32, params: &[u32]) -> Vec<u8> {
    container(TYPE_CMD, code, tx, params, &[])
}

#[allow(dead_code)]
fn data_container(code: u16, tx: u32, payload: &[u8]) -> Vec<u8> {
    container(TYPE_DATA, code, tx, &[], payload)
}

/// PTP string dataset: u8 character count (including the terminating null),
/// UTF-16LE characters, terminating 0x0000. An empty string is a single 0x00.
fn ptp_string(s: &str) -> Vec<u8> {
    let utf16: Vec<u16> = s.encode_utf16().collect();
    let mut out = Vec::with_capacity(1 + utf16.len() * 2 + 2);
    out.push((utf16.len() + 1) as u8);
    for ch in utf16 {
        out.extend_from_slice(&ch.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// One parsed PTP container. `params` carries the trailing u32 parameters of
/// Response containers; `payload` carries the data after the 12-byte header
/// of Data containers. (The transaction id is written on send but not
/// matched on receive — same tolerance as the original probe.)
struct PtpContainer {
    typ: u16,
    code: u16,
    params: Vec<u32>,
    payload: Vec<u8>,
}

/// Incremental container reassembler: USB bulk reads split PTP containers at
/// arbitrary packet boundaries; feed raw chunks in, pull complete containers
/// out. Mirrors what the old per-read parsing did, but survives split and
/// coalesced transfers (long ObjectInfo datasets, for instance).
struct ContainerStream {
    buf: Vec<u8>,
}

impl ContainerStream {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    /// Pull the next complete container, if one has fully arrived. A bogus
    /// length (< 12, or implausibly large) is dropped byte-wise so the stream
    /// resynchronizes instead of wedging or growing without bound.
    fn next(&mut self) -> Option<PtpContainer> {
        const MAX_CONTAINER: usize = 16 * 1024 * 1024;
        if self.buf.len() < 12 {
            return None;
        }
        let len = u32_at(&self.buf, 0) as usize;
        if len < 12 || len > MAX_CONTAINER {
            self.buf.drain(..4);
            return self.next();
        }
        if self.buf.len() < len {
            return None;
        }
        let raw: Vec<u8> = self.buf.drain(..len).collect();
        let typ = u16_at(&raw, 4);
        let code = u16_at(&raw, 6);
        let rest = &raw[12..];
        let (params, payload) = if typ == TYPE_RSP {
            let mut params = Vec::new();
            for chunk in rest.chunks(4) {
                if chunk.len() == 4 {
                    params.push(u32_at(chunk, 0));
                }
            }
            (params, Vec::new())
        } else {
            (Vec::new(), rest.to_vec())
        };
        Some(PtpContainer {
            typ,
            code,
            params,
            payload,
        })
    }
}

/// Result of one MTP command round-trip: the response code (0 = device never
/// answered), the response's u32 parameters, and any Data payload.
struct Tx {
    rsp_code: u16,
    rsp_params: Vec<u32>,
    data: Option<Vec<u8>>,
}

impl Tx {
    fn ok(&self) -> bool {
        self.rsp_code == RSP_OK
    }
}

/// Parse the GetStorageIDs data phase: u32 count, then count u32 storage ids.
fn parse_storage_ids(data: &[u8]) -> Vec<u32> {
    if data.len() < 4 {
        return Vec::new();
    }
    let count = u32_at(data, 0) as usize;
    (0..count)
        .filter_map(|i| {
            let off = 4 + i * 4;
            if off + 4 <= data.len() {
                Some(u32_at(data, off))
            } else {
                None
            }
        })
        .collect()
}

/// Build the PTP ObjectInfo dataset for a SendObjectInfo request:
/// 52 fixed bytes (storage/format/protection/size/geometry/parent/
/// association) followed by the four PTP strings.
fn build_object_info_dataset(storage: u32, parent: u32, filename: &str, data: &[u8]) -> Vec<u8> {
    let mut d = Vec::with_capacity(52 + 64);
    d.extend_from_slice(&storage.to_le_bytes()); // storage id
    d.extend_from_slice(&OFC_HTML.to_le_bytes()); // object format: HTML
    d.extend_from_slice(&0u16.to_le_bytes()); // protection: none
    d.extend_from_slice(&(data.len() as u32).to_le_bytes()); // compressed size
    d.extend_from_slice(&0u16.to_le_bytes()); // thumb format: none
    d.extend_from_slice(&0u32.to_le_bytes()); // thumb compressed size
    d.extend_from_slice(&0u32.to_le_bytes()); // thumb width
    d.extend_from_slice(&0u32.to_le_bytes()); // thumb height
    d.extend_from_slice(&0u32.to_le_bytes()); // image width
    d.extend_from_slice(&0u32.to_le_bytes()); // image height
    d.extend_from_slice(&0u32.to_le_bytes()); // image bit depth
    d.extend_from_slice(&parent.to_le_bytes()); // parent object
    d.extend_from_slice(&0u16.to_le_bytes()); // association type: none
    d.extend_from_slice(&0u32.to_le_bytes()); // association description
    d.extend_from_slice(&0u32.to_le_bytes()); // sequence number
    d.extend_from_slice(&ptp_string(filename)); // filename
    d.extend_from_slice(&ptp_string("")); // capture date
    d.extend_from_slice(&ptp_string("")); // modification date
    d.extend_from_slice(&ptp_string("")); // keywords
    d
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

/// Bulk-transport abstraction: production talks to the claimed MTP interface
/// over libusb; tests script a fake device, so the whole session protocol is
/// exercised without USB hardware.
trait MtpChannel {
    fn send(&mut self, bytes: &[u8]) -> Result<usize>;
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize>;
    /// Release whatever the channel holds (interface claim). Best-effort.
    fn shutdown(&mut self);
}

/// Production channel: owns the opened USB device and the MTP interface's
/// bulk endpoints.
struct UsbChannel {
    dev: usb::UsbDevice,
    iface: u8,
    in_ep: u8,
    out_ep: u8,
}

impl UsbChannel {
    /// Enumerate, find the MTP (class 6) interface, open and claim it.
    /// Device selection matches the previous inline code (and `mtp-info`'s
    /// CLI contract): explicit `vid:pid@bus:addr` target.
    fn connect(target: &str) -> Result<Self> {
        let mut parts = target.split('@');
        let id = parts.next().unwrap_or("");
        let vid = u16::from_str_radix(id.split(':').next().unwrap_or(""), 16)
            .map_err(|_| "bad vid".to_string())?;
        let pid = u16::from_str_radix(id.split(':').nth(1).unwrap_or(""), 16)
            .map_err(|_| "bad pid".to_string())?;
        let prefer = match parts.next() {
            Some(loc) => {
                let loc: Vec<&str> = loc.split(':').collect();
                let bus: u8 = loc[0].parse().map_err(|_| "bad bus".to_string())?;
                let addr: u8 = loc[1].parse().map_err(|_| "bad addr".to_string())?;
                Some((bus, addr))
            }
            None => None,
        };

        let _context = Context::new().map_err(|e| {
            BridgeError::Usb(UsbError::TransferFailed(e.to_string()))
        })?;
        let info = usb::collect_devices(Some(vid))?;
        let target_dev = info
            .iter()
            .find(|d| {
                d.vid == vid
                    && d.pid == pid
                    && prefer
                        .map(|(bus, addr)| d.bus == bus && d.address == addr)
                        .unwrap_or(true)
            })
            .ok_or("device disappeared during enumeration")?;

        let mtp_iface = target_dev
            .interfaces
            .iter()
            .find(|i| i.class == 6)
            .ok_or("no MTP interface found (class 6)")?;
        let in_ep = mtp_iface
            .endpoints
            .iter()
            .find(|e| e.transfer_type == "bulk" && e.direction == "in")
            .map(|e| e.address)
            .ok_or("no bulk IN endpoint on MTP interface")?;
        let out_ep = mtp_iface
            .endpoints
            .iter()
            .find(|e| e.transfer_type == "bulk" && e.direction == "out")
            .map(|e| e.address)
            .ok_or("no bulk OUT endpoint on MTP interface")?;

        let mut dev = usb::UsbDevice::open(0x04e8, pid, target_dev.bus, target_dev.address)?;
        dev.set_auto_detach_kernel_driver(true)
            .map_err(|e| format!("set auto detach: {e}"))?;
        dev.claim_interface(mtp_iface.number)
            .map_err(|e| format!("claim iface {}: {e}", mtp_iface.number))?;

        Ok(Self {
            dev,
            iface: mtp_iface.number,
            in_ep,
            out_ep,
        })
    }
}

impl MtpChannel for UsbChannel {
    fn send(&mut self, bytes: &[u8]) -> Result<usize> {
        self.dev
            .write_bulk(self.out_ep, bytes, Duration::from_secs(5))
    }

    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize> {
        self.dev.read_bulk(self.in_ep, buf, timeout)
    }

    fn shutdown(&mut self) {
        let _ = self.dev.release_interface(self.iface);
    }
}

// ---------------------------------------------------------------------------
// MTP session protocol (transport-agnostic)
// ---------------------------------------------------------------------------

/// An MTP session over any [`MtpChannel`]: OpenSession/CloseSession,
/// GetDeviceInfo, GetStorageIDs and the SendObject pair. Every wire error is
/// a structured [`BridgeError`] — never a panic.
struct MtpLink<C: MtpChannel> {
    ch: C,
    tx: u32,
    session_open: bool,
}

impl<C: MtpChannel> MtpLink<C> {
    fn new(ch: C) -> Self {
        Self {
            ch,
            tx: 0,
            session_open: false,
        }
    }

    fn next_tx(&mut self) -> u32 {
        self.tx = self.tx.wrapping_add(1).max(1);
        self.tx
    }

    /// Send a command container (plus an optional host->device data phase),
    /// then read containers until the Response (and, when `want_data`, the
    /// Data phase for `op`). `ctx` labels the wire errors ("session", ""...).
    fn roundtrip(
        &mut self,
        op: u16,
        params: &[u32],
        data: &[u8],
        want_data: bool,
        timeout_ms: u64,
        ctx: &str,
    ) -> Result<Tx> {
        let tx = self.next_tx();
        let cmd = container(TYPE_CMD, op, tx, params, &[]);
        self.ch.send(&cmd).map_err(|e| {
            if ctx.is_empty() {
                BridgeError::InvalidArgument(format!("bulk write: {e}"))
            } else {
                BridgeError::InvalidArgument(format!("bulk write ({ctx}): {e}"))
            }
        })?;
        if !data.is_empty() {
            let dc = data_container(op, tx, data);
            if let Err(e) = self.ch.send(&dc) {
                return Err(if ctx.is_empty() {
                    BridgeError::InvalidArgument(format!("bulk write (data): {e}"))
                } else {
                    BridgeError::InvalidArgument(format!("bulk write ({ctx}, data): {e}"))
                });
            }
        }
        self.wait_for(op, want_data, timeout_ms, ctx)
    }

    /// Read containers until the Response (and Data phase when requested)
    /// arrive or the deadline expires. Mirrors the previous probe's tolerance:
    /// a poll timeout keeps waiting; a hard transport error aborts only when
    /// nothing usable has been received yet.
    fn wait_for(&mut self, op: u16, want_data: bool, timeout_ms: u64, ctx: &str) -> Result<Tx> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut stream = ContainerStream::new();
        let mut buf = vec![0u8; 4096];
        let mut data: Option<Vec<u8>> = None;
        let mut rsp: Option<PtpContainer> = None;
        while (data.is_none() || rsp.is_none()) && Instant::now() < deadline {
            match self.ch.recv(&mut buf, Duration::from_millis(500)) {
                Ok(0) => {}
                Ok(n) => {
                    stream.push(&buf[..n]);
                    while let Some(c) = stream.next() {
                        if c.typ == TYPE_RSP {
                            if rsp.is_none() {
                                rsp = Some(c);
                            }
                        } else if c.typ == TYPE_DATA && c.code == op && data.is_none() {
                            data = Some(c.payload);
                        }
                    }
                    if rsp.is_some() && (data.is_some() || !want_data) {
                        break;
                    }
                }
                Err(BridgeError::Usb(UsbError::Timeout)) => {}
                Err(e) => {
                    if data.is_none() && rsp.is_none() {
                        return Err(if ctx.is_empty() {
                            BridgeError::InvalidArgument(format!("bulk read: {e}"))
                        } else {
                            BridgeError::InvalidArgument(format!("bulk read ({ctx}): {e}"))
                        });
                    }
                    break;
                }
            }
        }
        Ok(Tx {
            rsp_code: rsp.as_ref().map(|c| c.code).unwrap_or(0),
            rsp_params: rsp.map(|c| c.params).unwrap_or_default(),
            data,
        })
    }

    /// OpenSession (0x1002) with session id 1 — Samsung MTP stacks reject
    /// GetDeviceInfo until a session is open. Returns the response code:
    /// `RSP_OK` when the session opened, 0 when the device never answered
    /// (callers proceed best-effort, as the old probe did). An explicit
    /// non-OK response is a structured refusal error; 0x2002 GeneralError is
    /// the documented locked/FRP-screen signature and carries the
    /// [`SESSION_REFUSED_MARKER`] token.
    fn open_session(&mut self, timeout_ms: u64) -> Result<u16> {
        let tx = self.roundtrip(OP_OPEN_SESSION, &[1], &[], false, timeout_ms, "session")?;
        match tx.rsp_code {
            RSP_OK => {
                self.session_open = true;
                Ok(RSP_OK)
            }
            0 => Ok(0),
            code => Err(open_session_refusal(code)),
        }
    }

    fn get_device_info(&mut self, timeout_ms: u64) -> Result<Tx> {
        self.roundtrip(OP_GET_DEVICE_INFO, &[], &[], true, timeout_ms, "")
    }

    /// Fire a bare vendor operation (no parameters, no data phase) — the
    /// conservative form: unsupported ops are refused harmlessly.
    fn vendor_op(&mut self, op: u16, timeout_ms: u64) -> Result<Tx> {
        self.roundtrip(op, &[], &[], false, timeout_ms, "")
    }

    fn get_storage_ids(&mut self, timeout_ms: u64) -> Result<Tx> {
        self.roundtrip(OP_GET_STORAGE_IDS, &[], &[], true, timeout_ms, "")
    }

    /// SendObjectInfo (0x100C): params are (storage id, parent object); the
    /// ObjectInfo dataset rides the host->device data phase; the response
    /// parameters carry (storage, parent, assigned object handle).
    fn send_object_info(
        &mut self,
        storage: u32,
        parent: u32,
        dataset: &[u8],
        timeout_ms: u64,
    ) -> Result<Tx> {
        self.roundtrip(
            OP_SEND_OBJECT_INFO,
            &[storage, parent],
            dataset,
            false,
            timeout_ms,
            "",
        )
    }

    /// SendObject (0x100D): param 0 is the object handle assigned by
    /// SendObjectInfo; the file bytes ride the data phase.
    fn send_object(&mut self, handle: u32, payload: &[u8], timeout_ms: u64) -> Result<Tx> {
        self.roundtrip(OP_SEND_OBJECT, &[handle], payload, false, timeout_ms, "")
    }

    fn close_session(&mut self, timeout_ms: u64) -> Result<Tx> {
        let tx = self.roundtrip(OP_CLOSE_SESSION, &[], &[], false, timeout_ms, "close")?;
        if tx.ok() {
            self.session_open = false;
        }
        Ok(tx)
    }

    /// Best-effort teardown: CloseSession when we opened one, then release
    /// the interface claim. Never fails the caller's error path.
    fn teardown(&mut self, timeout_ms: u64) {
        if self.session_open {
            let _ = self.close_session(timeout_ms);
        }
        self.ch.shutdown();
    }
}

// ---------------------------------------------------------------------------
// GetDeviceInfo parsing (unchanged wire parsing, extracted for reuse/tests)
// ---------------------------------------------------------------------------

/// Parse a GetDeviceInfo data phase into the DeviceInfo report. `session_rsp`
/// is the OpenSession response code recorded for the transcript (0 = none).
fn parse_device_info(payload: &[u8], session_rsp: u16) -> MtpDeviceInfo {
    let mut off = 0usize;
    let standard_version = if off + 2 <= payload.len() {
        u16_at(payload, off)
    } else {
        0
    };
    off += 2;
    let vendor_extension_id = if off + 4 <= payload.len() {
        u32_at(payload, off)
    } else {
        0
    };
    off += 4;
    let mtp_version = if off + 2 <= payload.len() {
        u16_at(payload, off)
    } else {
        0
    };
    off += 2;
    let mtp_extensions = read_string(payload, &mut off);
    let functional_mode = if off + 2 <= payload.len() {
        u16_at(payload, off)
    } else {
        0
    };
    off += 2;
    let operations = read_u32_array(payload, &mut off);
    let events = read_u32_array(payload, &mut off);
    let properties = read_u16_array(payload, &mut off);
    let _capture = read_u16_array(payload, &mut off);
    let _image = read_u16_array(payload, &mut off);
    let manufacturer = read_string(payload, &mut off);
    let model = read_string(payload, &mut off);
    let device_version = read_string(payload, &mut off);
    let serial_number = read_string(payload, &mut off);

    // Vendor operations: PTP/MTP core stops around 0x9FFF; Samsung vendor ops
    // live above 0xA000 (their "MTP vendor extension" block).
    let vendor_ops = operations
        .iter()
        .copied()
        .filter(|&c| c >= 0xA000)
        .collect::<Vec<_>>();

    MtpDeviceInfo {
        standard_version,
        vendor_extension_id,
        mtp_version,
        mtp_extensions,
        functional_mode,
        vendor_operations: vendor_ops,
        operations_supported: operations,
        events_supported: events,
        device_properties_supported: properties,
        manufacturer,
        model,
        device_version,
        serial_number,
        session_response: session_rsp,
        raw_hex: hex_dump(payload),
    }
}

/// Send an MTP GetDeviceInfo over the device's MTP bulk interface and parse
/// the DeviceInfo dataset (operations/events/properties supported).
///
/// This is read-only and safe. The OperationsSupported array is the ground
/// truth for whether this firmware has any Samsung vendor operations that
/// could, e.g., launch a browser without ADB.
pub fn mtp_info(target: &str, timeout_ms: u64) -> Result<String> {
    let ch = UsbChannel::connect(target)?;
    let out = mtp_info_via(ch, timeout_ms);
    out
}

/// The mtp_info probe over any channel (testable without USB hardware).
fn mtp_info_via<C: MtpChannel>(ch: C, timeout_ms: u64) -> Result<String> {
    let mut link = MtpLink::new(ch);
    let out = mtp_info_session(&mut link, timeout_ms);
    // Best-effort teardown on every path (CloseSession if we opened one,
    // then interface release) — never overrides the real result.
    link.teardown(timeout_ms);
    out
}

fn mtp_info_session<C: MtpChannel>(link: &mut MtpLink<C>, timeout_ms: u64) -> Result<String> {
    let session_rsp = link.open_session(timeout_ms)?;

    let tx = link.get_device_info(timeout_ms)?;
    let payload = tx
        .data
        .ok_or("no MTP DeviceInfo data received - is the phone connected in MTP mode?")?;
    if tx.rsp_code != RSP_OK {
        return Err(BridgeError::InvalidArgument(format!(
            "MTP GetDeviceInfo response 0x{:04X} ({}) — not 0x2001 OK",
            tx.rsp_code,
            response_name(tx.rsp_code)
        )));
    }

    let result = parse_device_info(&payload, session_rsp);
    serde_json::to_string(&result).map_err(|e| BridgeError::InvalidArgument(e.to_string()))
}

// ---------------------------------------------------------------------------
// Samsung browser launch via MTP vendor operations (no ADB needed)
// ---------------------------------------------------------------------------

/// One attempted launch path with its transcript outcome.
#[derive(Serialize, Debug)]
struct MtpAttempt {
    /// "vendor-op" or "send-object".
    name: &'static str,
    /// Operation code(s) the attempt put on the wire, hex.
    op: String,
    /// Response summary ("0x2001 OK", "0x2005 OperationNotSupported", ...).
    response: String,
    /// True only when the device answered 0x2001 OK.
    accepted: bool,
}

/// JSON report returned by `mtp-browser` (stdout). Every attempt line is
/// ALSO echoed to stderr as it happens, so the GUI log hook shows the
/// transcript live — including on the refusal error path where no JSON is
/// ever printed.
#[derive(Serialize, Debug)]
struct MtpBrowserLaunch {
    /// True only when a path was accepted with 0x2001 OK (accepted ≠
    /// verified: nothing on MTP confirms a browser actually opened).
    launched: bool,
    /// Which attempt path was taken: "vendor-op" | "send-object" | "none".
    path: &'static str,
    attempts: Vec<MtpAttempt>,
    model: String,
    vendor_ops: Vec<u32>,
    log: Vec<String>,
}

/// Transcript sink: every attempt line goes to stderr (live GUI console) AND
/// into the JSON report. Nothing is ever guessed silently.
fn emit(log: &mut Vec<String>, line: String) {
    eprintln!("{line}");
    log.push(line);
}

fn fmt_op(op: u16) -> String {
    format!("0x{op:04X}")
}

/// Attempt 1 — the repo-documented Samsung vendor op (0x101B) with a URL
/// data phase? No: bare command form. The repo note documents the op code
/// but no data format, so the conservative bare invocation is sent; the
/// device either accepts it (OK = accepted) or refuses it (logged).
fn vendor_op_attempt<C: MtpChannel>(
    link: &mut MtpLink<C>,
    timeout_ms: u64,
    log: &mut Vec<String>,
) -> MtpAttempt {
    emit(
        log,
        format!(
            "[mtp-browser] attempt 1: Samsung vendor-op browser launch, op {} \
(repo-documented; NOTE {} is also the standard GetPartialObject code, so OK \
means accepted-not-verified)",
            fmt_op(OP_SAMSUNG_BROWSER_LAUNCH),
            fmt_op(OP_SAMSUNG_BROWSER_LAUNCH)
        ),
    );
    match link.vendor_op(OP_SAMSUNG_BROWSER_LAUNCH, timeout_ms) {
        Ok(tx) => {
            emit(
                log,
                format!(
                    "[mtp-browser] vendor-op response: {}{}",
                    fmt_rsp(tx.rsp_code),
                    if tx.ok() { " (accepted)" } else { "" }
                ),
            );
            MtpAttempt {
                name: "vendor-op",
                op: fmt_op(OP_SAMSUNG_BROWSER_LAUNCH),
                response: fmt_rsp(tx.rsp_code),
                accepted: tx.ok(),
            }
        }
        Err(e) => {
            emit(log, format!("[mtp-browser] vendor-op transport error: {e}"));
            MtpAttempt {
                name: "vendor-op",
                op: fmt_op(OP_SAMSUNG_BROWSER_LAUNCH),
                response: format!("transport error: {e}"),
                accepted: false,
            }
        }
    }
}

/// Attempt 2 — standard MTP SendObject of a small HTML file (Settings intent
/// redirect) into the first reported storage; Samsung's MTP auto-index is
/// what surfaces it on the phone. Standard, understood operations only.
fn send_object_attempt<C: MtpChannel>(
    link: &mut MtpLink<C>,
    timeout_ms: u64,
    log: &mut Vec<String>,
) -> MtpAttempt {
    emit(
        log,
        format!(
            "[mtp-browser] attempt 2: SendObject of {BYPASS_FILENAME} (standard MTP ops \
{}, {}) — relies on Samsung's MTP auto-index to surface it",
            fmt_op(OP_SEND_OBJECT_INFO),
            fmt_op(OP_SEND_OBJECT)
        ),
    );
    // Storage discovery first.
    let ids = match link.get_storage_ids(timeout_ms) {
        Ok(tx) if tx.ok() => parse_storage_ids(tx.data.as_deref().unwrap_or(&[])),
        Ok(tx) => {
            emit(
                log,
                format!(
                    "[mtp-browser] GetStorageIDs ({}) refused: {} — SendObject path unavailable",
                    fmt_op(OP_GET_STORAGE_IDS),
                    fmt_rsp(tx.rsp_code)
                ),
            );
            return MtpAttempt {
                name: "send-object",
                op: fmt_op(OP_GET_STORAGE_IDS),
                response: fmt_rsp(tx.rsp_code),
                accepted: false,
            };
        }
        Err(e) => {
            emit(
                log,
                format!("[mtp-browser] GetStorageIDs transport error: {e}"),
            );
            return MtpAttempt {
                name: "send-object",
                op: fmt_op(OP_GET_STORAGE_IDS),
                response: format!("transport error: {e}"),
                accepted: false,
            };
        }
    };
    if ids.is_empty() {
        emit(
            log,
            "[mtp-browser] no MTP storage reported — SendObject path unavailable".to_string(),
        );
        return MtpAttempt {
            name: "send-object",
            op: fmt_op(OP_GET_STORAGE_IDS),
            response: "no storage ids".to_string(),
            accepted: false,
        };
    }
    emit(
        log,
        format!(
            "[mtp-browser] storage ids: {} — using the first",
            ids.iter()
                .map(|id| format!("0x{id:08X}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    );

    let storage = ids[0];
    let dataset = build_object_info_dataset(storage, PARENT_ROOT, BYPASS_FILENAME, BYPASS_HTML.as_bytes());
    let tx = match link.send_object_info(storage, PARENT_ROOT, &dataset, timeout_ms) {
        Ok(tx) => tx,
        Err(e) => {
            emit(log, format!("[mtp-browser] SendObjectInfo transport error: {e}"));
            return MtpAttempt {
                name: "send-object",
                op: fmt_op(OP_SEND_OBJECT_INFO),
                response: format!("transport error: {e}"),
                accepted: false,
            };
        }
    };
    if !tx.ok() {
        emit(
            log,
            format!("[mtp-browser] SendObjectInfo refused: {}", fmt_rsp(tx.rsp_code)),
        );
        return MtpAttempt {
            name: "send-object",
            op: fmt_op(OP_SEND_OBJECT_INFO),
            response: fmt_rsp(tx.rsp_code),
            accepted: false,
        };
    }
    let handle = tx.rsp_params.get(2).copied().unwrap_or(0);
    emit(
        log,
        format!(
            "[mtp-browser] SendObjectInfo accepted — object handle 0x{handle:08X}"
        ),
    );

    let tx = match link.send_object(handle, BYPASS_HTML.as_bytes(), timeout_ms) {
        Ok(tx) => tx,
        Err(e) => {
            emit(log, format!("[mtp-browser] SendObject transport error: {e}"));
            return MtpAttempt {
                name: "send-object",
                op: fmt_op(OP_SEND_OBJECT),
                response: format!("transport error: {e}"),
                accepted: false,
            };
        }
    };
    emit(
        log,
        format!("[mtp-browser] SendObject response: {}", fmt_rsp(tx.rsp_code)),
    );
    MtpAttempt {
        name: "send-object",
        op: fmt_op(OP_SEND_OBJECT),
        response: fmt_rsp(tx.rsp_code),
        accepted: tx.ok(),
    }
}

/// Drive the browser-launch attempts over an openable MTP session. The
/// session refusal (locked/FRP screen) is a structured error — the log lines
/// emitted before it stay on stderr for the GUI console.
fn browser_launch_via<C: MtpChannel>(ch: C, timeout_ms: u64) -> Result<MtpBrowserLaunch> {
    let mut log: Vec<String> = Vec::new();
    let mut attempts: Vec<MtpAttempt> = Vec::new();
    let mut launched = false;
    let mut path = "none";
    let mut model = String::new();
    let mut vendor_ops: Vec<u32> = Vec::new();

    let mut link = MtpLink::new(ch);
    let out = (|| -> Result<MtpBrowserLaunch> {
        match link.open_session(timeout_ms) {
            Ok(RSP_OK) => emit(
                &mut log,
                "[mtp-browser] OpenSession OK — MTP session is open".to_string(),
            ),
            Ok(0) => emit(
                &mut log,
                "[mtp-browser] OpenSession never answered — proceeding best-effort".to_string(),
            ),
            Ok(code) => emit(
                &mut log,
                format!(
                    "[mtp-browser] OpenSession answered {} — proceeding best-effort",
                    fmt_rsp(code)
                ),
            ),
            Err(e) => {
                emit(&mut log, format!("[mtp-browser] {e}"));
                return Err(e);
            }
        }

        // Device context + advertised vendor ops (read-only).
        match link.get_device_info(timeout_ms) {
            Ok(tx) if tx.ok() => {
                if let Some(data) = tx.data {
                    let info = parse_device_info(&data, RSP_OK);
                    model = info.model.clone();
                    vendor_ops = info.vendor_operations.clone();
                    let ops = if vendor_ops.is_empty() {
                        "none".to_string()
                    } else {
                        vendor_ops
                            .iter()
                            .map(|c| format!("0x{c:04X}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    emit(
                        &mut log,
                        format!(
                            "[mtp-browser] device: {} {} — vendor ops advertised: {ops}",
                            info.manufacturer, info.model
                        ),
                    );
                }
            }
            Ok(tx) => emit(
                &mut log,
                format!(
                    "[mtp-browser] GetDeviceInfo refused: {} — continuing without device context",
                    fmt_rsp(tx.rsp_code)
                ),
            ),
            Err(e) => emit(
                &mut log,
                format!(
                    "[mtp-browser] GetDeviceInfo unavailable ({e}) — continuing without device context"
                ),
            ),
        }

        // Attempt 1 — repo-documented Samsung vendor op.
        let first = vendor_op_attempt(&mut link, timeout_ms, &mut log);
        let first_accepted = first.accepted;
        attempts.push(first);
        if first_accepted {
            launched = true;
            path = "vendor-op";
        }

        // Attempt 2 — standard SendObject push (skipped once one path is
        // accepted; more attempts after an acceptance would only confuse
        // the device state).
        if !launched {
            let second = send_object_attempt(&mut link, timeout_ms, &mut log);
            let second_accepted = second.accepted;
            attempts.push(second);
            if second_accepted {
                launched = true;
                path = "send-object";
            }
        }

        if launched {
            emit(
                &mut log,
                format!("[mtp-browser] launch accepted via {path} — check the phone for a browser/Settings popup"),
            );
        } else {
            emit(
                &mut log,
                "[mtp-browser] no attempt path was accepted — this firmware did not \
offer the browser-launch vector over MTP (use the AT/diag or ADB paths)"
                    .to_string(),
            );
        }
        Ok(MtpBrowserLaunch {
            launched,
            path,
            attempts,
            model,
            vendor_ops,
            log,
        })
    })();

    // Best-effort teardown on every path.
    link.teardown(timeout_ms);
    out
}

/// Open the browser on the phone over Samsung MTP vendor operations — no
/// ADB, no diag port. Attempts, in order, each fully logged:
///   1. the repo-documented Samsung vendor op (0x101B),
///   2. standard MTP SendObject of a small HTML (Settings intent redirect).
/// An OpenSession refusal (0x2002 — locked/FRP screen) is a structured
/// error carrying [`SESSION_REFUSED_MARKER`]; the Python layer maps it to
/// the "unlock the screen and retry" hint. Everything else is a JSON report.
pub fn mtp_browser_launch(target: &str, timeout_ms: u64) -> Result<String> {
    let ch = UsbChannel::connect(target)?;
    let report = browser_launch_via(ch, timeout_ms);
    report.map(|r| {
        serde_json::to_string(&r).unwrap_or_else(|e| {
            // Serialization of plain strings/numbers cannot fail in practice;
            // fall back to the transcript so nothing is silently lost.
            format!("{{\"launched\": false, \"path\": \"none\", \"log\": [\"serialize error: {e}\"]}}")
        })
    })
}

// ---------------------------------------------------------------------------
// Tests — scripted fake devices, no USB hardware
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// What the fake device saw of one host command: op code + transaction id.
    struct FakeRequest {
        code: u16,
        tx: u32,
    }

    /// Strings in the DeviceInfo dataset, in the format the probe parser
    /// reads (`read_string`: 1-byte length in BYTES + UTF-8 chars).
    fn probe_string(s: &str) -> Vec<u8> {
        let mut v = vec![s.len() as u8];
        v.extend_from_slice(s.as_bytes());
        v
    }

    /// A scripted fake MTP device: the host's writes are parsed into
    /// containers and fed to a handler; whatever the handler returns is
    /// queued back to the host. An empty queue answers Timeout, exactly like
    /// a silent bus.
    struct FakeChannel {
        handler: Box<dyn FnMut(&FakeRequest) -> Vec<Vec<u8>> + Send>,
        queue: VecDeque<Vec<u8>>,
        /// Every container the host sent, in order (for wire assertions).
        sent_ops: Vec<u16>,
    }

    impl FakeChannel {
        fn new(
            handler: impl FnMut(&FakeRequest) -> Vec<Vec<u8>> + Send + 'static,
        ) -> Self {
            Self {
                handler: Box::new(handler),
                queue: VecDeque::new(),
                sent_ops: Vec::new(),
            }
        }

        /// A fake DeviceInfo data phase: standard version, extension id, a
        /// couple of standard ops plus one Samsung vendor op (0xA101), and
        /// the identity strings.
        fn device_info_payload() -> Vec<u8> {
            let mut p = Vec::new();
            p.extend_from_slice(&100u16.to_le_bytes()); // standard version
            p.extend_from_slice(&6u32.to_le_bytes()); // vendor extension id
            p.extend_from_slice(&1u16.to_le_bytes()); // mtp version
            p.extend_from_slice(&probe_string("mtp.samsung.com: 1.0; android.com: 1.0;"));
            p.extend_from_slice(&0u16.to_le_bytes()); // functional mode
            let ops: Vec<u32> = vec![0x1001, 0x1002, 0x1004, 0x101B, 0xA101];
            p.extend_from_slice(&(ops.len() as u32).to_le_bytes());
            for op in ops {
                p.extend_from_slice(&op.to_le_bytes());
            }
            p.extend_from_slice(&0u32.to_le_bytes()); // events
            p.extend_from_slice(&0u32.to_le_bytes()); // properties
            p.extend_from_slice(&0u32.to_le_bytes()); // capture formats
            p.extend_from_slice(&0u32.to_le_bytes()); // image formats
            p.extend_from_slice(&probe_string("Samsung"));
            p.extend_from_slice(&probe_string("SM-A065F"));
            p.extend_from_slice(&probe_string("A065FXXU1"));
            p.extend_from_slice(&probe_string("R9XW90ABCDE"));
            p
        }

        fn rsp(code: u16, params: &[u32]) -> Vec<u8> {
            container(TYPE_RSP, code, 99, params, &[])
        }
    }

    impl MtpChannel for FakeChannel {
        fn send(&mut self, bytes: &[u8]) -> Result<usize> {
            // Parse the header enough to classify the container.
            if bytes.len() >= 12 && u16_at(bytes, 4) == TYPE_CMD {
                let code = u16_at(bytes, 6);
                let tx = u32_at(bytes, 8);
                self.sent_ops.push(code);
                for out in (self.handler)(&FakeRequest { code, tx }) {
                    self.queue.push_back(out);
                }
            }
            Ok(bytes.len())
        }

        fn recv(&mut self, buf: &mut [u8], _timeout: Duration) -> Result<usize> {
            match self.queue.pop_front() {
                Some(bytes) => {
                    let n = bytes.len().min(buf.len());
                    buf[..n].copy_from_slice(&bytes[..n]);
                    Ok(n)
                }
                None => Err(BridgeError::Usb(UsbError::Timeout)),
            }
        }

        fn shutdown(&mut self) {}
    }

    #[test]
    fn container_layout_matches_the_previous_inline_writes() {
        // The old mtp_info built OpenSession by hand; the builder must
        // produce byte-identical output.
        let c = command_container(OP_OPEN_SESSION, 1, &[1]);
        assert_eq!(c.len(), 16);
        assert_eq!(&c[0..4], &16u32.to_le_bytes());
        assert_eq!(&c[4..6], &TYPE_CMD.to_le_bytes());
        assert_eq!(&c[6..8], &OP_OPEN_SESSION.to_le_bytes());
        assert_eq!(&c[8..12], &1u32.to_le_bytes());
        assert_eq!(&c[12..16], &1u32.to_le_bytes());

        let d = data_container(OP_GET_DEVICE_INFO, 2, &[0xAA, 0xBB]);
        assert_eq!(&d[0..4], &14u32.to_le_bytes());
        assert_eq!(&d[4..6], &TYPE_DATA.to_le_bytes());
        assert_eq!(&d[6..8], &OP_GET_DEVICE_INFO.to_le_bytes());
        assert_eq!(&d[8..12], &2u32.to_le_bytes());
        assert_eq!(&d[12..], &[0xAA, 0xBB]);
    }

    #[test]
    fn ptp_string_encoding_is_utf16le_with_null_terminator() {
        // PIMA 15740: u8 character count INCLUDING the terminating null,
        // then the UTF-16LE characters, then the null. An empty string is
        // count=1 + U+0000 (3 bytes) — matches libmtp's packer.
        assert_eq!(ptp_string(""), vec![1, 0, 0]);
        let s = ptp_string("AB");
        assert_eq!(s, vec![3u8, b'A', 0, b'B', 0, 0, 0]);
    }

    #[test]
    fn container_stream_reassembles_split_reads() {
        let a = command_container(OP_OPEN_SESSION, 1, &[1]);
        let b = container(TYPE_RSP, RSP_OK, 1, &[7], &[]);
        let mut stream = ContainerStream::new();
        // Feed both containers split mid-way across three reads.
        let mut joined = a.clone();
        joined.extend_from_slice(&b);
        let (first, rest) = joined.split_at(10);
        let (second, third) = rest.split_at(9);
        stream.push(first);
        assert!(stream.next().is_none());
        stream.push(second);
        let c1 = stream.next().expect("first container after reassembly");
        assert_eq!(c1.typ, TYPE_CMD);
        assert_eq!(c1.code, OP_OPEN_SESSION);
        assert!(stream.next().is_none());
        stream.push(third);
        let c2 = stream.next().expect("second container after reassembly");
        assert_eq!(c2.typ, TYPE_RSP);
        assert_eq!(c2.code, RSP_OK);
        assert_eq!(c2.params, vec![7]);
        assert!(stream.next().is_none());
    }

    #[test]
    fn container_stream_resyncs_on_bogus_length() {
        let mut stream = ContainerStream::new();
        // Bogus length header (0xFFFF_FFFF) followed by a valid container.
        stream.push(&0xFFFF_FFFFu32.to_le_bytes());
        stream.push(&command_container(OP_OPEN_SESSION, 1, &[1]));
        let c = stream.next().expect("resynced container");
        assert_eq!(c.code, OP_OPEN_SESSION);
    }

    #[test]
    fn object_info_dataset_has_documented_layout() {
        let dataset = build_object_info_dataset(0x0001_0001, PARENT_ROOT, "bypass.html", b"hello");
        // 52 fixed bytes + filename + three empty PTP strings (3 bytes each).
        assert_eq!(dataset.len(), 52 + ptp_string("bypass.html").len() + 9);
        assert_eq!(&dataset[0..4], &0x0001_0001u32.to_le_bytes());
        assert_eq!(&dataset[4..6], &OFC_HTML.to_le_bytes());
        assert_eq!(&dataset[6..8], &0u16.to_le_bytes()); // protection
        assert_eq!(&dataset[8..12], &5u32.to_le_bytes()); // compressed size
        assert_eq!(&dataset[38..42], &PARENT_ROOT.to_le_bytes());
        assert_eq!(&dataset[42..44], &0u16.to_le_bytes()); // association type
        assert_eq!(&dataset[44..48], &0u32.to_le_bytes()); // association desc
        // Filename PTP string starts right after the fixed block: its count
        // byte is the character count including the terminating null.
        assert_eq!(dataset[52], ptp_string("bypass.html")[0]);
    }

    #[test]
    fn parse_storage_ids_reads_count_prefixed_array() {
        let mut data = 2u32.to_le_bytes().to_vec();
        data.extend_from_slice(&0x1u32.to_le_bytes());
        data.extend_from_slice(&0x2u32.to_le_bytes());
        assert_eq!(parse_storage_ids(&data), vec![1, 2]);
        assert!(parse_storage_ids(&[]).is_empty());
        // Count larger than the payload must not panic.
        let mut over = 9u32.to_le_bytes().to_vec();
        over.extend_from_slice(&0x1u32.to_le_bytes());
        assert_eq!(parse_storage_ids(&over), vec![1]);
    }

    #[test]
    fn response_names_are_honest() {
        assert_eq!(response_name(RSP_OK), "OK");
        assert_eq!(response_name(0x2002), "GeneralError");
        assert_eq!(response_name(0x2005), "OperationNotSupported");
        assert_eq!(response_name(0x201E), "SessionAlreadyOpened");
        assert_eq!(response_name(0xDEAD), "Unknown");
    }

    #[test]
    fn open_session_refusal_carries_marker_and_code() {
        let e = open_session_refusal(0x2002);
        let msg = e.to_string();
        assert!(msg.contains(SESSION_REFUSED_MARKER), "marker missing: {msg}");
        assert!(msg.contains("0x2002"), "code missing: {msg}");
        // Non-0x2002 refusals must NOT claim a locked screen.
        let e = open_session_refusal(0x201E);
        let msg = e.to_string();
        assert!(!msg.contains(SESSION_REFUSED_MARKER), "false lock claim: {msg}");
        assert!(msg.contains("SessionAlreadyOpened"));
    }

    #[test]
    fn parse_device_info_extracts_identity_and_vendor_ops() {
        let payload = FakeChannel::device_info_payload();
        let info = parse_device_info(&payload, RSP_OK);
        assert_eq!(info.manufacturer, "Samsung");
        assert_eq!(info.model, "SM-A065F");
        assert_eq!(info.serial_number, "R9XW90ABCDE");
        assert_eq!(info.session_response, RSP_OK);
        assert!(info.operations_supported.contains(&0x101B));
        assert_eq!(info.vendor_operations, vec![0xA101]);
    }

    #[test]
    fn browser_launch_success_via_vendor_op() {
        // Device accepts everything: OK on OpenSession, DeviceInfo, and the
        // vendor op.
        let ch = FakeChannel::new(|req| {
            match req.code {
                OP_OPEN_SESSION => vec![FakeChannel::rsp(RSP_OK, &[])],
                OP_GET_DEVICE_INFO => vec![
                    container(
                        TYPE_DATA,
                        OP_GET_DEVICE_INFO,
                        req.tx,
                        &[],
                        &FakeChannel::device_info_payload(),
                    ),
                    FakeChannel::rsp(RSP_OK, &[]),
                ],
                OP_SAMSUNG_BROWSER_LAUNCH => vec![FakeChannel::rsp(RSP_OK, &[])],
                OP_CLOSE_SESSION => vec![FakeChannel::rsp(RSP_OK, &[])],
                _ => vec![FakeChannel::rsp(0x2005, &[])],
            }
        });
        let report = browser_launch_via(ch, 200).expect("launch report");
        assert!(report.launched);
        assert_eq!(report.path, "vendor-op");
        assert_eq!(report.attempts.len(), 1, "send-object skipped after acceptance");
        assert_eq!(report.attempts[0].name, "vendor-op");
        assert!(report.attempts[0].accepted);
        assert_eq!(report.model, "SM-A065F");
        assert_eq!(report.vendor_ops, vec![0xA101]);
        // Every attempt line is in the transcript.
        assert!(report.log.iter().any(|l| l.contains("attempt 1")));
        assert!(report.log.iter().any(|l| l.contains("0x101B")));
    }

    #[test]
    fn open_session_refusal_is_structured_error_not_panic() {
        // FRP/setup screen: Samsung refuses OpenSession with 0x2002.
        let ch = FakeChannel::new(|req| {
            assert_eq!(req.code, OP_OPEN_SESSION, "nothing must be sent past a refusal");
            vec![FakeChannel::rsp(RSP_GENERAL_ERROR, &[])]
        });
        let err = browser_launch_via(ch, 200).expect_err("refusal must be an error");
        let msg = err.to_string();
        assert!(msg.contains(SESSION_REFUSED_MARKER), "marker missing: {msg}");
        assert!(msg.contains("0x2002"), "code missing: {msg}");
    }

    #[test]
    fn vendor_op_unavailable_falls_back_to_send_object() {
        // Vendor op refused (0x2005), but the standard SendObject pair works.
        let handles: std::sync::Mutex<u32> = std::sync::Mutex::new(0);
        let ch = FakeChannel::new(move |req| {
            match req.code {
                OP_OPEN_SESSION => vec![FakeChannel::rsp(RSP_OK, &[])],
                OP_GET_DEVICE_INFO => vec![
                    container(
                        TYPE_DATA,
                        OP_GET_DEVICE_INFO,
                        req.tx,
                        &[],
                        &FakeChannel::device_info_payload(),
                    ),
                    FakeChannel::rsp(RSP_OK, &[]),
                ],
                OP_SAMSUNG_BROWSER_LAUNCH => vec![FakeChannel::rsp(0x2005, &[])],
                OP_GET_STORAGE_IDS => {
                    let mut data = 1u32.to_le_bytes().to_vec();
                    data.extend_from_slice(&0x0001_0001u32.to_le_bytes());
                    vec![
                        container(TYPE_DATA, OP_GET_STORAGE_IDS, req.tx, &[], &data),
                        FakeChannel::rsp(RSP_OK, &[]),
                    ]
                }
                OP_SEND_OBJECT_INFO => {
                    let mut h = handles.lock().unwrap();
                    *h += 1;
                    vec![FakeChannel::rsp(RSP_OK, &[0x0001_0001, PARENT_ROOT, *h])]
                }
                OP_SEND_OBJECT => vec![FakeChannel::rsp(RSP_OK, &[])],
                OP_CLOSE_SESSION => vec![FakeChannel::rsp(RSP_OK, &[])],
                _ => vec![FakeChannel::rsp(0x2005, &[])],
            }
        });
        let report = browser_launch_via(ch, 200).expect("launch report");
        assert!(report.launched);
        assert_eq!(report.path, "send-object");
        assert_eq!(report.attempts.len(), 2);
        assert!(!report.attempts[0].accepted);
        assert_eq!(report.attempts[0].response, "0x2005 OperationNotSupported");
        assert!(report.attempts[1].accepted);
        // The transcript names both attempt paths.
        assert!(report.log.iter().any(|l| l.contains("attempt 2")));
        assert!(report.log.iter().any(|l| l.contains("flashpilot_bypass.html")));
    }

    #[test]
    fn both_paths_refused_reports_none_without_error() {
        let ch = FakeChannel::new(|req| {
            match req.code {
                OP_OPEN_SESSION => vec![FakeChannel::rsp(RSP_OK, &[])],
                OP_GET_DEVICE_INFO => vec![
                    container(
                        TYPE_DATA,
                        OP_GET_DEVICE_INFO,
                        req.tx,
                        &[],
                        &FakeChannel::device_info_payload(),
                    ),
                    FakeChannel::rsp(RSP_OK, &[]),
                ],
                OP_CLOSE_SESSION => vec![FakeChannel::rsp(RSP_OK, &[])],
                _ => vec![FakeChannel::rsp(0x2005, &[])],
            }
        });
        let report = browser_launch_via(ch, 200).expect("report, not an error");
        assert!(!report.launched);
        assert_eq!(report.path, "none");
        assert_eq!(report.attempts.len(), 2);
        assert!(report
            .log
            .iter()
            .any(|l| l.contains("no attempt path was accepted")));
    }

    #[test]
    fn mtp_info_refusal_surfaces_structured_error() {
        // The mtp-info probe itself must distinguish a refused session from
        // "not in MTP mode".
        let ch = FakeChannel::new(|_req| vec![FakeChannel::rsp(RSP_GENERAL_ERROR, &[])]);
        let err = mtp_info_via(ch, 200).expect_err("refusal must be an error");
        assert!(err.to_string().contains(SESSION_REFUSED_MARKER));
    }

    #[test]
    fn mtp_info_success_returns_json_with_session_response() {
        let ch = FakeChannel::new(|req| {
            match req.code {
                OP_OPEN_SESSION => vec![FakeChannel::rsp(RSP_OK, &[])],
                OP_GET_DEVICE_INFO => vec![
                    container(
                        TYPE_DATA,
                        OP_GET_DEVICE_INFO,
                        req.tx,
                        &[],
                        &FakeChannel::device_info_payload(),
                    ),
                    FakeChannel::rsp(RSP_OK, &[]),
                ],
                OP_CLOSE_SESSION => vec![FakeChannel::rsp(RSP_OK, &[])],
                _ => vec![FakeChannel::rsp(0x2005, &[])],
            }
        });
        let out = mtp_info_via(ch, 200).expect("probe json");
        let v: serde_json::Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(v["model"], "SM-A065F");
        assert_eq!(v["session_response"], RSP_OK);
        assert_eq!(v["vendor_operations"][0], 0xA101);
    }

    #[test]
    fn silent_device_reports_no_data_without_panic() {
        // Device answers nothing at all (not even OpenSession).
        let ch = FakeChannel::new(|_req| Vec::new());
        let err = mtp_info_via(ch, 100).expect_err("no data");
        assert!(err.to_string().contains("no MTP DeviceInfo data received"));
    }
}
