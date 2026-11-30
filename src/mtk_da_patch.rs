//! DA2 (second-stage Download Agent) patching and hash repair.
//!
//! This is the in-memory half of mtkclient's `carbonara` exploit
//! (`Library/Exploit/carbonara.py`) plus the legacy DA2 patches
//! (`Library/DA/legacy/extension/legacy.py`, GPLv3). `carbonara` uploads a
//! stock DA1, rewrites the checksum slot that DA1 holds for DA2, then boots a
//! patched DA2 — so the DA-level auth check never runs.
//!
//! Everything here is pure: no USB, no files. That keeps the byte-patch and
//! hash-position logic unit-testable, which matters because a wrong offset
//! silently breaks the DA instead of failing loudly.
//!
//! Reference: <https://github.com/bkerler/mtkclient> (GPLv3), files
//! `Library/Exploit/carbonara.py`, `Library/DA/mtk_daloader.py`
//! (`compute_hash_pos`, `calc_da_hash`, `find_da_hash_v5/v6`, `fix_hash`) and
//! `Library/DA/legacy/extension/legacy.py` (`patch_da2`).

use md5::{Digest, Md5};
use serde::Serialize;
use sha1::Sha1;
use sha2::Sha256;

/// Checksum algorithm DA1 uses for the DA2 image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DaHashMode {
    Md5,
    Sha1,
    Sha256,
}

impl DaHashMode {
    pub fn len(self) -> usize {
        match self {
            DaHashMode::Md5 => 16,
            DaHashMode::Sha1 => 20,
            DaHashMode::Sha256 => 32,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            DaHashMode::Md5 => "md5",
            DaHashMode::Sha1 => "sha1",
            DaHashMode::Sha256 => "sha256",
        }
    }

    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            DaHashMode::Md5 => Md5::digest(data).to_vec(),
            DaHashMode::Sha1 => Sha1::digest(data).to_vec(),
            DaHashMode::Sha256 => Sha256::digest(data).to_vec(),
        }
    }
}

/// Result of patching a DA2 image.
#[derive(Debug, Clone, Serialize)]
pub struct Da2PatchReport {
    /// Patched bytes (length can differ from the input: the legacy patches
    /// replace a short sequence with a longer trampoline, exactly as
    /// mtkclient's bytearray splice does).
    pub patched: Vec<u8>,
    /// Names of the patches that actually matched.
    pub applied: Vec<&'static str>,
}

impl Da2PatchReport {
    pub fn is_patched(&self) -> bool {
        !self.applied.is_empty()
    }
}

/// Find `needle` in `haystack`.
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Replace `idx..idx+new.len()` (clamped) with `new`, growing or shrinking the
/// buffer like Python's `bytearray` slice assignment.
fn splice(data: &mut Vec<u8>, idx: usize, new: &[u8]) {
    let end = idx.saturating_add(new.len()).min(data.len());
    data.splice(idx..end, new.iter().copied());
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    let clean: String = hex.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    clean
        .as_bytes()
        .chunks(2)
        .filter_map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|s| u8::from_str_radix(s, 16).ok())
        })
        .collect()
}

/// mtkclient `check_for_carbonara_patched`: some DA1 builds already carry a
/// fixed DA2 auth check, in which case the patch cannot work and the caller
/// must fail instead of uploading an unusable DA2.
pub fn check_carbonara_patched(da1: &[u8]) -> Option<&'static str> {
    const PATTERNS: &[(&[u8], &str)] = &[
        (b"\x01\x01\x54\xE3\x01\x14\xA0\xE3", "V6 DA2 auth check"),
        (b"\x08\x00\xa8\x52\xff\x02\x08\xeb", "V6 DA2 check (2)"),
        (b"\x01\x01\x50\xE3\x01\x14\xA0\xE3", "V6 DA2 check (3)"),
        (b"2nd DA address is invalid", "V6 DA2 address guard"),
        (b"\x06\x9B\x4F\xF0\x80\x40\x02\xA9", "V5 DA2 check"),
    ];
    PATTERNS
        .iter()
        .find(|(pat, _)| find_bytes(da1, pat).is_some())
        .map(|(_, name)| *name)
}

