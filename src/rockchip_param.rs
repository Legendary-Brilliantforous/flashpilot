//! Rockchip `parameter.txt` partition tables.
//!
//! Rockchip Android images ship a `parameter.txt` (also written to the device)
//! whose `CMDLINE` carries an `mtdparts=` list:
//!
//! ```text
//! CMDLINE: mtdparts=rk29xxnand:0x00002000@0x00004000(uboot),-@0x00140000(userdata:grow)
//! ```
//!
//! Sizes and offsets are in 512-byte sectors, `-` means "rest of the device",
//! and the name may carry a `:flag` suffix. Everything here resolves against
//! the sector count the loader reports, never against a guess, because these
//! ranges become erase targets.

use std::path::Path;

use crate::error::{BridgeError, Result};

/// One entry of the `mtdparts` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RkPartition {
    pub name: String,
    pub start_sector: u64,
    /// 0 when the spec was `-`; `RkParameter::resolve` fills it in.
    pub sector_count: u64,
    pub is_rest: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RkParameter {
    pub firmware_ver: Option<String>,
    pub machine_model: Option<String>,
    pub manufacturer: Option<String>,
    pub cmdline: String,
    pub partitions: Vec<RkPartition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPartition {
    pub name: String,
    pub start_sector: u64,
    pub sector_count: u64,
    pub rest: bool,
    pub truncated: bool,
}

/// Parse parameter text. Missing headers are fine; a malformed `mtdparts`
/// list is not.
pub fn parse_parameter(text: &str) -> Result<RkParameter> {
    let mut param = RkParameter::default();
    let mut list: Option<String> = None;

    for raw in text.lines() {
        let line = raw.trim().trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // A file that contains nothing but the partition list, e.g.
        // `0x2000@0x0(uboot),-@0x2000(userdata:grow)`. It has no `KEY:` line,
        // and its own `(name:flag)` colons would otherwise be read as one.
        if list.is_none()
            && (line.starts_with('-') || line.starts_with("0x") || line.starts_with("0X"))
            && line.contains('@')
            && line.contains('(')
        {
            list = Some(line.to_string());
            continue;
        }
        let (key, value) = match line.split_once(':') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => continue,
        };
        match key {
            "FIRMWARE_VER" => param.firmware_ver = Some(value.to_string()),
            "MACHINE_MODEL" => param.machine_model = Some(value.to_string()),
            "MANUFACTURER" => param.manufacturer = Some(value.to_string()),
            "CMDLINE" => {
                param.cmdline = value.to_string();
                if let Some(rest) = strip_mtdparts(value) {
                    list = Some(rest.to_string());
                }
            }
            _ => {}
        }
    }

    if let Some(list) = list {
        param.partitions = parse_partition_list(&list)?;
    }
    Ok(param)
}

pub fn parse_parameter_file(path: &Path) -> Result<RkParameter> {
    let bytes = std::fs::read(path)
        .map_err(|e| BridgeError::Io(format!("read {}: {e}", path.display())))?;
    parse_parameter(&String::from_utf8_lossy(&bytes))
}

/// Drop the `mtdparts=` prefix and the device name in front of the list.
///
/// The `:` that separates the device name only counts when it appears before
/// the first `(`, otherwise it belongs to a `(name:flag)` suffix in a bare
/// list and must not be treated as a separator.
fn strip_mtdparts(cmdline: &str) -> Option<&str> {
    let idx = cmdline.find("mtdparts=")?;
    let rest = &cmdline[idx + "mtdparts=".len()..];
    let paren = rest.find('(');
    let list = match rest.find(':') {
        Some(cut) if paren.map_or(true, |p| cut < p) => &rest[cut + 1..],
        _ => rest,
    };
    let list = list.trim();
    if list.is_empty() {
        None
    } else {
        Some(list)
    }
}

