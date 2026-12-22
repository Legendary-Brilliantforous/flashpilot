//! USB serial (tty) discovery and raw I/O — Linux only.
//!
//! # Discovery
//! Enumerates serial ports straight from sysfs (`/sys/class/tty/*/device`),
//! resolving the parent USB interface/device directories for VID/PID, the
//! bound kernel driver (cdc_acm, option, qcserial, ...) and the tty node.
//! Rows are correlated with `usb::collect_devices(None)` by busnum/devnum so
//! each port carries the same `mode` label the USB rows use
//! (`filtering::classify_mode`). No /dev scanning, no udevadm needed.
//!
//! # I/O channel
//! Raw termios via `libc`: O_RDWR|O_NOCTTY|O_CLOEXEC, cfmakeraw, fixed baud
//! (default 115200), VMIN=0/VTIME=0 plus `poll()` with a millisecond timeout
//! for reads. Handles live in a global registry; there is **no background
//! reaper — close is explicit** (`serial_close`). Every command that opens a
//! port closes it on all exit paths (session EOF, poke reply, error) so the
//! fd never outlives the operation.
//!
//! # Session protocol (`serial-session`)
//! Mirrors the long-lived Odin agent (stdin/stdout JSON lines): one bridge
//! process opens the port once and serves many requests — the same pattern
//! `python/core/bridge.py::OdinSession` uses for `odin-agent`.
//! ```text
//! → {"status":"ready","port":"/dev/ttyACM0","baud":115200,"handle":1}
//! ← {"cmd":"read","len":256,"timeout_ms":1000}
//! → {"n":3,"bytes_b64":"QVQ=","utf8":"AT"}
//! ← {"cmd":"write","data":"AT\r\n"}      (or data_b64)
//! → {"written":4}
//! ← {"cmd":"close"}                       (or stdin EOF)
//! → {"status":"closed"}
//! ```

use crate::error::{BridgeError, Result};
use serde::Serialize;
use std::collections::HashMap;
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// One discovered USB serial port.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SerialPortInfo {
    /// Device node, e.g. `/dev/ttyACM0`.
    pub port: String,
    /// Bound kernel driver basename (cdc_acm, option, qcserial, ...).
    pub driver: String,
    pub vid: u16,
    pub pid: u16,
    /// USB interface number the tty hangs off (None when unresolved).
    pub iface: Option<u8>,
    /// USB bus number (None when no matching sysfs busnum).
    pub bus: Option<u8>,
    /// USB device address (None when no matching sysfs devnum).
    pub dev: Option<u8>,
    /// Same mode vocabulary as the USB rows (`filtering::classify_mode`).
    pub mode: String,
    /// Stable USB port path (e.g. "1-2") — survives re-enumeration.
    pub usb_path: String,
}

/// Discover USB serial ports from sysfs, correlating with `usb_rows`
/// (the `collect_devices(None)` result) for mode labels and port paths.
pub fn serial_discover() -> Result<Vec<SerialPortInfo>> {
    let rows = match crate::usb::collect_devices(None) {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("[usb-serial] libusb scan failed ({e}); continuing with sysfs only");
            Vec::new()
        }
    };
    serial_discover_from(Path::new("/sys"), &rows)
}

/// CLI-facing JSON discovery (same shape as `usb::detect`): pretty-printed
/// array of [`SerialPortInfo`].
pub fn serial_discover_json() -> Result<String> {
    let ports = serial_discover()?;
    serde_json::to_string_pretty(&ports).map_err(|e| BridgeError::Io(e.to_string()))
}

/// Testable core of [`serial_discover`]: takes the sysfs root and the
/// libusb rows explicitly so unit tests can drive fixture trees.
pub fn serial_discover_from(
    sysfs: &Path,
    usb_rows: &[crate::config::DeviceInfo],
) -> Result<Vec<SerialPortInfo>> {
    let class_tty = sysfs.join("class/tty");
    let entries = std::fs::read_dir(&class_tty).map_err(|e| {
        BridgeError::Io(format!("read {}: {e}", class_tty.display()))
    })?;
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let node = entry.file_name().to_string_lossy().to_string();
        if let Some(info) = describe_port(&entry.path(), &node, usb_rows) {
            out.push(info);
        }
    }
    out.sort_by(|a, b| a.port.cmp(&b.port));
    Ok(out)
}

