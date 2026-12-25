//! Per-model preloader-blob corpus (DA-path fallback).
//!
//! Some MediaTek parts have no matching entry in the bundled `MTK_DA_V5/V6`
//! containers (the containers only cover the SoCs mtkclient ships, and newer
//! variants are periodically added). Commercial tooling falls back to a large
//! corpus of per-model preloader dumps and uses the model's own preloader as
//! the download agent.
//!
//! FlashPilot does not bundle such a corpus: preloader dumps are vendor /
//! user-supplied images with no clean redistribution licence, and a wrong
//! blob is worse than a clear error. This module implements the lookup half —
//! point it at a directory of dumps and it resolves the one that belongs to
//! the detected `hw_code`.
//!
//! Corpus directory search order:
//! 1. `$FLASHPILOT_MTK_PRELOADER_DIR`
//! 2. `$XDG_DATA_HOME/flashpilot/preloaders` (or `~/.local/share/flashpilot/preloaders`)
//! 3. `<directory of the executable>/payloads/mtk/preloader`
//! 4. `<crate source>/payloads/mtk/preloader` (development builds only)
//!
//! Each directory can carry an `index.json` either as a plain map
//! (`{"0x6765": "MT6765_preloader.bin"}`) or as
//! `{"preloaders": [{"hw_code": "0x6765", "file": "..."}]}`. Without an index,
//! filenames are matched by exact `hw_code` token (`6765`, `mt6765`,
//! `preloader_6765.bin`, ...).

use std::path::{Path, PathBuf};

/// A validated preloader blob from the corpus.
#[derive(Debug, Clone)]
pub struct PreloaderBlob {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub hw_code: u32,
}

impl PreloaderBlob {
    pub fn description(&self) -> String {
        format!(
            "per-model preloader corpus: {} ({} bytes, hw_code {:#x})",
            self.path.display(),
            self.bytes.len(),
            self.hw_code
        )
    }
}

/// Candidate corpus directories, most-specific first.
pub fn corpus_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();

    if let Ok(dir) = std::env::var("FLASHPILOT_MTK_PRELOADER_DIR") {
        if !dir.is_empty() {
            dirs.push(PathBuf::from(dir));
        }
    }

    if let Some(data) = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local/share"))
        })
    {
        dirs.push(data.join("flashpilot/preloaders"));
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.join("payloads/mtk/preloader"));
        }
    }

    // Dev builds only: never bake the build machine's path into a release
    // binary (same policy as `resolve_payload`).
    #[cfg(debug_assertions)]
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("payloads/mtk/preloader"));

    dirs
}

/// Search every corpus directory for a blob matching `hw_code`.
pub fn lookup(hw_code: u32) -> Option<PreloaderBlob> {
    for dir in corpus_dirs() {
        if let Some(blob) = lookup_in_dir(&dir, hw_code) {
            return Some(blob);
        }
    }
    None
}

/// Look in one directory (manifest first, then filename tokens).
pub fn lookup_in_dir(dir: &Path, hw_code: u32) -> Option<PreloaderBlob> {
    if !dir.is_dir() {
        return None;
    }

    if let Some(path) = manifest_lookup(dir, hw_code) {
        if let Some(blob) = load_validated(&path, hw_code) {
            return Some(blob);
        }
    }

    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_bin(p))
        .collect();
    entries.sort();
    for path in entries {
        if filename_matches(&path, hw_code) {
            if let Some(blob) = load_validated(&path, hw_code) {
                return Some(blob);
            }
        }
    }
    None
}

/// Read and validate a candidate; returns `None` for non-preloaders.
fn load_validated(path: &Path, hw_code: u32) -> Option<PreloaderBlob> {
    let bytes = std::fs::read(path).ok()?;
    if !is_preloader_blob(&bytes) {
        return None;
    }
    Some(PreloaderBlob {
        path: path.to_path_buf(),
        bytes,
        hw_code,
    })
}

/// A preloader image starts with `MMM\x01` and has a header of at least
/// 0x34 bytes (the fields `parse_preloader` reads).
pub fn is_preloader_blob(bytes: &[u8]) -> bool {
    bytes.len() >= 0x34 && bytes[..4] == *b"MMM\x01"
}

fn is_bin(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("bin"))
        .unwrap_or(false)
}

fn manifest_lookup(dir: &Path, hw_code: u32) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dir.join("index.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;

    let mut keys = vec![
        format!("0x{hw_code:x}"),
        format!("{hw_code:x}"),
        format!("mt{hw_code:x}"),
        format!("MT{hw_code:x}"),
    ];
    keys.dedup();

    if let Some(map) = value.as_object() {
        if let Some(list) = map.get("preloaders").and_then(|v| v.as_array()) {
            for entry in list {
                let entry_hw = entry
                    .get("hw_code")
                    .and_then(json_hw_code)
                    .or_else(|| entry.get("hwcode").and_then(json_hw_code));
                if entry_hw == Some(hw_code) {
                    if let Some(file) = entry.get("file").and_then(|v| v.as_str()) {
                        return Some(dir.join(file));
                    }
                }
            }
        } else {
            for key in keys {
                if let Some(file) = map.get(&key).and_then(|v| v.as_str()) {
                    return Some(dir.join(file));
                }
            }
        }
    }
    None
}

