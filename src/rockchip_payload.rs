//! Rockchip boot-payload resolution (DDR init + usbplug).
//!
//! MaskROM has no DRAM and no flash access: the host must upload two stages
//! before any LBA command works. They are **two files**, not one container:
//!
//! * `*_ddr_*.bin` — DRAM controller init and training, sent as vendor request
//!   `0x0471`.
//! * `*_usbplug_*.bin` — the USB loader firmware, sent as `0x0472`.
//!
//! `boot_merger` concatenates exactly these two into `MiniLoaderAll.bin`; doing
//! the split ourselves means each stage is validated and reported separately.
//!
//! The DDR blob is SoC *and* DRAM-part specific. A mismatched one does not fail
//! loudly — DRAM never trains and every later command times out — so this
//! module refuses to pick between two candidate DDR images instead of guessing.

use std::path::{Path, PathBuf};

use crate::error::{BridgeError, Result};

/// The SoCs the repository ships payloads for.
const BUNDLED_SOCS: &[&str] = &["rk3288", "rk3326", "rk3399", "rk3566", "rk3568", "rk3588"];

/// A resolved pair of boot stages.
#[derive(Debug, Clone)]
pub struct RkPayloadSet {
    pub soc: String,
    pub ddr: PathBuf,
    pub ddr_bytes: Vec<u8>,
    pub usbplug: PathBuf,
    pub usbplug_bytes: Vec<u8>,
}

/// Directories searched for `<soc>/` payload folders, most specific first.
fn payload_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    };

    if let Ok(dir) = std::env::var("FLASHPILOT_ROCKCHIP_DIR") {
        if !dir.is_empty() {
            push(PathBuf::from(dir));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            push(parent.join("payloads/rockchip"));
        }
    }
    push(PathBuf::from("/usr/share/flashpilot/payloads/rockchip"));
    push(PathBuf::from("/usr/share/flashpilot/root/tools/rockchip"));
    // Development builds only: never bake the build machine's path into a
    // release binary (same policy as the MTK payload resolver).
    #[cfg(debug_assertions)]
    push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("payloads/rockchip"));

    dirs
}

/// Canonical form: lowercase `rk` + four hex digits. Accepts `3566`,
/// `rk3566`, `RK-3566` is rejected (the `-` is not a SoC name separator we
/// want to silently absorb).
fn normalize_soc(soc: &str) -> Result<String> {
    let t = soc.trim().to_ascii_lowercase();
    let digits = t.strip_prefix("rk").unwrap_or(&t);
    if digits.len() != 4 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(BridgeError::InvalidArgument(format!(
            "unrecognised Rockchip SoC '{soc}'; expected a 4-digit code such as rk3566"
        )));
    }
    Ok(format!("rk{digits}"))
}

fn known_socs() -> &'static [&'static str] {
    BUNDLED_SOCS
}

/// Resolve both stages for `soc` from the first directory that has them.
pub fn resolve(soc: &str) -> Result<RkPayloadSet> {
    let canonical = normalize_soc(soc)?;
    let mut tried: Vec<String> = Vec::new();
    for dir in payload_dirs() {
        if !dir.is_dir() {
            continue;
        }
        match resolve_in_dir(&dir, &canonical) {
            Ok(set) => return Ok(set),
            Err(e) => tried.push(format!("{}: {e}", dir.display())),
        }
    }
    Err(BridgeError::InvalidArgument(format!(
        "no Rockchip payloads for {canonical}. Bundled SoCs: {}. Searched: {}. \
         Set FLASHPILOT_ROCKCHIP_DIR to a directory of <soc>/ folders.",
        known_socs().join(", "),
        if tried.is_empty() {
            "<no payload directory exists>".to_string()
        } else {
            tried.join(" | ")
        }
    )))
}

/// Resolve inside one directory: `<dir>/<soc>/` first, then `<dir>/` itself.
pub fn resolve_in_dir(dir: &Path, soc: &str) -> Result<RkPayloadSet> {
    let canonical = normalize_soc(soc)?;
    let soc_dir = dir.join(&canonical);
    let search = if soc_dir.is_dir() { soc_dir } else { dir.to_path_buf() };
    if !search.is_dir() {
        return Err(BridgeError::InvalidArgument(format!(
            "no directory for {canonical} in {}",
            dir.display()
        )));
    }

    let files = bin_files(&search);
    let ddr = pick_unique(&files, "ddr", "_ddr_", &search, &canonical)?;
    let usbplug = pick_unique(&files, "usbplug", "_usbplug_", &search, &canonical)?;

    let ddr_bytes = std::fs::read(&ddr)
        .map_err(|e| BridgeError::Io(format!("read {}: {e}", ddr.display())))?;
    let usbplug_bytes = std::fs::read(&usbplug)
        .map_err(|e| BridgeError::Io(format!("read {}: {e}", usbplug.display())))?;
    validate(&ddr, &ddr_bytes)?;
    validate(&usbplug, &usbplug_bytes)?;

    Ok(RkPayloadSet {
        soc: canonical,
        ddr,
        ddr_bytes,
        usbplug,
        usbplug_bytes,
    })
}