/// Describe one `/sys/class/tty/<node>` entry as a USB serial port, or None
/// when it is not a USB-attached tty (virtual ttys, legacy ttyS*, broken).
fn describe_port(
    tty_path: &Path,
    node: &str,
    usb_rows: &[crate::config::DeviceInfo],
) -> Option<SerialPortInfo> {
    // A tty class device always has a `dev` file ("major:minor"); parse it to
    // reject stray non-device entries early.
    let dev = std::fs::read_to_string(tty_path.join("dev")).ok()?;
    let mut dev_parts = dev.trim().split(':');
    let _major: u32 = dev_parts.next()?.parse().ok()?;
    let _minor: u32 = dev_parts.next()?.parse().ok()?;

    // `device` → nearest parent device: the USB interface dir for cdc_acm
    // (ttyACM*), the usb-serial port dir for ttyUSB*.
    let dev_dir: PathBuf = std::fs::canonicalize(tty_path.join("device")).ok()?;

    // Walk up from the nearest device: capture the bound driver, the
    // interface number, and stop at the USB device dir (busnum/idVendor).
    // busnum is checked BEFORE driver so the generic "usb" driver on the
    // device dir is never reported as the tty's bound driver.
    let mut driver = String::new();
    let mut iface = None;
    let mut bus = None;
    let mut devnum = None;
    let mut vid = None;
    let mut pid = None;
    let mut usb_dir: Option<PathBuf> = None;
    let mut cur: &Path = dev_dir.as_path();
    loop {
        if cur.join("busnum").exists() {
            bus = read_file_trim(&cur.join("busnum"))?.parse().ok();
            devnum = read_file_trim(&cur.join("devnum")).and_then(|s| s.parse().ok());
            vid = read_file_trim(&cur.join("idVendor"))
                .and_then(|s| u16::from_str_radix(&s, 16).ok());
            pid = read_file_trim(&cur.join("idProduct"))
                .and_then(|s| u16::from_str_radix(&s, 16).ok());
            usb_dir = Some(cur.to_path_buf());
            break;
        }
        if driver.is_empty() {
            if let Ok(target) = cur.join("driver").read_link() {
                driver = target
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
            }
        }
        if iface.is_none() {
            if let Some(text) = read_file_trim(&cur.join("bInterfaceNumber")) {
                // sysfs prints "0x%02x".
                iface = u8::from_str_radix(text.trim_start_matches("0x"), 16).ok();
            }
        }
        match cur.parent() {
            Some(parent) => cur = parent,
            None => break,
        }
    }

    // No USB device ancestor (or unreadable VID) → not a USB tty: skip.
    let (vid, pid) = (vid?, pid?);
    let usb_dir = usb_dir?;

    // Mode + stable port path come from the libusb row when busnum/devnum
    // match; classify_mode keeps the label identical to the USB rows.
    let row = usb_rows
        .iter()
        .find(|d| Some(d.bus) == bus && Some(d.address) == devnum);
    let usb_path_from_dir = usb_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let (mode, usb_path) = match row {
        Some(row) => (
            crate::usb::filtering::classify_mode(row.vid, row.pid, &row.interfaces),
            if row.port_numbers.is_empty() {
                usb_path_from_dir
            } else {
                row.port_numbers.clone()
            },
        ),
        None => (
            crate::usb::filtering::classify_mode(vid, pid, &[]),
            usb_path_from_dir,
        ),
    };

    Some(SerialPortInfo {
        port: format!("/dev/{node}"),
        driver,
        vid,
        pid,
        iface,
        bus,
        dev: devnum,
        mode,
        usb_path,
    })
}

fn read_file_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

// ---------------------------------------------------------------------------
// Serial I/O channel (raw termios + poll)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct SerialHandle {
    fd: RawFd,
    #[allow(dead_code)]
    path: String,
    #[allow(dead_code)]
    baud: u32,
}

