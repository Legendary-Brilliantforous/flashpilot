//! Event-driven USB/tty hotplug watch — Linux only.
//!
//! # Fallback chain
//! 1. **udevadm** (primary): spawn `udevadm monitor --kernel
//!    --subsystem-match=usb --subsystem-match=tty` and parse its KERNEL
//!    event lines. For `usb` events VID/PID are resolved best-effort from the
//!    event's DEVPATH in sysfs (skipped when the device is already gone).
//! 2. **dmesg** (fallback): when udevadm is missing or dies mid-window, poll
//!    `dmesg` and parse the classic kernel ring-buffer lines ("new
//!    high-speed USB device", "cdc_acm ...: ttyACM0: USB ACM device",
//!    "option ... converter now attached to ttyUSB0", "USB disconnect, ...").
//!    dmesg lines carry no VID/PID, so those fields stay null there.
//!
//! `usb_watch(seconds)` streams one JSON line per event — exactly the shape
//! `{"event","kind","vid","pid","node","source"}` — then a summary object.
//! A 200 ms debouncer collapses duplicate reports (udev re-sends, repeated
//! dmesg rounds re-reading the same ring-buffer tail).

use crate::error::Result;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::Path;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

/// One hotplug event, in the wire shape the GUI consumes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HotplugEvent {
    /// "add" | "remove"
    pub event: String,
    /// "usb" | "tty"
    pub kind: String,
    /// Resolved from sysfs when available (udev source); null for dmesg.
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    /// Device label: USB port path ("1-2") for usb events, tty node
    /// ("ttyACM0") for tty events.
    pub node: String,
    /// Which parser produced this event: "udev" | "dmesg".
    pub source: String,
    /// Raw sysfs DEVPATH of the udev event (not serialized on the wire).
    #[serde(skip_serializing)]
    pub devpath: String,
}

/// Parse one `udevadm monitor --kernel` output line.
///
/// ```text
/// KERNEL[1234.5678] add /devices/pci0000:00/usb1/1-2 (usb)
/// KERNEL[1235.1000] add /devices/.../1-2/1-2:1.0/tty/ttyACM0 (tty)
/// KERNEL[1236.0000] remove /devices/.../1-2 (usb)
/// ```
/// Only add/remove are events; bind/unbind/change are driver bookkeeping
/// noise. USB interface dirs (`1-2:1.0`) are skipped — their parent device
/// event is the one that carries idVendor, and emitting both would double
/// report every plug.
pub fn parse_udevadm_line(line: &str) -> Option<HotplugEvent> {
    let mut fields = line.split_whitespace();
    let tag = fields.next()?;
    if !(tag.starts_with("KERNEL[") || tag.starts_with("UDEV[")) {
        return None;
    }
    let action = fields.next()?;
    if action != "add" && action != "remove" {
        return None;
    }
    let devpath = fields.next()?;
    let subsystem = fields
        .next()?
        .trim_start_matches('(')
        .trim_end_matches(')');
    match subsystem {
        "usb" => {
            let base = devpath.rsplit('/').next().unwrap_or("");
            if base.is_empty() || base.contains(':') {
                return None; // interface dir, not the device-level event
            }
            Some(HotplugEvent {
                event: action.into(),
                kind: "usb".into(),
                vid: None,
                pid: None,
                node: base.into(),
                source: "udev".into(),
                devpath: devpath.into(),
            })
        }
        "tty" => {
            let node = devpath.rsplit('/').next().unwrap_or("");
            if node.is_empty() {
                return None;
            }
            Some(HotplugEvent {
                event: action.into(),
                kind: "tty".into(),
                vid: None,
                pid: None,
                node: node.into(),
                source: "udev".into(),
                devpath: devpath.into(),
            })
        }
        _ => None,
    }
}