fn parse_partition_list(list: &str) -> Result<Vec<RkPartition>> {
    let mut out: Vec<RkPartition> = Vec::new();
    for entry in list.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let part = parse_entry(entry)?;
        if let Some(prev) = out.last() {
            if part.start_sector <= prev.start_sector {
                return Err(BridgeError::InvalidArgument(format!(
                    "partition '{}' starts at sector {:#x}, not after '{}' at {:#x}; \
                     offsets must ascend",
                    part.name, part.start_sector, prev.name, prev.start_sector
                )));
            }
            if out.iter().any(|p| p.name == part.name) {
                return Err(BridgeError::InvalidArgument(format!(
                    "duplicate partition name '{}'",
                    part.name
                )));
            }
        }
        out.push(part);
    }
    if out.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "the mtdparts list is empty".to_string(),
        ));
    }
    Ok(out)
}

fn parse_entry(entry: &str) -> Result<RkPartition> {
    let open = entry.find('(').ok_or_else(|| {
        BridgeError::InvalidArgument(format!("partition '{entry}' has no (name)"))
    })?;
    let close = entry.find(')').ok_or_else(|| {
        BridgeError::InvalidArgument(format!("partition '{entry}' has an unclosed (name"))
    })?;
    if close < open || close != entry.len() - 1 {
        return Err(BridgeError::InvalidArgument(format!(
            "partition '{entry}' has text after the (name)"
        )));
    }
    let raw_name = &entry[open + 1..close];
    // `userdata:grow` / `system:ro` — the flag is not part of the name.
    let name = raw_name.split(':').next().unwrap_or("").trim().to_string();
    if name.is_empty() {
        return Err(BridgeError::InvalidArgument(format!(
            "partition '{entry}' has an empty name"
        )));
    }
    if name.len() > 64 {
        return Err(BridgeError::InvalidArgument(format!(
            "partition name '{name}' is longer than 64 characters"
        )));
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(BridgeError::InvalidArgument(format!(
            "partition name '{name}' contains a path separator; refusing to use it"
        )));
    }

    let head = entry[..open].trim();
    let (size_raw, offset_raw) = head.split_once('@').ok_or_else(|| {
        BridgeError::InvalidArgument(format!(
            "partition '{entry}' is not <size>@<offset>(<name>)"
        ))
    })?;
    let offset = parse_hex(offset_raw.trim(), entry)?;
    if size_raw.trim() == "-" {
        return Ok(RkPartition {
            name,
            start_sector: offset,
            sector_count: 0,
            is_rest: true,
        });
    }
    let size = parse_hex(size_raw.trim(), entry)?;
    if size == 0 {
        return Err(BridgeError::InvalidArgument(format!(
            "partition '{name}' has a zero size"
        )));
    }
    Ok(RkPartition {
        name,
        start_sector: offset,
        sector_count: size,
        is_rest: false,
    })
}

fn parse_hex(token: &str, entry: &str) -> Result<u64> {
    let t = token.trim();
    let digits = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(BridgeError::InvalidArgument(format!(
            "partition '{entry}' has an unparsable hex value '{token}'"
        )));
    }
    u64::from_str_radix(digits, 16).map_err(|e| {
        BridgeError::InvalidArgument(format!(
            "partition '{entry}' value '{token}' is out of range: {e}"
        ))
    })
}