static HANDLES: OnceLock<Mutex<HashMap<u64, SerialHandle>>> = OnceLock::new();
static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

fn handles() -> &'static Mutex<HashMap<u64, SerialHandle>> {
    HANDLES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn map_poisoned() -> BridgeError {
    BridgeError::Internal("serial handle registry poisoned".into())
}

/// Open a tty in raw mode. O_RDWR|O_NOCTTY|O_CLOEXEC, cfmakeraw, fixed baud,
/// VMIN=0/VTIME=0 (reads never block; timeouts come from poll()).
/// Returns a handle for [`serial_read`]/[`serial_write`]/[`serial_close`].
pub fn serial_open(path: &str, baud: u32) -> Result<u64> {
    let fd = open_tty(path, baud)?;
    let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    handles()
        .lock()
        .map_err(|_| map_poisoned())?
        .insert(id, SerialHandle { fd, path: path.to_string(), baud });
    Ok(id)
}

fn open_tty(path: &str, baud: u32) -> Result<RawFd> {
    let cpath = std::ffi::CString::new(path).map_err(|_| {
        BridgeError::InvalidArgument("serial port path contains NUL".to_string())
    })?;
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(BridgeError::Io(format!(
            "open {path}: {}",
            std::io::Error::last_os_error()
        )));
    }
    match configure_tty(fd, baud) {
        Ok(()) => Ok(fd),
        Err(e) => {
            unsafe { libc::close(fd) };
            Err(e)
        }
    }
}

fn configure_tty(fd: RawFd, baud: u32) -> Result<()> {
    let speed = baud_constant(baud)?;
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut tio) } != 0 {
        return Err(BridgeError::Io(format!(
            "tcgetattr: {}",
            std::io::Error::last_os_error()
        )));
    }
    unsafe {
        libc::cfmakeraw(&mut tio);
        libc::cfsetispeed(&mut tio, speed);
        libc::cfsetospeed(&mut tio, speed);
        // VMIN=0/VTIME=0: read() returns whatever is buffered (possibly
        // nothing); all timeout logic lives in poll_wait().
        tio.c_cc[libc::VMIN] = 0;
        tio.c_cc[libc::VTIME] = 0;
    }
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &tio) } != 0 {
        return Err(BridgeError::Io(format!(
            "tcsetattr: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(())
}

/// Map a decimal baud rate to a termios speed constant. Linux termios has no
/// constant for the Windows-only rates (14400/28800), so they are rejected.
fn baud_constant(baud: u32) -> Result<libc::speed_t> {
    let c = match baud {
        300 => libc::B300,
        600 => libc::B600,
        1200 => libc::B1200,
        2400 => libc::B2400,
        4800 => libc::B4800,
        9600 => libc::B9600,
        19200 => libc::B19200,
        38400 => libc::B38400,
        57600 => libc::B57600,
        115200 => libc::B115200,
        230400 => libc::B230400,
        460800 => libc::B460800,
        500000 => libc::B500000,
        576000 => libc::B576000,
        921600 => libc::B921600,
        1000000 => libc::B1000000,
        1152000 => libc::B1152000,
        1500000 => libc::B1500000,
        2000000 => libc::B2000000,
        2500000 => libc::B2500000,
        3000000 => libc::B3000000,
        3500000 => libc::B3500000,
        4000000 => libc::B4000000,
        other => {
            return Err(BridgeError::InvalidArgument(format!(
                "unsupported baud {other} (Linux termios rates: 9600, 115200, 921600, ...)"
            )))
        }
    };
    Ok(c)
}

/// Wait until `fd` is ready for `events`, up to `timeout_ms`
/// (i64-clamped). Returns false on timeout.
fn poll_wait(fd: RawFd, events: i16, timeout_ms: u64) -> Result<bool> {
    let timeout = timeout_ms.min(i32::MAX as u64) as i32;
    let mut pfd = libc::pollfd { fd, events, revents: 0 };
    loop {
        let r = unsafe { libc::poll(&mut pfd, 1, timeout) };
        if r < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(BridgeError::Io(format!("poll: {e}")));
        }
        return Ok(r > 0);
    }
}

fn lookup_fd(handle: u64) -> Result<RawFd> {
    let map = handles().lock().map_err(|_| map_poisoned())?;
    let h = map.get(&handle).ok_or_else(|| {
        BridgeError::InvalidArgument(format!(
            "unknown serial handle {handle} (never opened or already closed)"
        ))
    })?;
    Ok(h.fd)
}

/// Read up to `len` bytes from an open serial handle, waiting at most
/// `timeout_ms` for data to arrive. Timeout returns an empty Vec, never an
/// error — probing loops just retry.
pub fn serial_read(handle: u64, len: usize, timeout_ms: u64) -> Result<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let fd = lookup_fd(handle)?;
    if !poll_wait(fd, libc::POLLIN, timeout_ms)? {
        return Ok(Vec::new());
    }
    let mut buf = vec![0u8; len];
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        let e = std::io::Error::last_os_error();
        // EAGAIN/EINTR between poll and read: nothing readable this round.
        if matches!(e.raw_os_error(), Some(libc::EAGAIN) | Some(libc::EINTR)) {
            return Ok(Vec::new());
        }
        return Err(BridgeError::Io(format!("serial read: {e}")));
    }
    buf.truncate(n.max(0) as usize);
    Ok(buf)
}