/// Apply the legacy DA2 patches (mtkclient `LegacyExt.patch_da2`) on top of the
/// generic DA2 security patches already used by `patch_preloader_security_da2`.
pub fn patch_da2_legacy(da2: &[u8]) -> Da2PatchReport {
    let mut patched = da2.to_vec();
    let mut applied = Vec::new();

    let security = crate::mtk_exploit::patch_preloader_security_da2(&mut patched);
    if security > 0 {
        applied.push("preloader security");
    }

    // READ_REG16_CMD: force a successful return instead of the address check.
    const READ_REG16_OLD: &[u8] = b"\x08\xB5\x4F\xF4\x50\x42";
    const READ_REG16_NEW: &[u8] = b"\x08\xB5\x00\x20\x08\xBD";
    if let Some(idx) = find_bytes(&patched, READ_REG16_OLD) {
        splice(&mut patched, idx, READ_REG16_NEW);
        applied.push("read_reg16");
    }

    // CMD 0xF0 (storage info) trampoline.
    const CMD_F0_OLD: &[u8] = b"\x30\xB5\x85\xB0\x03\xAB";
    let cmd_f0 = hex_bytes(
        "70B54AF2C864C8F20404636A9847636A0546984706464FF00001286805F10405A3\
         6A9847A6F10106002EF6D15A202369BDE870401847",
    );
    if let Some(idx) = find_bytes(&patched, CMD_F0_OLD) {
        splice(&mut patched, idx, &cmd_f0);
        applied.push("cmd_f0");
    }

    // Fast READMEM trampoline (mtkclient `patch_da2_readmem`).
    const READMEM_OLD: &[u8] =
        b"\x70\xB5\x4A\xF2\xC8\x64\xC8\xF2\x04\x04\x63\x6a\x98\x47\x05\x68\xFF\xF7\xEC\xFA";
    let readmem = hex_bytes(
        "70B54AF2C864C8F20404636A98470546636A98470646042E04DD2846314663699847\
         02E0A36A2868984723695A20BDE870401847",
    );
    if let Some(idx) = find_bytes(&patched, READMEM_OLD) {
        splice(&mut patched, idx, &readmem);
        applied.push("readmem");
    }

    Da2PatchReport { patched, applied }
}

/// mtkclient `find_da_hash_v5`: locate the hash by the `MMU MAP: VA` marker.
pub fn find_da_hash_v5(da1: &[u8]) -> Option<(usize, DaHashMode)> {
    let idx = find_bytes(da1, b"MMU MAP: VA")?;
    if idx < 0x30 {
        return None;
    }
    let hashed = &da1[idx - 0x30..idx];
    if hashed.len() >= 4 && hashed[hashed.len() - 4..] == [0, 0, 0, 0] {
        Some((idx - 0x30, DaHashMode::Sha256))
    } else if idx >= 0x14 {
        Some((idx - 0x14, DaHashMode::Sha1))
    } else {
        None
    }
}

/// mtkclient `find_da_hash_v6`: the hash sits `0x30` bytes before the
/// signature.
pub fn find_da_hash_v6(da1: &[u8], da1sig_len: usize) -> Option<(usize, DaHashMode)> {
    let pos = da1.len().checked_sub(da1sig_len)?.checked_sub(0x30)?;
    let hash = da1.get(pos..pos + 0x30)?;
    if hash[hash.len() - 4..] == [0, 0, 0, 0] {
        Some((pos, DaHashMode::Sha256))
    } else {
        None
    }
}

/// mtkclient `calc_da_hash`: find which digest of `da2_prefix` appears in DA1.
pub fn calc_da_hash(da1: &[u8], da2_prefix: &[u8]) -> Option<(usize, DaHashMode)> {
    for mode in [DaHashMode::Md5, DaHashMode::Sha1, DaHashMode::Sha256] {
        if let Some(idx) = find_bytes(da1, &mode.digest(da2_prefix)) {
            return Some((idx, mode));
        }
    }
    None
}