fn json_hw_code(value: &serde_json::Value) -> Option<u32> {
    if let Some(n) = value.as_u64() {
        return Some(n as u32);
    }
    let s = value.as_str()?;
    let s = s.trim();
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    u32::from_str_radix(s, 16).ok()
}

/// True when the filename contains a token equal to the hw code in one of the
/// accepted spellings. Tokens are split on non-alphanumerics, so
/// `preloader_6765.bin` -> `preloader`, `6765`, `bin`.
pub fn filename_matches(path: &Path, hw_code: u32) -> bool {
    let name = match path.file_name().and_then(|n| n.to_str()) {
        Some(n) => n.to_ascii_lowercase(),
        None => return false,
    };
    let token = format!("{hw_code:x}");
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .any(|t| t == token || t == format!("mt{token}") || t == format!("0x{token}"))
}

/// JSON report for `mtk-preloader-corpus` (no device, no side effects).
pub fn corpus_report() -> String {
    let mut dirs = Vec::new();
    for dir in corpus_dirs() {
        let mut files: Vec<String> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_file() && is_bin(&p) {
                    files.push(p.file_name().unwrap_or_default().to_string_lossy().to_string());
                }
            }
        }
        files.sort();
        dirs.push(serde_json::json!({
            "dir": dir.display().to_string(),
            "exists": dir.is_dir(),
            "bin_files": files,
            "has_index": dir.join("index.json").is_file(),
        }));
    }
    serde_json::json!({
        "corpus_dirs": dirs,
        "note": "Preloader blobs are user/vendor-supplied; FlashPilot ships no 835-blob corpus. Set FLASHPILOT_MTK_PRELOADER_DIR to a directory of dumps.",
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_preloader(len: usize) -> Vec<u8> {
        let mut v = vec![0u8; len];
        v[..4].copy_from_slice(b"MMM\x01");
        v
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn rejects_non_preloader_and_short_blobs() {
        assert!(!is_preloader_blob(b"MMM\x01short"));
        assert!(is_preloader_blob(&make_preloader(0x40)));
        assert!(!is_preloader_blob(&vec![0u8; 0x100]));
    }

    #[test]
    fn filename_tokens_match_exact_hw_code_only() {
        assert!(filename_matches(
            Path::new("MT6765_preloader.bin"),
            0x6765
        ));
        assert!(filename_matches(
            Path::new("preloader_6765.bin"),
            0x6765
        ));
        assert!(filename_matches(Path::new("0x6765.bin"), 0x6765));
        // 0x765 must not match a 6765 filename.
        assert!(!filename_matches(
            Path::new("MT6765_preloader.bin"),
            0x765
        ));
    }

    #[test]
    fn lookup_finds_blob_by_filename() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("MT6765_preloader.bin"),
            &make_preloader(0x100),
        );
        let blob = lookup_in_dir(dir.path(), 0x6765).expect("blob");
        assert_eq!(blob.hw_code, 0x6765);
        assert_eq!(blob.bytes.len(), 0x100);
        assert!(lookup_in_dir(dir.path(), 0x1234).is_none());
    }

    #[test]
    fn lookup_ignores_a_file_with_the_right_name_but_no_magic() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("6765.bin"), &vec![0xAAu8; 0x100]);
        assert!(lookup_in_dir(dir.path(), 0x6765).is_none());
    }

    #[test]
    fn manifest_map_wins_over_no_matching_filename() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("index.json"), br#"{"0x6765":"custom_name.bin"}"#);
        write(&dir.path().join("custom_name.bin"), &make_preloader(0x80));
        let blob = lookup_in_dir(dir.path(), 0x6765).expect("blob");
        assert_eq!(blob.bytes.len(), 0x80);
    }

    #[test]
    fn manifest_list_form_is_supported() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("index.json"),
            br#"{"preloaders":[{"hw_code":"0x6765","file":"dump.bin"}]}"#,
        );
        write(&dir.path().join("dump.bin"), &make_preloader(0x60));
        assert!(lookup_in_dir(dir.path(), 0x6765).is_some());
        assert!(lookup_in_dir(dir.path(), 0x6766).is_none());
    }

    #[test]
    fn json_hw_code_accepts_numbers_and_hex() {
        assert_eq!(json_hw_code(&serde_json::json!(0x6765u32)), Some(0x6765));
        assert_eq!(json_hw_code(&serde_json::json!("0x6765")), Some(0x6765));
        assert_eq!(json_hw_code(&serde_json::json!("6765")), Some(0x6765));
        assert_eq!(json_hw_code(&serde_json::json!("not-hex")), None);
    }
}