/// Write all of `data` to an open serial handle; returns the byte count.
pub fn serial_write(handle: u64, data: &[u8]) -> Result<usize> {
    if data.is_empty() {
        return Ok(0);
    }
    let fd = lookup_fd(handle)?;
    let mut written = 0usize;
    while written < data.len() {
        let n = unsafe {
            libc::write(fd, data[written..].as_ptr().cast(), data.len() - written)
        };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EAGAIN) => {
                    if !poll_wait(fd, libc::POLLOUT, 1000)? {
                        return Err(BridgeError::Io(
                            "serial write: device not accepting data (poll timeout)".into(),
                        ));
                    }
                    continue;
                }
                _ => return Err(BridgeError::Io(format!("serial write: {e}"))),
            }
        }
        if n == 0 {
            return Err(BridgeError::Io("serial write made no progress".into()));
        }
        written += n as usize;
    }
    Ok(written)
}

/// Close a serial handle and release the fd. Close is explicit — there is no
/// background reaper. Closing an unknown/already-closed handle is an error so
/// double-close bugs surface instead of silently re-using the id.
pub fn serial_close(handle: u64) -> Result<()> {
    let h = handles()
        .lock()
        .map_err(|_| map_poisoned())?
        .remove(&handle)
        .ok_or_else(|| {
            BridgeError::InvalidArgument(format!(
                "unknown serial handle {handle} (never opened or already closed)"
            ))
        })?;
    unsafe { libc::close(h.fd) };
    Ok(())
}

fn b64(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}

fn b64_decode(text: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .map_err(|e| BridgeError::InvalidArgument(format!("bad base64 data: {e}")))
}

/// One serial-session request → one JSON reply. `Ok(None)` means "close the
/// session". Split out of [`serial_session`] so the protocol is unit-testable
/// against a pty without owning the process stdin.
fn session_line(handle: u64, line: &str) -> Result<Option<serde_json::Value>> {
    let req: serde_json::Value = serde_json::from_str(line)
        .map_err(|e| BridgeError::InvalidArgument(format!("bad json: {e}")))?;
    match req.get("cmd").and_then(|x| x.as_str()).unwrap_or("") {
        "read" => {
            let len = req.get("len").and_then(|x| x.as_u64()).unwrap_or(256) as usize;
            let timeout = req.get("timeout_ms").and_then(|x| x.as_u64()).unwrap_or(1000);
            let data = serial_read(handle, len, timeout)?;
            Ok(Some(serde_json::json!({
                "n": data.len(),
                "bytes_b64": b64(&data),
                "utf8": String::from_utf8_lossy(&data),
            })))
        }
        "write" => {
            let data: Vec<u8> = if let Some(text) = req.get("data_b64").and_then(|x| x.as_str()) {
                b64_decode(text)?
            } else if let Some(text) = req.get("data").and_then(|x| x.as_str()) {
                text.as_bytes().to_vec()
            } else {
                return Err(BridgeError::InvalidArgument(
                    "write needs data_b64 or data".into(),
                ));
            };
            let written = serial_write(handle, &data)?;
            Ok(Some(serde_json::json!({ "written": written })))
        }
        "close" => Ok(None),
        other => Err(BridgeError::InvalidArgument(format!(
            "unknown cmd '{other}' (read|write|close)"
        ))),
    }
}