impl RkParameter {
    /// Case-sensitive first, then case-insensitive.
    pub fn partition(&self, name: &str) -> Option<&RkPartition> {
        self.partitions
            .iter()
            .find(|p| p.name == name)
            .or_else(|| {
                self.partitions
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(name))
            })
    }

    /// Resolve `name` to `(start_sector, sector_count)` against `total_sectors`.
    ///
    /// Used for erase/dump, so an out-of-range table is an error rather than a
    /// silent clamp.
    pub fn resolve(&self, name: &str, total_sectors: u64) -> Result<(u64, u64)> {
        let part = self.partition(name).ok_or_else(|| {
            BridgeError::InvalidArgument(format!(
                "no partition '{name}' in the table (have: {})",
                self.partitions
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
        if total_sectors > 0 && part.start_sector >= total_sectors {
            return Err(BridgeError::InvalidArgument(format!(
                "partition '{}' starts at sector {:#x}, past the device's {} sectors",
                part.name, part.start_sector, total_sectors
            )));
        }
        let count = if part.is_rest {
            total_sectors.saturating_sub(part.start_sector)
        } else {
            part.sector_count
        };
        if count == 0 {
            return Err(BridgeError::InvalidArgument(format!(
                "partition '{}' resolves to zero sectors (device total {total_sectors})",
                part.name
            )));
        }
        if total_sectors > 0 && part.start_sector + count > total_sectors {
            return Err(BridgeError::InvalidArgument(format!(
                "partition '{}' ends at sector {:#x}, past the device's {} sectors",
                part.name,
                part.start_sector + count,
                total_sectors
            )));
        }
        Ok((part.start_sector, count))
    }

    /// Every partition with `-` resolved and overruns flagged.
    ///
    /// Fixed-size entries keep their declared size even when they run past the
    /// device and are marked `truncated`; only the `-` entry depends on
    /// `total_sectors`. Use [`RkParameter::resolve`] when the range is going to
    /// become an erase/read target, because that one rejects out-of-range
    /// tables instead of reporting them.
    pub fn resolved_rows(&self, total_sectors: u64) -> Vec<ResolvedPartition> {
        self.partitions
            .iter()
            .map(|p| {
                let sector_count = if p.is_rest {
                    total_sectors.saturating_sub(p.start_sector)
                } else {
                    p.sector_count
                };
                let truncated = total_sectors > 0 && p.start_sector + sector_count > total_sectors;
                ResolvedPartition {
                    name: p.name.clone(),
                    start_sector: p.start_sector,
                    sector_count,
                    rest: p.is_rest,
                    truncated,
                }
            })
            .collect()
    }
}

/// `rk-parts` report. A table that overruns the device is flagged per row
/// instead of being silently clipped.
pub fn report_json(param: &RkParameter, total_sectors: u64) -> String {
    let rows: Vec<serde_json::Value> = param
        .resolved_rows(total_sectors)
        .into_iter()
        .map(|p| {
            serde_json::json!({
                "name": p.name,
                "start_sector": p.start_sector,
                "sector_count": p.sector_count,
                "start_byte": p.start_sector * 512,
                "size_bytes": p.sector_count * 512,
                "rest": p.rest,
                "truncated": p.truncated,
                "resolved": !p.rest || total_sectors > 0,
            })
        })
        .collect();

    serde_json::json!({
        "firmware_ver": param.firmware_ver,
        "machine_model": param.machine_model,
        "manufacturer": param.manufacturer,
        "total_sectors": total_sectors,
        "total_bytes": total_sectors * 512,
        "partitions": rows,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RK3568: &str = "FIRMWARE_VER: 12.0.0\n\
MACHINE_MODEL: RK3568\n\
MACHINE_ID: 007\n\
MANUFACTURER: RK3568\n\
MAGIC: 0x5041524B\n\
TYPE: GPT\n\
CMDLINE: mtdparts=rk29xxnand:0x00002000@0x00004000(uboot),0x00002000@0x00006000(trust),\
0x00008000@0x00008000(boot),0x02000000@0x00010000(super),-@0x02010000(userdata:grow)\n\
uuid:rootfs=614e0000-0000-4b53-8000-1d28000054a9\n";

    #[test]
    fn parses_a_real_rk3568_table() {
        let p = parse_parameter(RK3568).expect("parse");
        assert_eq!(p.firmware_ver.as_deref(), Some("12.0.0"));
        assert_eq!(p.machine_model.as_deref(), Some("RK3568"));
        assert_eq!(p.manufacturer.as_deref(), Some("RK3568"));
        assert_eq!(p.partitions.len(), 5);
        let uboot = p.partition("uboot").expect("uboot");
        assert_eq!(uboot.start_sector, 0x4000);
        assert_eq!(uboot.sector_count, 0x2000);
        assert_eq!(p.resolve("uboot", 0x4000_0000).unwrap(), (0x4000, 0x2000));
    }

    #[test]
    fn rest_size_resolves_against_the_device() {
        let p = parse_parameter(RK3568).unwrap();
        let userdata = p.partition("userdata").unwrap();
        assert!(userdata.is_rest);
        let total = 0x0201_0000 + 0x1000;
        assert_eq!(
            p.resolve("userdata", total).unwrap(),
            (0x0201_0000, 0x1000)
        );
        // Start past the end is an error, not a zero-length range.
        assert!(p.resolve("userdata", 0x1000).is_err());
    }

    #[test]
    fn name_flags_are_stripped() {
        let p = parse_parameter("CMDLINE: mtdparts=rk29xxnand:0x2000@0x0(userdata:grow),0x1000@0x2000(system:ro)")
            .unwrap();
        assert_eq!(p.partitions[0].name, "userdata");
        assert_eq!(p.partitions[1].name, "system");
    }

    #[test]
    fn duplicate_names_are_rejected() {
        let err = parse_parameter(
            "CMDLINE: mtdparts=rk29xxnand:0x1000@0x0(boot),0x1000@0x1000(boot)",
        )
        .unwrap_err();
        assert!(err.to_string().contains("duplicate"), "{err}");
    }

    #[test]
    fn malformed_entry_names_the_token() {
        let err =
            parse_parameter("CMDLINE: mtdparts=rk29xxnand:0x00002000@(uboot)").unwrap_err();
        assert!(err.to_string().contains("0x00002000@(uboot)"), "{err}");
    }

    #[test]
    fn crlf_blank_lines_and_comments_are_tolerated() {
        let text = "FIRMWARE_VER: 1.0\r\n\r\n# a comment\r\nCMDLINE: mtdparts=rk29xxnand:0x1000@0x0(boot)\r\n";
        let p = parse_parameter(text).expect("parse");
        assert_eq!(p.firmware_ver.as_deref(), Some("1.0"));
        assert_eq!(p.partitions.len(), 1);
        assert_eq!(p.partitions[0].name, "boot");
    }

    #[test]
    fn path_separators_in_names_are_rejected() {
        for bad in ["../etc", "a/b", "a\\\\b"] {
            let text = format!("CMDLINE: mtdparts=rk29xxnand:0x1000@0x0({bad})");
            let err = parse_parameter(&text).unwrap_err();
            assert!(err.to_string().contains("path separator"), "{bad}: {err}");
        }
    }

    #[test]
    fn bare_list_without_mtdparts_prefix_works() {
        let p = parse_parameter("0x1000@0x0(boot),-@0x1000(userdata:grow)").unwrap();
        assert_eq!(p.partitions.len(), 2);
        assert!(p.partitions[1].is_rest);
    }

    #[test]
    fn descending_offsets_are_rejected() {
        let err = parse_parameter("CMDLINE: mtdparts=rk29xxnand:0x1000@0x2000(boot),0x1000@0x1000(root)")
            .unwrap_err();
        assert!(err.to_string().contains("ascend"), "{err}");
    }

    #[test]
    fn report_marks_a_table_that_overruns_the_device() {
        let p = parse_parameter(RK3568).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&report_json(&p, 0x1000)).expect("json");
        let rows = json["partitions"].as_array().unwrap();
        let boot = rows.iter().find(|r| r["name"] == "boot").unwrap();
        assert_eq!(boot["truncated"], true);
        assert_eq!(boot["start_byte"], 0x8000u64 * 512);
        let uboot = rows.iter().find(|r| r["name"] == "uboot").unwrap();
        assert_eq!(uboot["size_bytes"], 0x2000u64 * 512);
    }

    #[test]
    fn unknown_total_keeps_declared_sizes() {
        let p = parse_parameter(RK3568).unwrap();
        let json: serde_json::Value = serde_json::from_str(&report_json(&p, 0)).unwrap();
        let rows = json["partitions"].as_array().unwrap();
        let userdata = rows.iter().find(|r| r["name"] == "userdata").unwrap();
        assert_eq!(userdata["resolved"], false);
        assert_eq!(userdata["sector_count"], 0);
        assert_eq!(p.resolved_rows(0).len(), 5);
    }
}