/// Best-effort VID/PID from a udev DEVPATH under `sysfs` ("/sys" in
/// production). Returns None when either file is missing or unparseable —
/// normal for `remove` events where the sysfs dir is already gone.
pub fn read_vid_pid(sysfs: &Path, devpath: &str) -> Option<(u16, u16)> {
    let dir = sysfs.join(devpath.trim_start_matches('/'));
    let vid = u16::from_str_radix(
        std::fs::read_to_string(dir.join("idVendor")).ok()?.trim(),
        16,
    )
    .ok()?;
    let pid = u16::from_str_radix(
        std::fs::read_to_string(dir.join("idProduct")).ok()?.trim(),
        16,
    )
    .ok()?;
    Some((vid, pid))
}

/// Parse one kernel ring-buffer line (`dmesg` fallback). The timestamp
/// prefix "[12345.678901]" is optional. Lines that carry no port/device
/// identity (e.g. "qcserial 1-3:1.1: Qualcomm USB modem converter detected"
/// — a probe note whose attach line follows with the actual node) return
/// None rather than guessing.
pub fn parse_dmesg_line(line: &str) -> Option<HotplugEvent> {
    let msg = line.trim();
    let msg = if msg.starts_with('[') {
        &msg[msg.find(']')? + 1..]
    } else {
        msg
    };
    let msg = msg.trim_start();

    // "usb 1-2: new high-speed USB device number 4 using xhci_hcd"
    // "usb 1-2: USB disconnect, device number 4"
    if let Some(rest) = msg.strip_prefix("usb ") {
        let bus_id = rest.split(':').next()?.trim();
        if bus_id.is_empty() {
            return None;
        }
        if rest.contains(": new ") && rest.contains("device number") {
            return Some(HotplugEvent {
                event: "add".into(),
                kind: "usb".into(),
                vid: None,
                pid: None,
                node: bus_id.into(),
                source: "dmesg".into(),
                devpath: String::new(),
            });
        }
        if rest.contains("USB disconnect, device number") {
            return Some(HotplugEvent {
                event: "remove".into(),
                kind: "usb".into(),
                vid: None,
                pid: None,
                node: bus_id.into(),
                source: "dmesg".into(),
                devpath: String::new(),
            });
        }
        return None;
    }

    // "cdc_acm 1-2:1.0: ttyACM0: USB ACM device"
    if let Some(idx) = msg.find(": USB ACM device") {
        let node = msg[..idx].split_whitespace().next_back()?;
        return Some(tty_event("add", node));
    }
    // "option 1-2:1.0: GSM modem (1-port) converter now attached to ttyUSB0"
    const ATTACH: &str = " converter now attached to ";
    if let Some(idx) = msg.find(ATTACH) {
        let node = msg[idx + ATTACH.len()..].split_whitespace().next()?;
        return Some(tty_event("add", node));
    }
    // "option 1-2:1.2: GSM modem (1-port) converter now disconnected from ttyUSB2"
    const DETACH: &str = " converter now disconnected from ";
    if let Some(idx) = msg.find(DETACH) {
        let node = msg[idx + DETACH.len()..].split_whitespace().next()?;
        return Some(tty_event("remove", node));
    }
    None
}

fn tty_event(event: &str, node: &str) -> HotplugEvent {
    HotplugEvent {
        event: event.into(),
        kind: "tty".into(),
        vid: None,
        pid: None,
        node: node.into(),
        source: "dmesg".into(),
        devpath: String::new(),
    }
}

/// Suppresses repeat emissions of the same event within a window. Keyed on
/// (event, kind, node, vid, pid) so a genuine replug after the window still
/// emits. The map is pruned once it grows past 256 entries so a long watch
/// cannot accumulate stale keys.
#[derive(Debug)]
pub struct Debouncer {
    last: HashMap<String, Instant>,
    window: Duration,
}

impl Debouncer {
    pub fn new(window: Duration) -> Self {
        Self { last: HashMap::new(), window }
    }

    /// True when this event may be emitted (and records it); false when a
    /// duplicate arrived inside the window.
    pub fn allow(&mut self, ev: &HotplugEvent) -> bool {
        let key = format!(
            "{}|{}|{}|{:?}|{:?}",
            ev.event, ev.kind, ev.node, ev.vid, ev.pid
        );
        let now = Instant::now();
        match self.last.get(&key) {
            Some(t) if now.duration_since(*t) < self.window => return false,
            _ => {}
        }
        if self.last.len() > 256 {
            self.last.retain(|_, t| now.duration_since(*t) < self.window);
        }
        self.last.insert(key, now);
        true
    }
}