/// Long-lived serial session: JSON lines on stdin (`read`|`write`|`close`),
/// JSON lines on stdout. One bridge process = one open() = one stable port
/// session, mirroring the `odin-agent` pattern. EOF or `{"cmd":"close"}`
/// ends the loop; the handle is always closed on exit.
pub fn serial_session(port: &str, baud: u32) -> Result<String> {
    use std::io::{BufRead, Write};
    let handle = serial_open(port, baud)?;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "{}",
        serde_json::json!({"status": "ready", "port": port, "baud": baud, "handle": handle})
    );
    let _ = out.flush();

    let mut closed = false;
    for line in std::io::stdin().lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        match session_line(handle, &line) {
            Ok(Some(resp)) => {
                let _ = writeln!(out, "{resp}");
            }
            Ok(None) => {
                let _ = writeln!(out, "{}", serde_json::json!({"status": "closed"}));
                closed = true;
                break;
            }
            Err(e) => {
                let _ = writeln!(out, "{}", serde_json::json!({"error": e.to_string()}));
            }
        }
        let _ = out.flush();
    }
    let _ = out.flush();

    // Explicit close only (no reaper): every session exit path releases the fd.
    let _ = serial_close(handle);
    Ok(serde_json::json!({
        "status": if closed { "closed" } else { "eof" },
        "port": port,
        "baud": baud,
    })
    .to_string())
}