/// mtkclient `compute_hash_pos`: `(hash position in DA1, algorithm, bytes of
/// DA2 that are hashed)`.
pub fn compute_hash_pos(
    da1: &[u8],
    da2: &[u8],
    da1sig_len: usize,
    da2sig_len: usize,
    v6: bool,
) -> Option<(usize, DaHashMode, usize)> {
    let mut hashlen = da2.len().checked_sub(da2sig_len)?;
    if let Some((idx, mode)) = calc_da_hash(da1, &da2[..hashlen]) {
        return Some((idx, mode, hashlen));
    }

    // Some DA1 builds hash the full DA2 including its signature.
    hashlen = da2.len();
    if let Some((idx, mode)) = calc_da_hash(da1, da2) {
        return Some((idx, mode, hashlen));
    }

    hashlen = da2.len().checked_sub(da2sig_len)?;
    let (idx, mode) = if v6 {
        find_da_hash_v6(da1, da1sig_len)?
    } else {
        find_da_hash_v5(da1)?
    };
    Some((idx, mode, hashlen))
}

/// mtkclient `fix_hash`: repoint the DA1 checksum slot at `da2_prefix`.
///
/// Returns `None` when the slot cannot hold the digest (a truncated DA1).
pub fn fix_hash(da1: &[u8], da2_prefix: &[u8], pos: usize, mode: DaHashMode) -> Option<Vec<u8>> {    let digest = mode.digest(da2_prefix);
    if pos.checked_add(digest.len())? > da1.len() {
        return None;
    }
    let mut out = da1.to_vec();
    out[pos..pos + digest.len()].copy_from_slice(&digest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        hex_bytes(s)
    }

    #[test]
    fn hash_lengths_and_names() {
        assert_eq!(DaHashMode::Md5.len(), 16);
        assert_eq!(DaHashMode::Sha1.len(), 20);
        assert_eq!(DaHashMode::Sha256.len(), 32);
        assert_eq!(DaHashMode::Md5.name(), "md5");
    }

    #[test]
    fn calc_da_hash_finds_md5_before_sha1_and_sha256() {
        let da2 = b"second stage download agent".to_vec();
        let md5 = DaHashMode::Md5.digest(&da2);
        let sha1 = DaHashMode::Sha1.digest(&da2);

        let mut da1 = vec![0u8; 0x100];
        da1[0x40..0x40 + md5.len()].copy_from_slice(&md5);
        da1[0x80..0x80 + sha1.len()].copy_from_slice(&sha1);

        let (idx, mode) = calc_da_hash(&da1, &da2).expect("hash");
        assert_eq!(mode, DaHashMode::Md5);
        assert_eq!(idx, 0x40);
    }

    #[test]
    fn compute_hash_pos_matches_sig_stripped_da2() {
        let da2 = vec![0xABu8; 0x200];
        let da2sig = 0x40;
        let prefix = &da2[..da2.len() - da2sig];
        let sha256 = DaHashMode::Sha256.digest(prefix);

        let mut da1 = vec![0u8; 0x100];
        da1[0x10..0x10 + sha256.len()].copy_from_slice(&sha256);

        let (idx, mode, hashlen) =
            compute_hash_pos(&da1, &da2, 0, da2sig, false).expect("hash pos");
        assert_eq!(idx, 0x10);
        assert_eq!(mode, DaHashMode::Sha256);
        assert_eq!(hashlen, 0x200 - 0x40);
    }

    #[test]
    fn compute_hash_pos_falls_back_to_v5_marker() {
        // No digest of DA2 appears in DA1, so the MMU marker drives the choice.
        let da2 = vec![0x11u8; 0x100];
        let mut da1 = vec![0u8; 0x100];
        let marker = 0x80;
        da1[marker..marker + 11].copy_from_slice(b"MMU MAP: VA");
        da1[marker - 4..marker].copy_from_slice(&[0, 0, 0, 0]);

        let (idx, mode, _) = compute_hash_pos(&da1, &da2, 0, 0x10, false).expect("v5");
        assert_eq!(idx, marker - 0x30);
        assert_eq!(mode, DaHashMode::Sha256);
    }

    #[test]
    fn compute_hash_pos_falls_back_to_v6_tail() {
        let da2 = vec![0x22u8; 0x100];
        let da1sig = 0x20;
        let mut da1 = vec![0u8; 0x200];
        let pos = da1.len() - da1sig - 0x30;
        da1[pos + 0x2C..pos + 0x30].copy_from_slice(&[0, 0, 0, 0]);
        let (idx, mode, _) = compute_hash_pos(&da1, &da2, da1sig, 0x10, true).expect("v6");
        assert_eq!(idx, pos);
        assert_eq!(mode, DaHashMode::Sha256);
    }

    #[test]
    fn fix_hash_rewrites_the_slot() {
        let da1 = vec![0u8; 0x80];
        let da2 = b"patched da2".to_vec();
        let digest = DaHashMode::Sha1.digest(&da2);
        let out = fix_hash(&da1, &da2, 0x20, DaHashMode::Sha1).expect("fix");
        assert_eq!(&out[0x20..0x20 + digest.len()], &digest[..]);
    }

    #[test]
    fn fix_hash_rejects_out_of_bounds_slot() {
        assert!(fix_hash(&[0u8; 4], b"x", 2, DaHashMode::Sha256).is_none());
    }

    #[test]
    fn patch_da2_legacy_replaces_all_three_patterns() {
        let mut da2 = vec![0u8; 0x200];
        da2[0x10..0x16].copy_from_slice(b"\x08\xB5\x4F\xF4\x50\x42");
        da2[0x40..0x46].copy_from_slice(b"\x30\xB5\x85\xB0\x03\xAB");
        da2[0x80..0x80 + 20].copy_from_slice(
            b"\x70\xB5\x4A\xF2\xC8\x64\xC8\xF2\x04\x04\x63\x6a\x98\x47\x05\x68\xFF\xF7\xEC\xFA",
        );

        let report = patch_da2_legacy(&da2);
        assert!(report.applied.contains(&"read_reg16"));
        assert!(report.applied.contains(&"cmd_f0"));
        assert!(report.applied.contains(&"readmem"));
        assert_eq!(&report.patched[0x10..0x16], b"\x08\xB5\x00\x20\x08\xBD");
        // mtkclient's bytearray slice replaces exactly the new patch length,
        // so the image keeps its size when the buffer is long enough.
        assert_eq!(report.patched.len(), da2.len());
        assert_eq!(&report.patched[0x40..0x44], b"\x70\xB5\x4A\xF2");
    }

    #[test]
    fn patch_da2_legacy_is_a_noop_on_unknown_bytes() {
        let da2 = vec![0x5Au8; 0x100];
        let report = patch_da2_legacy(&da2);
        assert!(!report.is_patched());
        assert_eq!(report.patched, da2);
    }

    #[test]
    fn detects_patched_against_carbonara() {
        let mut da1 = vec![0u8; 0x40];
        let marker = b"2nd DA address is invalid";
        da1[0x10..0x10 + marker.len()].copy_from_slice(marker);
        assert_eq!(
            check_carbonara_patched(&da1),
            Some("V6 DA2 address guard")
        );
        assert_eq!(check_carbonara_patched(&[0u8; 0x40]), None);
    }

    #[test]
    fn hex_bytes_ignores_whitespace() {
        assert_eq!(hex_bytes("70 B5\n4A"), vec![0x70, 0xB5, 0x4A]);
    }

    #[test]
    fn splice_matches_python_slice_assignment() {
        let mut v = vec![0u8; 8];
        splice(&mut v, 2, &[1, 2, 3, 4]);
        assert_eq!(v.len(), 8);
        assert_eq!(&v[2..6], &[1, 2, 3, 4]);
        // A replacement longer than the buffer grows it.
        splice(&mut v, 6, &[9, 9, 9, 9]);
        assert_eq!(&v[6..], &[9, 9, 9, 9]);
        assert_eq!(v.len(), 10);
    }
}