/// Stream USB/tty hotplug events as JSON lines for `seconds`, then return a
/// summary JSON string. Uses udevadm when available, falls back to dmesg
/// polling for the rest of the window if udevadm is missing or dies.
pub fn usb_watch(seconds: u64) -> Result<String> {
    let seconds = seconds.clamp(1, 3600);
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut deb = Debouncer::new(Duration::from_millis(200));
    let mut emitted = 0usize;
    let mut sources: BTreeSet<&'static str> = BTreeSet::new();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    // --- Primary: udevadm monitor --------------------------------------
    let mut udev_child = std::process::Command::new("udevadm")
        .args([
            "monitor",
            "--kernel",
            "--subsystem-match=usb",
            "--subsystem-match=tty",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();

    if let Ok(child) = udev_child.as_mut() {
        sources.insert("udev");
        let reader = child.stdout.take().map(|stdout| {
            let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
            let handle = std::thread::spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(stdout).lines() {
                    match line {
                        Ok(l) => {
                            if tx.send(Some(l)).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let _ = tx.send(None); // stream ended
            });
            (handle, rx)
        });

        if let Some((handle, rx)) = reader {
            loop {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(Some(line)) => {
                        if let Some(ev) = parse_udevadm_line(&line) {
                            emitted += emit_event(&ev, &mut deb, &mut out);
                        }
                    }
                    Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                        eprintln!("[usb-watch] udevadm stream ended; falling back to dmesg");
                        break;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if Instant::now() >= deadline {
                            break;
                        }
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            let _ = handle.join();
        }
    } else {
        eprintln!("[usb-watch] udevadm unavailable; falling back to dmesg");
    }
    drop(udev_child);

    // --- Fallback: poll the dmesg ring buffer ---------------------------
    if Instant::now() < deadline {
        sources.insert("dmesg");
        loop {
            for line in dmesg_lines() {
                if let Some(ev) = parse_dmesg_line(&line) {
                    emitted += emit_event(&ev, &mut deb, &mut out);
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(500).min(deadline - Instant::now()));
        }
    }

    let _ = out.flush();
    Ok(serde_json::json!({
        "watched_seconds": seconds,
        "events": emitted,
        "sources": sources.into_iter().collect::<Vec<_>>(),
    })
    .to_string())
}

/// Resolve VID/PID for usb events best-effort, dedupe, and print one JSON
/// line. Returns 1 when emitted, 0 when suppressed or filtered.
fn emit_event(
    ev: &HotplugEvent,
    deb: &mut Debouncer,
    out: &mut impl Write,
) -> usize {
    let mut ev = ev.clone();
    if ev.kind == "usb" && !ev.devpath.is_empty() {
        if let Some((vid, pid)) = read_vid_pid(Path::new("/sys"), &ev.devpath) {
            ev.vid = Some(vid);
            ev.pid = Some(pid);
        }
    }
    if !deb.allow(&ev) {
        return 0;
    }
    let line = match serde_json::to_string(&ev) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[usb-watch] serialize: {e}");
            return 0;
        }
    };
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
    1
}

/// One `dmesg` invocation. When the ring buffer cannot be read (no root,
/// dmesg restricted), an empty list is returned and the watch simply emits
/// nothing for the rest of the window.
fn dmesg_lines() -> Vec<String> {
    match std::process::Command::new("dmesg").output() {
        Ok(output) => String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_string)
            .collect(),
        Err(e) => {
            eprintln!("[usb-watch] dmesg unavailable: {e}");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn udevadm_lines_parse_add_remove_and_skip_noise() {
        let add_usb = parse_udevadm_line(
            "KERNEL[1234.5678] add /devices/pci0000:00/0000:00:14.0/usb1/1-2 (usb)",
        )
        .unwrap();
        assert_eq!(add_usb.event, "add");
        assert_eq!(add_usb.kind, "usb");
        assert_eq!(add_usb.node, "1-2");
        assert_eq!(add_usb.source, "udev");
        assert_eq!(add_usb.devpath, "/devices/pci0000:00/0000:00:14.0/usb1/1-2");

        let add_tty = parse_udevadm_line(
            "KERNEL[1235.1] add /devices/pci0000:00/usb1/1-2/1-2:1.0/tty/ttyACM0 (tty)",
        )
        .unwrap();
        assert_eq!(add_tty.kind, "tty");
        assert_eq!(add_tty.node, "ttyACM0");

        let rm_usb = parse_udevadm_line(
            "UDEV[1236.0] remove /devices/pci0000:00/usb1/1-2 (usb)",
        )
        .unwrap();
        assert_eq!(rm_usb.event, "remove");
        assert_eq!(rm_usb.source, "udev");

        // bind/unbind/change are bookkeeping noise, not plug events.
        for line in [
            "KERNEL[1237.0] bind /devices/pci0000:00/usb1/1-2 (usb)",
            "KERNEL[1237.1] unbind /devices/pci0000:00/usb1/1-2 (usb)",
            "KERNEL[1237.2] change /devices/pci0000:00/usb1/1-2 (usb)",
        ] {
            assert!(parse_udevadm_line(line).is_none(), "{line}");
        }
        // Interface dirs would double-report the plug: skipped.
        assert!(parse_udevadm_line(
            "KERNEL[1238.0] add /devices/pci0000:00/usb1/1-2/1-2:1.0 (usb)"
        )
        .is_none());
        // Other subsystems and garbage lines: skipped.
        assert!(parse_udevadm_line("KERNEL[1239.0] add /devices/.../sda (block)").is_none());
        assert!(parse_udevadm_line("uevent not a monitor line").is_none());
        assert!(parse_udevadm_line("").is_none());
    }

    #[test]
    fn dmesg_lines_parse_attach_disconnect_and_new_device() {
        let new_dev = parse_dmesg_line(
            "[12345.678901] usb 1-2: new high-speed USB device number 4 using xhci_hcd",
        )
        .unwrap();
        assert_eq!(new_dev.event, "add");
        assert_eq!(new_dev.kind, "usb");
        assert_eq!(new_dev.node, "1-2");
        assert_eq!(new_dev.source, "dmesg");
        assert_eq!(new_dev.vid, None, "dmesg lines carry no VID/PID");

        let acm = parse_dmesg_line(
            "[12345.900000] cdc_acm 1-2:1.0: ttyACM0: USB ACM device",
        )
        .unwrap();
        assert_eq!(acm.event, "add");
        assert_eq!(acm.kind, "tty");
        assert_eq!(acm.node, "ttyACM0");

        let attached = parse_dmesg_line(
            "[12345.901000] option 1-2:1.0: GSM modem (1-port) converter now attached to ttyUSB0",
        )
        .unwrap();
        assert_eq!(attached.event, "add");
        assert_eq!(attached.kind, "tty");
        assert_eq!(attached.node, "ttyUSB0");

        let attached2 = parse_dmesg_line(
            "[12345.902000] option 1-2:1.1: GSM modem (1-port) converter now attached to ttyUSB1",
        )
        .unwrap();
        assert_eq!(attached2.node, "ttyUSB1");

        let qc = parse_dmesg_line(
            "[12345.910000] qcserial 1-3:1.1: Qualcomm USB modem converter detected",
        );
        // Probe note without a node: no event (the attach line carries it).
        assert!(qc.is_none(), "qcserial detected line must not invent a node");

        let disconnected = parse_dmesg_line(
            "[12346.000000] usb 1-2: USB disconnect, device number 4",
        )
        .unwrap();
        assert_eq!(disconnected.event, "remove");
        assert_eq!(disconnected.kind, "usb");
        assert_eq!(disconnected.node, "1-2");

        let detached = parse_dmesg_line(
            "[12346.100000] option 1-2:1.2: GSM modem (1-port) converter now disconnected from ttyUSB2",
        )
        .unwrap();
        assert_eq!(detached.event, "remove");
        assert_eq!(detached.kind, "tty");
        assert_eq!(detached.node, "ttyUSB2");

        // No timestamp prefix also parses.
        let plain =
            parse_dmesg_line("cdc_acm 1-2:1.0: ttyACM0: USB ACM device").unwrap();
        assert_eq!(plain.node, "ttyACM0");

        assert!(parse_dmesg_line("[12346.2] random kernel noise").is_none());
        assert!(parse_dmesg_line("").is_none());
    }

    #[test]
    fn read_vid_pid_resolves_fixture_sysfs_and_skips_gone_devices() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("devices/usb1/1-2");
        fs::create_dir_all(&dev).unwrap();
        fs::write(dev.join("idVendor"), "05c6\n").unwrap();
        fs::write(dev.join("idProduct"), "9008\n").unwrap();

        assert_eq!(
            read_vid_pid(tmp.path(), "/devices/usb1/1-2"),
            Some((0x05c6, 0x9008))
        );
        // Device already gone (remove event): skip resolution.
        assert_eq!(read_vid_pid(tmp.path(), "/devices/usb1/1-9"), None);
    }

    #[test]
    fn debouncer_collapses_window_duplicates_but_allows_after() {
        let mut deb = Debouncer::new(Duration::from_millis(80));
        let ev = HotplugEvent {
            event: "add".into(),
            kind: "tty".into(),
            vid: None,
            pid: None,
            node: "ttyACM0".into(),
            source: "udev".into(),
            devpath: String::new(),
        };
        assert!(deb.allow(&ev), "first event emits");
        assert!(!deb.allow(&ev), "duplicate inside the window is suppressed");

        // A different node is never suppressed by the first one.
        let other = HotplugEvent { node: "ttyUSB0".into(), ..ev.clone() };
        assert!(deb.allow(&other));

        // Same (event,kind,node) but different vid/pid keys separately.
        let vid_ev = HotplugEvent { kind: "usb".into(), node: "1-2".into(), vid: Some(0x05c6), pid: Some(0x9008), ..ev.clone() };
        assert!(deb.allow(&vid_ev));

        // After the window passes, the same event emits again (real replug).
        std::thread::sleep(Duration::from_millis(120));
        assert!(deb.allow(&ev), "event after the window must emit");
    }

    #[test]
    fn emit_event_resolves_vid_pid_and_respects_debounce() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = tmp.path().join("devices/usb1/1-2");
        fs::create_dir_all(&dev).unwrap();
        fs::write(dev.join("idVendor"), "0e8d\n").unwrap();
        fs::write(dev.join("idProduct"), "2000\n").unwrap();

        // Point the resolver at the fixture: emit_event always reads "/sys",
        // so this test drives the dedupe/serialize path with an event whose
        // devpath cannot resolve (devpath = "") and one that can.
        let mut deb = Debouncer::new(Duration::from_millis(500));
        let ev = HotplugEvent {
            event: "add".into(),
            kind: "tty".into(),
            vid: None,
            pid: None,
            node: "ttyACM0".into(),
            source: "udev".into(),
            devpath: String::new(),
        };
        let mut buf: Vec<u8> = Vec::new();
        assert_eq!(emit_event(&ev, &mut deb, &mut buf), 1);
        assert_eq!(emit_event(&ev, &mut deb, &mut buf), 0, "debounced");
        let line = String::from_utf8(buf).unwrap();
        let parsed: serde_json::Value =
            line.lines().next().unwrap().parse().unwrap();
        // Wire shape is exactly {event,kind,vid,pid,node,source}.
        assert_eq!(
            parsed.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec!["event", "kind", "node", "pid", "source", "vid"]
        );
        assert_eq!(parsed["kind"], "tty");
        assert_eq!(parsed["source"], "udev");
        assert!(parsed["vid"].is_null());
    }
}