/// One-shot probe: open, send an AT-style command (CR/LF appended when
/// missing), read one reply window, close. Returns JSON with the reply as
/// both raw base64 and lossy UTF-8.
pub fn serial_poke(port: &str, baud: u32, cmd: &str, timeout_ms: u64) -> Result<String> {
    let handle = serial_open(port, baud)?;
    let result = (|| -> Result<serde_json::Value> {
        let mut line = cmd.to_string();
        if !line.ends_with('\r') {
            line.push_str("\r\n");
        }
        let written = serial_write(handle, line.as_bytes())?;
        let reply = serial_read(handle, 512, timeout_ms)?;
        Ok(serde_json::json!({
            "port": port,
            "baud": baud,
            "sent": line,
            "written": written,
            "reply_bytes": reply.len(),
            "reply_b64": b64(&reply),
            "reply": String::from_utf8_lossy(&reply),
        }))
    })();
    let _ = serial_close(handle);
    result.map(|v| v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DeviceInfo, InterfaceInfo};

    fn row(vid: u16, pid: u16, bus: u8, address: u8, port_numbers: &str) -> DeviceInfo {
        DeviceInfo {
            vid,
            pid,
            bus,
            address,
            product: None,
            manufacturer: None,
            serial: None,
            open_error: None,
            interfaces: Vec::new(),
            is_samsung: false,
            configs: 1,
            active_config: 0,
            device_class: 0,
            bcd_usb: 0x0200,
            bcd_device: 0x0100,
            device_speed: 3,
            port_numbers: port_numbers.into(),
            max_packet_size0: 64,
            mode: "other".into(),
        }
    }

    fn write_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn symlink(target: &Path, link: &Path) {
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A real tty for I/O tests: POSIX pty master + slave node path. The
    /// slave behaves like a USB serial port for termios purposes (raw mode,
    /// poll, read/write all work), so the full channel is exercised without
    /// hardware.
    fn pty_pair() -> (RawFd, String) {
        use std::ffi::CStr;
        let master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
        assert!(master >= 0, "posix_openpt: {}", std::io::Error::last_os_error());
        assert_eq!(unsafe { libc::grantpt(master) }, 0);
        assert_eq!(unsafe { libc::unlockpt(master) }, 0);
        let mut name_buf = [0u8; 256];
        let rc = unsafe {
            libc::ptsname_r(master, name_buf.as_mut_ptr().cast(), name_buf.len())
        };
        assert_eq!(rc, 0, "ptsname_r: {}", std::io::Error::last_os_error());
        let slave = unsafe { CStr::from_ptr(name_buf.as_ptr().cast()) }
            .to_string_lossy()
            .to_string();
        (master, slave)
    }

    /// Drain exactly `want` bytes from a pty master (data is already queued
    /// by the writer side).
    fn drain_master(master: RawFd, want: usize) -> Vec<u8> {
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while seen.len() < want && std::time::Instant::now() < deadline {
            let mut buf = [0u8; 64];
            let n = unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                seen.extend_from_slice(&buf[..n as usize]);
            }
        }
        seen
    }

    /// MTK preloader VCOM shape: ttyACM0 under an interface dir whose driver
    /// is cdc_acm; libusb row present → mode label matches the USB rows.
    #[test]
    fn sysfs_fixture_discovers_cdc_acm_port_with_row_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let sysfs = tmp.path();
        let iface = sysfs.join("devices/usb1/1-2/1-2:1.0");
        let tty = iface.join("tty/ttyACM0");
        write_file(&tty.join("dev"), "166:0\n");
        write_file(&iface.join("bInterfaceNumber"), "0x00\n");
        symlink(Path::new("/sys/bus/usb/drivers/cdc_acm"), &iface.join("driver"));
        let usb = sysfs.join("devices/usb1/1-2");
        write_file(&usb.join("busnum"), "1\n");
        write_file(&usb.join("devnum"), "5\n");
        write_file(&usb.join("idVendor"), "0e8d\n");
        write_file(&usb.join("idProduct"), "2000\n");
        // Absolute-style device link (canonicalize resolves either form).
        symlink(&iface, &tty.join("device"));
        // The class entry discovery walks.
        symlink(&tty, &sysfs.join("class/tty/ttyACM0"));

        let rows = vec![row(0x0e8d, 0x2000, 1, 5, "1-2")];
        let found = serial_discover_from(sysfs, &rows).unwrap();
        assert_eq!(found.len(), 1);
        let p = &found[0];
        assert_eq!(p.port, "/dev/ttyACM0");
        assert_eq!(p.driver, "cdc_acm");
        assert_eq!(p.vid, 0x0e8d);
        assert_eq!(p.pid, 0x2000);
        assert_eq!(p.iface, Some(0));
        assert_eq!(p.bus, Some(1));
        assert_eq!(p.dev, Some(5));
        // classify_mode(0x0e8d, 0x2000) — preloader, same as the USB rows.
        assert_eq!(p.mode, "mediatek-preloader");
        assert_eq!(p.usb_path, "1-2");
    }

    /// ttyUSB shape: `device` points at the usb-serial port dir (no driver
    /// link here in this fixture) — the walk-up must find the option driver
    /// on the interface dir; with no libusb row the mode comes from
    /// classify_mode(vid, pid, &[]) and usb_path from the USB dir name.
    #[test]
    fn sysfs_fixture_discovers_option_port_without_row() {
        let tmp = tempfile::tempdir().unwrap();
        let sysfs = tmp.path();
        let iface = sysfs.join("devices/usb1/1-3/1-3:1.0");
        let port_dir = iface.join("ttyUSB0");
        let tty = port_dir.join("tty/ttyUSB0");
        write_file(&tty.join("dev"), "188:0\n");
        write_file(&iface.join("bInterfaceNumber"), "0x01\n");
        symlink(Path::new("/sys/bus/usb-serial/drivers/option"), &iface.join("driver"));
        let usb = sysfs.join("devices/usb1/1-3");
        write_file(&usb.join("busnum"), "1\n");
        write_file(&usb.join("devnum"), "7\n");
        write_file(&usb.join("idVendor"), "1782\n");
        write_file(&usb.join("idProduct"), "4d00\n");
        symlink(&port_dir, &tty.join("device"));
        symlink(&tty, &sysfs.join("class/tty/ttyUSB0"));

        let found = serial_discover_from(sysfs, &[]).unwrap();
        assert_eq!(found.len(), 1);
        let p = &found[0];
        assert_eq!(p.port, "/dev/ttyUSB0");
        assert_eq!(p.driver, "option");
        assert_eq!(p.vid, 0x1782);
        assert_eq!(p.pid, 0x4d00);
        assert_eq!(p.iface, Some(1));
        assert_eq!(p.mode, "spd");
        assert_eq!(p.usb_path, "1-3");
    }

    /// Virtual/legacy ttys (ttyS0 has no USB ancestor) must be skipped, and a
    /// garbage idVendor must not produce a broken row.
    #[test]
    fn non_usb_and_unreadable_ttys_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let sysfs = tmp.path();

        // ttyS0: platform device, no busnum anywhere up the chain.
        let s0 = sysfs.join("devices/platform/serial8250/tty/ttyS0");
        write_file(&s0.join("dev"), "4:64\n");
        symlink(&sysfs.join("devices/platform/serial8250"), &s0.join("device"));
        symlink(&s0, &sysfs.join("class/tty/ttyS0"));

        // ttyACM9: USB ancestor with an unparseable idVendor.
        let iface = sysfs.join("devices/usb2/2-1/2-1:1.0");
        let acm = iface.join("tty/ttyACM9");
        write_file(&acm.join("dev"), "166:9\n");
        let usb = sysfs.join("devices/usb2/2-1");
        write_file(&usb.join("busnum"), "2\n");
        write_file(&usb.join("devnum"), "3\n");
        write_file(&usb.join("idVendor"), "zzzz\n");
        write_file(&usb.join("idProduct"), "2000\n");
        symlink(&iface, &acm.join("device"));
        symlink(&acm, &sysfs.join("class/tty/ttyACM9"));

        let found = serial_discover_from(sysfs, &[]).unwrap();
        assert!(found.is_empty());
    }

    #[test]
    fn baud_constants_cover_linux_rates_and_reject_windows_only() {
        assert_eq!(baud_constant(115200).unwrap(), libc::B115200);
        assert_eq!(baud_constant(9600).unwrap(), libc::B9600);
        assert_eq!(baud_constant(921600).unwrap(), libc::B921600);
        for bad in [0, 1, 14400, 28800, 12345] {
            assert!(baud_constant(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn unknown_handle_errors_on_read_write_and_double_close() {
        let ghost = u64::MAX;
        assert!(serial_read(ghost, 8, 1).is_err());
        assert!(serial_write(ghost, b"x").is_err());
        assert!(serial_close(ghost).is_err());
    }

    /// Real I/O round-trip over a pty: open slave via serial_open (raw
    /// termios), write from the handle, read on the master; then read with a
    /// short timeout on the handle (no data → empty Vec, not an error).
    #[test]
    fn pty_roundtrip_open_write_read_close() {
        let (master, slave_path) = pty_pair();
        let handle = serial_open(&slave_path, 115200).expect("serial_open on pty");

        // write from the handle → readable on the master side
        assert_eq!(serial_write(handle, b"AT\r\n").unwrap(), 4);
        assert_eq!(drain_master(master, 4), b"AT\r\n".to_vec());

        // no data pending → poll timeout returns an empty read, not an error
        let quiet = serial_read(handle, 32, 100).unwrap();
        assert!(quiet.is_empty());

        assert!(serial_close(handle).is_ok());
        // double close must fail (fd may already be reused by another test)
        assert!(serial_close(handle).is_err());
        unsafe { libc::close(master) };
    }

    /// The JSON-lines protocol: write/read/close as the Python session
    /// driver would issue them, plus the unknown-cmd error path.
    #[test]
    fn session_line_protocol_write_read_close() {
        let (master, slave_path) = pty_pair();
        let handle = serial_open(&slave_path, 115200).unwrap();

        // unknown command → error, session stays alive
        let err = session_line(handle, r#"{"cmd":"dance"}"#).unwrap_err();
        assert!(err.to_string().contains("unknown cmd 'dance'"));

        // bad json → error, session stays alive
        let err = session_line(handle, "not json").unwrap_err();
        assert!(err.to_string().contains("bad json"));

        // write (utf8), then drain from the master, then read back what the
        // master side writes.
        let resp = session_line(handle, r#"{"cmd":"write","data":"ATI"}"#).unwrap();
        assert_eq!(resp.unwrap().get("written").and_then(|v| v.as_i64()), Some(3));
        assert_eq!(drain_master(master, 3), b"ATI".to_vec());

        unsafe { libc::write(master, b"OK\r\n".as_ptr().cast(), 4) };
        let resp = session_line(handle, r#"{"cmd":"read","len":16,"timeout_ms":1000}"#)
            .unwrap()
            .unwrap();
        assert_eq!(resp.get("n").and_then(|v| v.as_i64()), Some(4));
        assert_eq!(resp.get("utf8").and_then(|v| v.as_str()), Some("OK\r\n"));

        // close → None (ends the session loop); serial_session then calls
        // serial_close itself, so here the handle is still open.
        assert!(session_line(handle, r#"{"cmd":"close"}"#).unwrap().is_none());
        assert!(serial_close(handle).is_ok(), "close releases the open handle");
        assert!(serial_close(handle).is_err(), "double close must error");
        unsafe { libc::close(master) };
    }

    #[test]
    fn serial_poke_closes_on_open_failure_and_reports_missing_port() {
        // /dev/null is not a tty → tcgetattr fails → open_tty must close the
        // fd and surface an Io error. The handle is never inserted into the
        // registry (open_tty fails before the insert), so a failed poke can
        // never leak one — verified structurally by the registry still
        // working afterwards (the global count is racy under parallel tests,
        // so it is deliberately not compared here).
        let err = serial_poke("/dev/null", 115200, "AT", 50).unwrap_err();
        assert!(err.to_string().contains("tcgetattr"), "unexpected: {err}");
        let err = serial_poke("/dev/does-not-exist-xyz", 115200, "AT", 50).unwrap_err();
        assert!(err.to_string().contains("open /dev/does-not-exist-xyz"));
        // Registry still healthy after both failures: a fresh open/close
        // cycle on a real tty works end to end.
        let (master, slave_path) = pty_pair();
        let probe = serial_open(&slave_path, 115200);
        assert!(probe.is_ok(), "registry must accept a fresh open after failures");
        assert!(serial_close(probe.unwrap()).is_ok());
        unsafe { libc::close(master) };
    }

    #[test]
    fn mode_labels_come_from_classify_mode_not_a_new_table() {
        // Guard the reuse contract: an EDL (05c6:9008) serial row must carry
        // exactly the USB-row mode string.
        let tmp = tempfile::tempdir().unwrap();
        let sysfs = tmp.path();
        let iface = sysfs.join("devices/usb1/1-4/1-4:1.0");
        let tty = iface.join("tty/ttyUSB0");
        write_file(&tty.join("dev"), "188:1\n");
        write_file(&iface.join("bInterfaceNumber"), "0x00\n");
        let usb = sysfs.join("devices/usb1/1-4");
        write_file(&usb.join("busnum"), "1\n");
        write_file(&usb.join("devnum"), "9\n");
        write_file(&usb.join("idVendor"), "05c6\n");
        write_file(&usb.join("idProduct"), "9008\n");
        symlink(&iface, &tty.join("device"));
        symlink(&tty, &sysfs.join("class/tty/ttyUSB0"));

        let interfaces = vec![InterfaceInfo {
            number: 0,
            class: 255,
            subclass: 255,
            protocol: 255,
            endpoints: vec![],
        }];
        let rows = vec![DeviceInfo {
            interfaces,
            ..row(0x05c6, 0x9008, 1, 9, "1-4")
        }];
        let found = serial_discover_from(sysfs, &rows).unwrap();
        assert_eq!(found[0].mode, "qualcomm-edl");
    }
}