fn bin_files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.eq_ignore_ascii_case("bin"))
                            .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// Find exactly one file for a stage.
///
/// The token match (`*_ddr_*.bin`) is what upstream uses; a bare
/// `ddr.bin`/`usbplug.bin` is accepted as the fallback so a hand-curated
/// directory works too.
fn pick_unique(
    files: &[PathBuf],
    stem: &str,
    token: &str,
    dir: &Path,
    soc: &str,
) -> Result<PathBuf> {
    let mut matches: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.to_ascii_lowercase().contains(token))
                .unwrap_or(false)
        })
        .collect();
    if matches.is_empty() {
        matches = files
            .iter()
            .filter(|p| {
                p.file_stem()
                    .and_then(|n| n.to_str())
                    .map(|n| n.eq_ignore_ascii_case(stem))
                    .unwrap_or(false)
            })
            .collect();
    }
    match matches.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(BridgeError::InvalidArgument(format!(
            "no {stem} blob for {soc} in {}; expected a *{token}*.bin file",
            dir.display()
        ))),
        many => Err(BridgeError::InvalidArgument(format!(
            "{} {stem} blobs for {soc} in {}: {} — refusing to guess, keep exactly one",
            many.len(),
            dir.display(),
            many.iter()
                .map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Reject truncated downloads and HTML error pages.
///
/// Rockchip stages are not ELF: a DDR blob starts with an `RK3x` tag or a bare
/// ARM/AArch64 branch, and a usbplug carries an `RSAK` signature header. A
/// `curl` that 404s saves an ASCII page, so the text check is what actually
/// protects the device.
fn validate(path: &Path, bytes: &[u8]) -> Result<()> {
    if bytes.len() < 4096 {
        return Err(BridgeError::InvalidArgument(format!(
            "{} is {} bytes — too small to be a Rockchip boot stage",
            path.display(),
            bytes.len()
        )));
    }
    let head = &bytes[..4];
    let looks_like_text = head.starts_with(b"<")
        || head.starts_with(b"404")
        || head.starts_with(b"Not ")
        || head.starts_with(b"<!DO");
    if looks_like_text || !binary_head(bytes) {
        return Err(BridgeError::InvalidArgument(format!(
            "{} does not look like a Rockchip boot stage (starts with {:02x?}); \
             the download probably saved an error page",
            path.display(),
            head
        )));
    }
    let tagged = matches!(head, b"RK30" | b"RK31" | b"RK32" | b"RK33" | b"RK35");
    let branch = (u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) >> 26) & 0x7 == 0b101;
    let signed = bytes[..16.min(bytes.len())]
        .windows(4)
        .any(|w| w == b"RSAK");
    if !(tagged || branch || signed) {
        return Err(BridgeError::InvalidArgument(format!(
            "{} has no Rockchip stage header (expected an RK3x tag, a branch \
             instruction, or an RSAK block at offset 8)",
            path.display()
        )));
    }
    Ok(())
}

/// True when the first 512 bytes are not mostly printable ASCII.
fn binary_head(bytes: &[u8]) -> bool {
    let window = &bytes[..512.min(bytes.len())];
    let text = window.iter().filter(|b| b.is_ascii_graphic() || **b == b' ').count();
    text * 2 < window.len()
}

/// `rk-payloads` — inventory of every payload directory and SoC it serves.
pub fn list_json() -> String {
    let mut dirs = Vec::new();
    let mut sets = Vec::new();
    for dir in payload_dirs() {
        let exists = dir.is_dir();
        dirs.push(serde_json::json!({
            "dir": dir.display().to_string(),
            "exists": exists,
        }));
        if !exists {
            continue;
        }
        let mut subdirs: Vec<String> = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().is_dir())
                    .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        subdirs.sort();
        for soc in subdirs {
            let entry = match resolve_in_dir(&dir, &soc) {
                Ok(set) => serde_json::json!({
                    "soc": set.soc,
                    "dir": dir.display().to_string(),
                    "ddr": set.ddr.file_name().unwrap_or_default().to_string_lossy(),
                    "usbplug": set.usbplug.file_name().unwrap_or_default().to_string_lossy(),
                    "bytes": set.ddr_bytes.len() + set.usbplug_bytes.len(),
                    "ok": true,
                }),
                Err(e) => serde_json::json!({
                    "soc": soc,
                    "dir": dir.display().to_string(),
                    "ok": false,
                    "error": e.to_string(),
                }),
            };
            sets.push(entry);
        }
    }
    serde_json::json!({
        "dirs": dirs,
        "sets": sets,
        "bundled": known_socs(),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A payload that passes `validate`: RK tag, binary body, big enough.
    fn stage(tag: &[u8], len: usize) -> Vec<u8> {
        let mut v = vec![0u8; len.max(4096)];
        v[..4].copy_from_slice(tag);
        for (i, b) in v.iter_mut().enumerate().skip(4) {
            *b = (i % 251) as u8;
        }
        v
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    fn soc_dir(root: &Path, soc: &str) -> PathBuf {
        let d = root.join(soc);
        write(&d.join(format!("{soc}_ddr_1000MHz_v1.0.bin")), &stage(b"RK35", 8192));
        write(&d.join("rk356x_usbplug_v1.0.bin"), &stage(b"\x82\x00\x00\x14", 8192));
        d
    }

    #[test]
    fn normalize_accepts_the_three_spellings() {
        for s in ["3566", "rk3566", "RK3566", " rk3566 "] {
            assert_eq!(normalize_soc(s).unwrap(), "rk3566", "{s}");
        }
        for bad in ["", "rk356", "abc", "rk-3566", "3566x"] {
            assert!(normalize_soc(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn resolves_a_soc_subdirectory() {
        let tmp = tempfile::tempdir().unwrap();
        soc_dir(tmp.path(), "rk3566");
        let set = resolve_in_dir(tmp.path(), "rk3566").expect("set");
        assert_eq!(set.soc, "rk3566");
        assert!(set.ddr.file_name().unwrap().to_string_lossy().contains("_ddr_"));
        assert!(set.usbplug_bytes.len() >= 4096);
    }

    #[test]
    fn flat_directory_also_works() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("ddr.bin"), &stage(b"RK33", 8192));
        write(&tmp.path().join("usbplug.bin"), &stage(b"\x82\x00\x00\x14", 8192));
        let set = resolve_in_dir(tmp.path(), "rk3399").expect("flat set");
        assert_eq!(set.soc, "rk3399");
    }

    #[test]
    fn two_ddr_blobs_are_refused_with_both_names() {
        let tmp = tempfile::tempdir().unwrap();
        let d = soc_dir(tmp.path(), "rk3566");
        write(&d.join("rk3566_ddr_920MHz_v1.0.bin"), &stage(b"RK35", 8192));
        let err = resolve_in_dir(tmp.path(), "rk3566").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("refusing to guess"), "{msg}");
        assert!(msg.contains("920MHz"), "{msg}");
    }

    #[test]
    fn html_error_page_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("rk3566");
        let mut page = b"<!DOCTYPE html><html><body>404: Not Found</body></html>".to_vec();
        page.resize(8192, b' ');
        write(&d.join("rk3566_ddr_1056MHz_v1.26.bin"), &page);
        write(&d.join("rk356x_usbplug_v1.17.bin"), &stage(b"\x82\x00\x00\x14", 8192));
        let err = resolve_in_dir(tmp.path(), "rk3566").unwrap_err();
        assert!(err.to_string().contains("error page"), "{err}");
    }

    #[test]
    fn truncated_blob_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().join("rk3566");
        write(&d.join("rk3566_ddr_1056MHz_v1.26.bin"), b"RK35");
        write(&d.join("rk356x_usbplug_v1.17.bin"), &stage(b"\x82\x00\x00\x14", 8192));
        let err = resolve_in_dir(tmp.path(), "rk3566").unwrap_err();
        assert!(err.to_string().contains("too small"), "{err}");
    }

    #[test]
    fn missing_soc_names_the_soc_and_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let err = resolve_in_dir(tmp.path(), "rk3588").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("rk3588"), "{msg}");
        assert!(msg.contains(tmp.path().to_str().unwrap()), "{msg}");
    }

    #[test]
    fn bundled_repository_payloads_resolve() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("payloads/rockchip");
        for soc in BUNDLED_SOCS {
            let set = resolve_in_dir(&root, soc)
                .unwrap_or_else(|e| panic!("bundled {soc} does not resolve: {e}"));
            assert!(set.ddr_bytes.len() > 8192, "{soc} ddr");
            assert!(set.usbplug_bytes.len() > 8192, "{soc} usbplug");
        }
    }

    #[test]
    fn list_json_reports_each_soc() {
        let tmp = tempfile::tempdir().unwrap();
        soc_dir(tmp.path(), "rk3566");
        std::fs::create_dir_all(tmp.path().join("rk3588")).unwrap();
        let text = list_json();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(v["bundled"].as_array().unwrap().iter().any(|s| s == "rk3566"));
        assert!(v["dirs"].is_array());
    }
}
