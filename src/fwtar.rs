//! Samsung firmware tar (.tar/.tar.md5) pipeline — native Rust.
//!
//! Replaces Python's tarfile/lz4/simg2img orchestration: member listing,
//! md5 trailer validation + strip, LZ4/zstd decompression, Android sparse
//! expansion, and staging of flash-ready raw images.

use crate::error::{BridgeError, Result};
use md5::{Digest, Md5};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tar::Archive;

/// Hex-encode a byte slice (lowercase).
fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Streaming MD5 of `len` bytes read from `r` (stops at EOF or limit).
fn md5_of_stream<R: Read>(r: &mut R, take: u64) -> String {
    let mut h = Md5::new();
    let mut remaining = take;
    let mut buf = [0u8; 65536];
    loop {
        if remaining == 0 {
            break;
        }
        let want = remaining.min(buf.len() as u64) as usize;
        match r.read(&mut buf[..want]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                h.update(&buf[..n]);
                remaining -= n as u64;
            }
        }
    }
    to_hex(&h.finalize())
}

/// Position and digest of an appended MD5 trailer.
#[derive(Debug, Clone)]
pub struct TrailerInfo {
    pub md5_hex: String,
    /// Length of the TAR payload: everything before the trailer text.
    pub payload_len: u64,
}

/// How much of a file's tail is scanned for a trailer. Real footers are a
/// single short line right after the archive's zero blocks; the margin only
/// has to cover them.
const TRAILER_SCAN_BYTES: u64 = 4096;

/// Locate an appended MD5 trailer without assuming its length.
///
/// Real `.tar.md5` files append `<32-hex>  <filename>\n` (66 bytes when the
/// filename is padded to 31 chars), but variants exist: a single space,
/// md5sum binary mode (` *`), a bare digest, and NUL-padded block-aligned
/// tails. A TAR payload always ends with zero blocks, so the last `0x00`
/// byte before EOF marks where the text footer begins; the footer's final
/// line must start with 32 hex digits and may continue with spaces, an
/// optional `*`, and the archive filename. Returns `None` when the tail
/// does not look like a trailer at all.
fn locate_md5_trailer(path: &str) -> Result<Option<TrailerInfo>> {
    let file_len = fs::metadata(path)
        .map_err(|e| BridgeError::Io(format!("{path}: {e}")))?
        .len();
    if file_len < 34 {
        return Ok(None); // too small to hold 32 hex digits + newline
    }
    let scan = file_len.min(TRAILER_SCAN_BYTES) as usize;
    let mut f = File::open(path).map_err(|e| BridgeError::Io(format!("{path}: {e}")))?;
    f.seek(SeekFrom::End(-(scan as i64)))
        .map_err(|e| BridgeError::Io(e.to_string()))?;
    let mut tail = vec![0u8; scan];
    f.read_exact(&mut tail)
        .map_err(|e| BridgeError::Io(e.to_string()))?;

    // Drop trailing NUL padding first (some writers pad the digest line out
    // to a fixed width), then trailing line endings.
    let body_end = tail.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let mut body = &tail[..body_end];
    while matches!(body.last(), Some(b'\n') | Some(b'\r')) {
        body = &body[..body.len() - 1];
    }
    if body.is_empty() {
        return Ok(None); // all-zero tail: a plain TAR with no footer text
    }
    // The digest line starts right after the last NUL separator (the TAR
    // payload's zero blocks). Without one it must start at the window edge.
    let line_start = body
        .iter()
        .rposition(|&b| b == 0)
        .map_or(0, |i| i + 1);
    let line = String::from_utf8_lossy(&body[line_start..]);
    let line = line.trim();
    if line.len() < 32 {
        return Ok(None);
    }
    let hex_part: String = line.chars().take(32).collect();
    if !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(None);
    }
    // After the digest only separator/filename text may follow: spaces, the
    // md5sum binary marker, or a printable filename. Anything else is not a
    // trailer (a hex-looking binary tail).
    let rest = &line[32..];
    if !matches!(rest.chars().next(), None | Some(' ') | Some('*') | Some('\t')) {
        return Ok(None);
    }
    // Absolute file offset of the digest line = end of the TAR payload.
    let payload_len = file_len - (tail.len() - line_start) as u64;
    if payload_len < 1024 {
        return Ok(None); // no room for a TAR header + end-of-archive blocks
    }
    Ok(Some(TrailerInfo {
        md5_hex: hex_part.to_ascii_lowercase(),
        payload_len,
    }))
}

/// Compute the MD5 of `[0, len)` and compare it with `expected_hex`.
/// Returns the verified lowercase hex digest.
fn verify_payload_md5(path: &str, len: u64, expected_hex: &str) -> Result<String> {
    if len == 0 {
        return Err(BridgeError::InvalidArgument(format!(
            "{path} has no payload before its trailer"
        )));
    }
    let mut f = BufReader::new(File::open(path).map_err(|e| BridgeError::Io(format!("{path}: {e}")))?);
    let body_md5 = md5_of_stream(&mut f, len);
    if body_md5 != expected_hex {
        return Err(BridgeError::InvalidArgument(format!(
            "md5 trailer mismatch: embedded {expected_hex} != computed {body_md5}"
        )));
    }
    Ok(body_md5)
}

/// Validate the `.tar.md5` trailer: locate the trailing `<32-hex>` digest
/// line (variable length - two-space/filename, single-space, `*`, digest
/// only, and NUL-padded tails all parse), then verify it against a real
/// MD5 round-trip of the payload. Returns the expected md5 hex.
#[allow(dead_code)]
pub fn verify_md5_trailer(path: &str) -> Result<String> {
    match locate_md5_trailer(path)? {
        Some(t) => verify_payload_md5(path, t.payload_len, &t.md5_hex),
        None => Err(BridgeError::InvalidArgument(format!(
            "{path}: no valid md5 trailer found"
        ))),
    }
}

/// True when the file carries an appended md5 trailer: either the name ends
/// with `.md5` (a `*.tar.md5` is always expected to have one) or a trailer
/// is actually present in the tail bytes (a plain `.tar` with an appended
/// digest is validated too).
#[allow(dead_code)]
pub fn has_md5_trailer(path: &str) -> bool {
    let ext_is_md5 = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("md5"))
        .unwrap_or(false);
    if ext_is_md5 {
        return true;
    }
    locate_md5_trailer(path).map(|o| o.is_some()).unwrap_or(false)
}

/// Trailer handling shared by staging and streaming archive paths: a `.md5`
/// name always demands a valid trailer; a plain `.tar` that happens to carry
/// one is verified too, but falls back to "plain archive" when the tail
/// merely looks trailer-ish (old behaviour: plain tars were never
/// digest-gated). Returns the verified payload length when bounded by a
/// trailer.
fn resolve_tar_payload_len(tar_path: &str) -> Result<Option<u64>> {
    let ext_is_md5 = Path::new(tar_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("md5"))
        .unwrap_or(false);
    let located = locate_md5_trailer(tar_path)?;
    match located {
        Some(t) => match verify_payload_md5(tar_path, t.payload_len, &t.md5_hex) {
            Ok(md5) => {
                eprintln!("[archive] tar.md5 trailer verified: {md5}");
                Ok(Some(t.payload_len))
            }
            Err(e) if ext_is_md5 => Err(e),
            Err(e) => {
                eprintln!("[archive] ignoring trailer-like tail on a plain tar ({e})");
                Ok(None)
            }
        },
        None if ext_is_md5 => Err(BridgeError::Firmware(
            crate::error::FirmwareError::ArchiveError(format!(
                "{tar_path}: .tar.md5 has no valid MD5 trailer (damaged download?)"
            )),
        )),
        None => Ok(None),
    }
}

/// Strip the appended md5 trailer and write the pure tar payload to a
/// uniquely named cache file under the system temp dir (never a shared
/// `<stem>.tar`, so concurrent runs and stale files cannot collide).
/// Returns `(out_path, md5_hex)`.
#[allow(dead_code)]
pub fn strip_md5_trailer(path: &str) -> Result<(String, String)> {
    let located = locate_md5_trailer(path)?.ok_or_else(|| {
        BridgeError::InvalidArgument(format!("{path}: no valid md5 trailer found"))
    })?;
    let name = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("firmware");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() << 32) | d.subsec_nanos() as u64)
        .unwrap_or(0);
    let out_path = std::env::temp_dir()
        .join(format!("{name}_{}_{nanos:x}.tar", std::process::id()))
        .to_string_lossy()
        .to_string();
    let mut r =
        BufReader::new(File::open(path).map_err(|e| BridgeError::Io(e.to_string()))?);
    let mut w =
        BufWriter::new(File::create(&out_path).map_err(|e| BridgeError::Io(e.to_string()))?);
    // Stream-copy only the `payload_len`-byte payload.
    let mut remaining = located.payload_len;
    let mut buf = [0u8; 65536];
    let mut h = Md5::new();
    loop {
        if remaining == 0 {
            break;
        }
        let want = remaining.min(buf.len() as u64) as usize;
        let n = r
            .read(&mut buf[..want])
            .map_err(|e| BridgeError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        w.write_all(&buf[..n])
            .map_err(|e| BridgeError::Io(e.to_string()))?;
        h.update(&buf[..n]);
        remaining -= n as u64;
    }
    w.flush().map_err(|e| BridgeError::Io(e.to_string()))?;
    let md5_hex = to_hex(&h.finalize());
    if md5_hex != located.md5_hex {
        let _ = fs::remove_file(&out_path);
        return Err(BridgeError::InvalidArgument(format!(
            "md5 trailer mismatch: embedded {} != computed {md5_hex}",
            located.md5_hex
        )));
    }
    Ok((out_path, md5_hex))
}

/// One TAR member, from a read-only header walk (no extraction).
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TarMember {
    /// Member path as spelled inside the archive (`boot.img.lz4`,
    /// `meta-data/fota.zip`).
    pub path: String,
    /// Stored member size in bytes.
    pub size: u64,
    /// Offset of the member's data within the archive file.
    pub offset: u64,
}

#[derive(Debug, Clone)]
pub struct ArchiveIndex {
    pub members: Vec<TarMember>,
}

/// Read-only TAR index over any reader.
fn index_archive_reader<R: Read>(reader: R) -> Result<ArchiveIndex> {
    let mut ar = Archive::new(reader);
    let mut members = Vec::new();
    let entries = ar.entries().map_err(|e| {
        BridgeError::Firmware(crate::error::FirmwareError::ArchiveError(format!(
            "not a valid TAR archive ({e}) - renamed zip or truncated download?"
        )))
    })?;
    for e in entries {
        let e = e.map_err(|e| {
            BridgeError::Firmware(crate::error::FirmwareError::ArchiveError(format!(
                "tar member header invalid: {e}"
            )))
        })?;
        let name = e
            .path()
            .map_err(|e| BridgeError::Io(e.to_string()))?
            .to_string_lossy()
            .to_string();
        if name.ends_with('/') {
            continue;
        }
        // Same traversal guard as extraction: indexing must never accept a
        // hostile member that extraction would reject.
        let member_path = std::path::Path::new(&name);
        if member_path.is_absolute()
            || member_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(BridgeError::Firmware(
                crate::error::FirmwareError::ArchiveError(format!(
                    "tar member escapes staging dir: {name}"
                )),
            ));
        }
        let size = e
            .header()
            .size()
            .map_err(|e| BridgeError::Io(e.to_string()))?;
        let offset = e.raw_file_position();
        members.push(TarMember {
            path: name,
            size,
            offset,
        });
    }
    Ok(ArchiveIndex { members })
}

fn validate_index_bounds(index: &ArchiveIndex, len: u64, source: &str) -> Result<()> {
    for m in &index.members {
        let end = m.offset.checked_add(m.size).ok_or_else(|| {
            BridgeError::Firmware(crate::error::FirmwareError::ArchiveError(format!(
                "{source}: tar member {} offset overflow",
                m.path
            )))
        })?;
        if end > len {
            return Err(BridgeError::Firmware(
                crate::error::FirmwareError::ArchiveError(format!(
                    "{source}: tar member {} extends past end of archive ({end} > {len})",
                    m.path
                )),
            ));
        }
    }
    Ok(())
}

/// Read-only TAR index: validates every member header (ustar/GNU/PAX, base
/// 256 sizes) and records names + sizes without writing anything to disk.
/// A renamed zip, a truncated download, or a corrupt header is rejected
/// here - before any device is touched or any byte staged.
pub fn index_archive(path: &str) -> Result<ArchiveIndex> {
    let f = File::open(path).map_err(|e| BridgeError::Io(format!("{path}: {e}")))?;
    let file_len = f
        .metadata()
        .map_err(|e| BridgeError::Io(format!("{path}: {e}")))?
        .len();
    let index = index_archive_reader(f)?;
    validate_index_bounds(&index, file_len, path)?;
    Ok(index)
}

/// Extract a tar reader into `out_dir` (creating directories as needed) and
/// return extracted file paths in tar order.
fn extract_tar_reader<R: Read>(reader: R, out_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut ar = Archive::new(reader);
    let mut out = Vec::new();
    for e in ar
        .entries()
        .map_err(|e| BridgeError::Io(format!("tar entries: {e}")))?
    {
        let mut e = e.map_err(|e| BridgeError::Io(e.to_string()))?;
        let name = e
            .path()
            .map_err(|e| BridgeError::Io(e.to_string()))?
            .to_string_lossy()
            .to_string();
        if name.ends_with('/') {
            continue;
        }
        // Path traversal guard: a malicious firmware tarball must not escape
        // the staging directory via `..` components or absolute members
        // (Path::join does not sanitize either). Reject the whole archive.
        let member = std::path::Path::new(&name);
        if member.is_absolute()
            || member
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(BridgeError::Firmware(
                crate::error::FirmwareError::ArchiveError(format!(
                    "tar member escapes staging dir: {name}"
                )),
            ));
        }
        let dest = out_dir.join(&name);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| BridgeError::Io(e.to_string()))?;
        }
        let mut w = File::create(&dest).map_err(|e| BridgeError::Io(e.to_string()))?;
        io::copy(&mut e, &mut w).map_err(|e| BridgeError::Io(e.to_string()))?;
        out.push(dest);
    }
    Ok(out)
}

/// Extract a tar archive into `out_dir` (creating directories as needed) and
/// return extracted file paths in tar order.
pub fn extract_tar(path: &str, out_dir: &Path) -> Result<Vec<PathBuf>> {
    let f = File::open(path).map_err(|e| BridgeError::Io(format!("{path}: {e}")))?;
    extract_tar_reader(f, out_dir)
}

/// Decompress an LZ4 frame file to `out_path`.
fn decompress_lz4(src: &Path, out_path: &Path) -> Result<()> {
    use lz4_flex::frame::FrameDecoder;
    let mut r = FrameDecoder::new(BufReader::new(
        File::open(src).map_err(|e| BridgeError::Io(format!("{src:?}: {e}")))?,
    ));
    let mut w = BufWriter::new(
        File::create(out_path).map_err(|e| BridgeError::Io(format!("{out_path:?}: {e}")))?,
    );
    io::copy(&mut r, &mut w)
        .map_err(|e| BridgeError::Io(format!("lz4 dec {}: {e}", src.display())))?;
    Ok(())
}

/// Decompress a zstd stream file to `out_path` (streaming: never loads the
/// whole compressed member into memory - firmware images are multi-GB).
fn decompress_zstd(src: &Path, out_path: &Path) -> Result<()> {
    let mut r = BufReader::new(File::open(src).map_err(|e| BridgeError::Io(format!("{src:?}: {e}")))?);
    let mut w = BufWriter::new(
        File::create(out_path).map_err(|e| BridgeError::Io(format!("{out_path:?}: {e}")))?,
    );
    zstd::stream::copy_decode(&mut r, &mut w)
        .map_err(|e| BridgeError::InvalidArgument(format!("zstd: {e}")))?;
    w.flush().map_err(|e| BridgeError::Io(e.to_string()))?;
    Ok(())
}

/// Prepare one extracted member: decompress (LZ4/zstd) then expand sparse.
/// Returns the final raw image path.
pub fn prepare_member(path: &Path) -> Result<PathBuf> {
    let mut current = path.to_path_buf();
    let name = current
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    if name.ends_with(".lz4") {
        let out = current.with_extension("");
        decompress_lz4(&current, &out)?;
        current = out;
    } else if name.ends_with(".zst") || name.ends_with(".zstd") {
        let out = current.with_extension("");
        decompress_zstd(&current, &out)?;
        current = out;
    }
    // Sparse: expand if the magic is present.
    if let Ok(mut f) = File::open(&current) {
        let mut magic = [0u8; 4];
        if f.read_exact(&mut magic).is_ok()
            && u32::from_le_bytes(magic) == crate::sparse::SPARSE_MAGIC
        {
            let raw = current.with_extension("raw");
            crate::sparse::expand_file(&current.to_string_lossy(), &raw.to_string_lossy())?;
            current = raw;
        }
    }
    Ok(current)
}

/// One staged firmware member: archive-relative name, the prepared
/// (decompressed, sparse-expanded) image, and - when the member was stored
/// LZ4-compressed - the original `.lz4` file. Keeping the compressed source
/// lets a bootloader that advertises compressed transfer decompress it
/// itself instead of the host staging a second multi-GB copy.
#[derive(Debug, Clone)]
pub struct StagedMember {
    /// Path as spelled inside the archive, directories preserved
    /// (`boot.img.lz4`, `meta-data/fota.zip`) so members with equal
    /// basenames in different directories never collide.
    pub name: String,
    /// Flash-ready raw image (decompressed, sparse-expanded).
    pub prepared: PathBuf,
    /// Original LZ4 frame, when the member was stored as `*.lz4`.
    pub lz4_source: Option<PathBuf>,
    /// Size of `prepared` in bytes.
    pub size: u64,
}

/// Stage a full firmware archive: verify/scan the trailer, index the TAR
/// (read-only header validation), extract members, then decompress and
/// sparse-expand them in parallel. Returns members in archive order with
/// their archive-relative names.
pub fn stage_archive(tar_path: &str, out_dir: &Path) -> Result<Vec<StagedMember>> {
    fs::create_dir_all(out_dir).map_err(|e| BridgeError::Io(e.to_string()))?;

    // Trailer handling: a `.md5` name always demands a valid trailer; a
    // plain `.tar` that happens to carry one is verified too, but falls
    // back to "plain archive" when the tail merely looks trailer-ish (old
    // behaviour: plain tars were never digest-gated).
    let payload_len = resolve_tar_payload_len(tar_path)?;

    // Read-only index first: reject renamed zips / corrupt headers before
    // extracting a single byte to disk. When an MD5 trailer was verified the
    // reader stops at the payload boundary, so trailer text is never treated
    // as archive content (no temporary plain-TAR copy is created).
    let index = match payload_len {
        Some(len) => {
            let f = File::open(tar_path)
                .map_err(|e| BridgeError::Io(format!("{tar_path}: {e}")))?;
            index_archive_reader(BufReader::new(f).take(len))?
        }
        None => index_archive(tar_path)?,
    };
    if index.members.is_empty() {
        return Err(BridgeError::Firmware(
            crate::error::FirmwareError::ArchiveError(format!(
                "{tar_path}: archive contains no files"
            )),
        ));
    }

    let paths = match payload_len {
        Some(len) => {
            let f = File::open(tar_path)
                .map_err(|e| BridgeError::Io(format!("{tar_path}: {e}")))?;
            extract_tar_reader(BufReader::new(f).take(len), out_dir)?
        }
        None => extract_tar(tar_path, out_dir)?,
    };
    // Parallel member preparation: every member is decompressed (LZ4/zstd)
    // and sparse-expanded independently - preparing them on threads gives
    // the same result in a fraction of the wall time on multi-core hosts
    // (Samsung super.img members are multi-GB each).
    let results: Vec<std::result::Result<StagedMember, BridgeError>> =
        std::thread::scope(|scope| {
            let handles: Vec<_> = paths
                .iter()
                .map(|p| {
                    let p = p.clone();
                    let out_dir = out_dir.to_path_buf();
                    scope.spawn(move || {
                        let name = p
                            .strip_prefix(&out_dir)
                            .unwrap_or(&p)
                            .to_string_lossy()
                            .to_string();
                        let is_lz4 = name.to_ascii_lowercase().ends_with(".lz4");
                        let prepared = prepare_member(&p)?;
                        let size = fs::metadata(&prepared)
                            .map_err(|e| BridgeError::Io(format!("{prepared:?}: {e}")))?
                            .len();
                        Ok(StagedMember {
                            name,
                            prepared,
                            lz4_source: is_lz4.then_some(p),
                            size,
                        })
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|panic| {
                        Err(BridgeError::Firmware(
                            crate::error::FirmwareError::ArchiveError(format!(
                                "member preparation panicked: {panic:?}"
                            )),
                        ))
                    })
                })
                .collect()
        });
    let mut staged = Vec::new();
    // Preserve tar order: results are collected in spawn order.
    for r in results {
        staged.push(r?);
    }
    Ok(staged)
}

/// Stage a full firmware archive and return `(member_name, prepared_path)`
/// pairs in archive order. Compatibility wrapper over [`stage_archive`].
#[allow(dead_code)]
pub fn prepare_archive(tar_path: &str, out_dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    Ok(stage_archive(tar_path, out_dir)?
        .into_iter()
        .map(|m| (m.name, m.prepared))
        .collect())
}

/// Fixed-size streaming buffer for decompression/sparse passes.
const STREAM_COPY_BUF: usize = 64 * 1024;

/// Where a prepared member's raw image bytes come from.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum MemberStorage {
    /// The member is read directly from its archive range on demand, with
    /// decompression/sparse expansion applied by [`open_prepared_reader`].
    ArchiveRange { archive: String, offset: u64 },
    /// Legacy fallback path: the member was extracted/prepared on disk.
    StagedFile {
        prepared: PathBuf,
        lz4_source: Option<PathBuf>,
    },
}

/// How a member's archive range is encoded.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum MemberEncoding {
    Raw,
    Lz4Indexed { index: Lz4FrameIndex },
    Lz4Stream,
    Zstd,
}

/// A firmware archive member described without extracting its payload to
/// disk. All validation happens during preparation so corrupt members fail
/// before any USB/device work begins.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PreparedArchiveMember {
    pub name: String,
    pub stored_size: u64,
    /// Decompressed + sparse-expanded size.
    pub prepared_size: u64,
    pub encoding: MemberEncoding,
    /// Stored member name ends with `.lz4` (case-insensitive).
    pub lz4_source: bool,
    pub sparse: Option<crate::sparse::SparseInfo>,
    /// DDP used size from the prepared prefix (nonzero only).
    pub super_used_size: Option<u32>,
    pub storage: MemberStorage,
}

struct ArchiveRange<'a> {
    path: &'a str,
    offset: u64,
    size: u64,
}

impl<'a> ArchiveRange<'a> {
    fn open(&self) -> Result<io::Take<File>> {
        let mut f = File::open(self.path)
            .map_err(|e| BridgeError::Io(format!("{}: {e}", self.path)))?;
        f.seek(SeekFrom::Start(self.offset))
            .map_err(|e| BridgeError::Io(format!("{}: {e}", self.path)))?;
        Ok(f.take(self.size))
    }
}

struct CountingReader<R> {
    inner: R,
    count: u64,
}

impl<R> CountingReader<R> {
    fn new(inner: R) -> Self {
        Self { inner, count: 0 }
    }
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count = self.count.checked_add(n as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "decompressed size overflow")
        })?;
        Ok(n)
    }
}

fn read_up_to<R: Read>(r: &mut R, max_len: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; max_len];
    let mut got = 0usize;
    while got < max_len {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    buf.truncate(got);
    Ok(buf)
}

/// Read `r` to EOF, returning the total decompressed byte count and the first
/// `max_prefix` bytes (prepended by `initial_prefix` already read elsewhere).
fn read_stream_count_capture<R: Read>(
    r: &mut R,
    initial_prefix: &[u8],
    max_prefix: usize,
) -> io::Result<(u64, Vec<u8>)> {
    let mut prefix = Vec::with_capacity(max_prefix);
    let take = initial_prefix.len().min(max_prefix);
    prefix.extend_from_slice(&initial_prefix[..take]);
    let mut count = initial_prefix.len() as u64;
    let mut buf = [0u8; STREAM_COPY_BUF];
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        count = count.checked_add(n as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "decompressed size overflow")
        })?;
        if prefix.len() < max_prefix {
            let take = (max_prefix - prefix.len()).min(n);
            prefix.extend_from_slice(&buf[..take]);
        }
    }
    Ok((count, prefix))
}

fn drain_to_sink<R: Read>(r: &mut R) -> io::Result<u64> {
    let mut buf = [0u8; STREAM_COPY_BUF];
    let mut total = 0u64;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        total = total.checked_add(n as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "decompressed size overflow")
        })?;
    }
    Ok(total)
}

fn lz4_range_decoder(
    range: io::Take<File>,
) -> lz4_flex::frame::FrameDecoder<BufReader<io::Take<File>>> {
    lz4_flex::frame::FrameDecoder::new(BufReader::new(range))
}

/// First `DDP_PREFIX_LEN` logical bytes of a sparse stream, expanded on the
/// fly, yielding its DDP used size if present.
fn expanded_sparse_prefix<R: Read>(label: &str, reader: &mut R) -> Result<Option<u32>> {
    let (sr, _info) = crate::sparse::SparseReader::new(&mut *reader)
        .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
    let mut limited = sr.take(DDP_PREFIX_LEN as u64);
    let prefix = read_up_to(&mut limited, DDP_PREFIX_LEN)
        .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
    Ok(ddp_used_size_from_prefix(&prefix))
}

/// Stream a sparse stream's full expanded output to a sink while counting it
/// and capturing its leading `DDP_PREFIX_LEN` bytes.
fn expand_sparse_count_capture<R: Read>(
    label: &str,
    reader: &mut R,
    info: crate::sparse::SparseInfo,
) -> Result<Option<u32>> {
    let mut expanded_count: u64 = 0;
    let mut prefix = Vec::with_capacity(DDP_PREFIX_LEN);
    {
        let (mut sr, sr_info) = crate::sparse::SparseReader::new(&mut *reader)
            .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
        if sr_info != info {
            return Err(BridgeError::InvalidArgument(format!(
                "{label}: sparse header changed between passes"
            )));
        }
        let mut buf = [0u8; STREAM_COPY_BUF];
        loop {
            let n = match sr.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(BridgeError::InvalidArgument(format!("{label}: {e}")));
                }
            };
            expanded_count = expanded_count.checked_add(n as u64).ok_or_else(|| {
                BridgeError::InvalidArgument(format!("{label}: expanded size overflow"))
            })?;
            if prefix.len() < DDP_PREFIX_LEN {
                let take = (DDP_PREFIX_LEN - prefix.len()).min(n);
                prefix.extend_from_slice(&buf[..take]);
            }
        }
    }
    if expanded_count != info.expanded_size {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: expanded length {expanded_count} does not match sparse header {}",
            info.expanded_size
        )));
    }
    Ok(ddp_used_size_from_prefix(&prefix))
}

fn validate_sparse_decompressed_stream<R: Read>(
    label: &str,
    info: crate::sparse::SparseInfo,
    counting: &mut CountingReader<R>,
    expected_decompressed: u64,
) -> Result<()> {
    let validated = crate::sparse::validate_reader(&mut *counting)
        .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
    if validated != info {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: sparse header changed between passes"
        )));
    }
    drain_to_sink(counting)
        .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
    if counting.count != expected_decompressed {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: decompressed length {} does not match declared content size {expected_decompressed}",
            counting.count
        )));
    }
    Ok(())
}

type AnalyzedMember = (
    MemberEncoding,
    u64,
    Option<crate::sparse::SparseInfo>,
    Option<u32>,
);

fn analyze_raw_member(
    archive: &str,
    member: &TarMember,
    range: &ArchiveRange,
) -> Result<AnalyzedMember> {
    let mut r = range.open()?;
    let prefix = read_up_to(&mut r, DDP_PREFIX_LEN)
        .map_err(|e| BridgeError::Io(format!("{archive}: read {}: {e}", member.path)))?;
    if crate::sparse::is_sparse(&prefix) {
        let info = crate::sparse::parse_header(&prefix).ok_or_else(|| {
            BridgeError::InvalidArgument(format!(
                "sparse member {}: invalid sparse header",
                member.path
            ))
        })?;
        let validated = crate::sparse::validate_reader(range.open()?).map_err(|e| {
            BridgeError::InvalidArgument(format!("sparse member {}: {e}", member.path))
        })?;
        if validated != info {
            return Err(BridgeError::InvalidArgument(format!(
                "sparse member {}: header changed between passes",
                member.path
            )));
        }
        let label = format!("sparse member {}", member.path);
        let mut pr = range.open()?;
        let super_used_size = expanded_sparse_prefix(&label, &mut pr)?;
        Ok((
            MemberEncoding::Raw,
            info.expanded_size,
            Some(info),
            super_used_size,
        ))
    } else {
        let super_used_size = if member.size >= DDP_PREFIX_LEN as u64 {
            ddp_used_size_from_prefix(&prefix)
        } else {
            None
        };
        Ok((MemberEncoding::Raw, member.size, None, super_used_size))
    }
}

fn analyze_lz4_member(
    archive: &str,
    member: &TarMember,
    range: &ArchiveRange,
) -> Result<AnalyzedMember> {
    let path = Path::new(archive);
    match lz4_frame_index_range(path, member.offset, member.size) {
        Ok(index) => {
            let content_size = index.content_size;
            let probe_len = content_size.min(28) as usize;
            let mut probe = lz4_range_decoder(range.open()?);
            let probe_prefix = read_up_to(&mut probe, probe_len)
                .map_err(|e| BridgeError::InvalidArgument(format!("lz4 {}: {e}", member.path)))?;
            let (sparse, prepared_size, super_used_size) =
                if crate::sparse::is_sparse(&probe_prefix) {
                    let info = crate::sparse::parse_header(&probe_prefix).ok_or_else(|| {
                        BridgeError::InvalidArgument(format!(
                            "lz4 sparse {}: invalid sparse header",
                            member.path
                        ))
                    })?;
                    let label = format!("lz4 sparse member {}", member.path);
                    let mut counting = CountingReader::new(lz4_range_decoder(range.open()?));
                    validate_sparse_decompressed_stream(
                        &label,
                        info,
                        &mut counting,
                        content_size,
                    )?;
                    let mut pr = lz4_range_decoder(range.open()?);
                    let super_used_size = expanded_sparse_prefix(&label, &mut pr)?;
                    (Some(info), info.expanded_size, super_used_size)
                } else {
                    let mut decoder = lz4_range_decoder(range.open()?);
                    let (count, prefix) =
                        read_stream_count_capture(&mut decoder, &[], DDP_PREFIX_LEN).map_err(
                            |e| BridgeError::InvalidArgument(format!("lz4 {}: {e}", member.path)),
                        )?;
                    if count != content_size {
                        return Err(BridgeError::InvalidArgument(format!(
                            "lz4 {}: decompressed length {count} does not match declared content size {content_size}",
                            member.path
                        )));
                    }
                    let super_used_size = if count >= DDP_PREFIX_LEN as u64 {
                        ddp_used_size_from_prefix(&prefix)
                    } else {
                        None
                    };
                    (None, content_size, super_used_size)
                };
            Ok((
                MemberEncoding::Lz4Indexed { index },
                prepared_size,
                sparse,
                super_used_size,
            ))
        }
        Err(_index_err) => {
            let label = format!("lz4 member {}", member.path);
            let mut decoder = lz4_range_decoder(range.open()?);
            let probe_prefix = read_up_to(&mut decoder, 28)
                .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
            let (sparse, prepared_size, super_used_size) =
                if crate::sparse::is_sparse(&probe_prefix) {
                    let info = crate::sparse::parse_header(&probe_prefix).ok_or_else(|| {
                        BridgeError::InvalidArgument(format!(
                            "{label}: invalid sparse header"
                        ))
                    })?;
                    let mut counting = CountingReader::new(lz4_range_decoder(range.open()?));
                    let super_used_size =
                        expand_sparse_count_capture(&label, &mut counting, info)?;
                    drain_to_sink(&mut counting)
                        .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
                    (Some(info), info.expanded_size, super_used_size)
                } else {
                    let (count, prefix) = read_stream_count_capture(
                        &mut decoder,
                        &probe_prefix,
                        DDP_PREFIX_LEN,
                    )
                    .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
                    let super_used_size = if count >= DDP_PREFIX_LEN as u64 {
                        ddp_used_size_from_prefix(&prefix)
                    } else {
                        None
                    };
                    (None, count, super_used_size)
                };
            Ok((
                MemberEncoding::Lz4Stream,
                prepared_size,
                sparse,
                super_used_size,
            ))
        }
    }
}

fn analyze_zstd_member(
    _archive: &str,
    member: &TarMember,
    range: &ArchiveRange,
) -> Result<AnalyzedMember> {
    let label = format!("zstd member {}", member.path);
    let mut decoder = zstd::stream::read::Decoder::new(BufReader::new(range.open()?))
        .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
    let probe_prefix = read_up_to(&mut decoder, 28)
        .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
    let (sparse, prepared_size, super_used_size) = if crate::sparse::is_sparse(&probe_prefix) {
        let info = crate::sparse::parse_header(&probe_prefix).ok_or_else(|| {
            BridgeError::InvalidArgument(format!("{label}: invalid sparse header"))
        })?;
        let mut counting = CountingReader::new(
            zstd::stream::read::Decoder::new(BufReader::new(range.open()?))
                .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?,
        );
        let super_used_size = expand_sparse_count_capture(&label, &mut counting, info)?;
        drain_to_sink(&mut counting)
            .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
        (Some(info), info.expanded_size, super_used_size)
    } else {
        let (count, prefix) =
            read_stream_count_capture(&mut decoder, &probe_prefix, DDP_PREFIX_LEN)
                .map_err(|e| BridgeError::InvalidArgument(format!("{label}: {e}")))?;
        let super_used_size = if count >= DDP_PREFIX_LEN as u64 {
            ddp_used_size_from_prefix(&prefix)
        } else {
            None
        };
        (None, count, super_used_size)
    };
    Ok((MemberEncoding::Zstd, prepared_size, sparse, super_used_size))
}

fn analyze_archive_member(archive: &str, member: &TarMember) -> Result<PreparedArchiveMember> {
    let name = member.path.clone();
    let lname = name.to_ascii_lowercase();
    let is_lz4 = lname.ends_with(".lz4");
    let is_zstd = lname.ends_with(".zst") || lname.ends_with(".zstd");
    let range = ArchiveRange {
        path: archive,
        offset: member.offset,
        size: member.size,
    };
    let (encoding, prepared_size, sparse, super_used_size) = if is_lz4 {
        analyze_lz4_member(archive, member, &range)?
    } else if is_zstd {
        analyze_zstd_member(archive, member, &range)?
    } else {
        analyze_raw_member(archive, member, &range)?
    };
    Ok(PreparedArchiveMember {
        name,
        stored_size: member.size,
        prepared_size,
        encoding,
        lz4_source: is_lz4,
        sparse,
        super_used_size,
        storage: MemberStorage::ArchiveRange {
            archive: archive.to_string(),
            offset: member.offset,
        },
    })
}

fn is_regular_seekable_file(path: &str) -> bool {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if !meta.file_type().is_file() {
        return false;
    }
    match File::open(path).and_then(|mut f| f.seek(SeekFrom::Start(0))) {
        Ok(_) => true,
        Err(_) => false,
    }
}

/// Describe and validate every archive member without extracting to disk
/// when `tar_path` is a regular seekable file. Non-regular inputs (pipes,
/// devices, etc.) fall back to [`stage_archive`] into `fallback_workdir`.
#[allow(dead_code)]
pub fn prepare_archive_members(
    tar_path: &str,
    fallback_workdir: &Path,
) -> Result<Vec<PreparedArchiveMember>> {
    if !is_regular_seekable_file(tar_path) {
        let staged = stage_archive(tar_path, fallback_workdir)?;
        return Ok(staged
            .into_iter()
            .map(|m| {
                let lz4_source_flag = m.name.to_ascii_lowercase().ends_with(".lz4");
                let super_used_size =
                    super_used_size_from_raw(&m.prepared).filter(|v| *v > 0);
                PreparedArchiveMember {
                    name: m.name,
                    stored_size: m.size,
                    prepared_size: m.size,
                    encoding: MemberEncoding::Raw,
                    lz4_source: lz4_source_flag,
                    sparse: None,
                    super_used_size,
                    storage: MemberStorage::StagedFile {
                        prepared: m.prepared,
                        lz4_source: m.lz4_source,
                    },
                }
            })
            .collect());
    }

    let payload_len = resolve_tar_payload_len(tar_path)?;
    let index = match payload_len {
        Some(len) => {
            let f = File::open(tar_path)
                .map_err(|e| BridgeError::Io(format!("{tar_path}: {e}")))?;
            let index = index_archive_reader(BufReader::new(f).take(len))?;
            validate_index_bounds(&index, len, tar_path)?;
            index
        }
        None => index_archive(tar_path)?,
    };
    if index.members.is_empty() {
        return Err(BridgeError::Firmware(
            crate::error::FirmwareError::ArchiveError(format!(
                "{tar_path}: archive contains no files"
            )),
        ));
    }

    let results: Vec<std::result::Result<PreparedArchiveMember, BridgeError>> =
        std::thread::scope(|scope| {
            let handles: Vec<_> = index
                .members
                .iter()
                .map(|m| {
                    let m = m.clone();
                    let archive = tar_path.to_string();
                    scope.spawn(move || analyze_archive_member(&archive, &m))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|panic| {
                        Err(BridgeError::Firmware(
                            crate::error::FirmwareError::ArchiveError(format!(
                                "member preparation panicked: {panic:?}"
                            )),
                        ))
                    })
                })
                .collect()
        });
    let mut prepared = Vec::with_capacity(results.len());
    for r in results {
        prepared.push(r?);
    }
    Ok(prepared)
}

/// Open a streaming reader producing the member's prepared raw image bytes.
#[allow(dead_code)]
pub fn open_prepared_reader(member: &PreparedArchiveMember) -> Result<Box<dyn Read>> {
    match &member.storage {
        MemberStorage::StagedFile { prepared, .. } => {
            let f = File::open(prepared)
                .map_err(|e| BridgeError::Io(format!("{prepared:?}: {e}")))?;
            Ok(Box::new(f))
        }
        MemberStorage::ArchiveRange { archive, offset } => {
            let mut f = File::open(archive)
                .map_err(|e| BridgeError::Io(format!("{archive}: {e}")))?;
            f.seek(SeekFrom::Start(*offset))
                .map_err(|e| BridgeError::Io(format!("{archive}: {e}")))?;
            let range = f.take(member.stored_size);
            let reader: Box<dyn Read> = match &member.encoding {
                MemberEncoding::Raw => Box::new(range),
                MemberEncoding::Lz4Indexed { .. } | MemberEncoding::Lz4Stream => {
                    Box::new(lz4_flex::frame::FrameDecoder::new(BufReader::new(range)))
                }
                MemberEncoding::Zstd => {
                    let dec = zstd::stream::read::Decoder::new(BufReader::new(range))
                        .map_err(|e| BridgeError::InvalidArgument(format!("zstd: {e}")))?;
                    Box::new(dec)
                }
            };
            if member.sparse.is_some() {
                let (sparse, _) = crate::sparse::SparseReader::new(reader).map_err(|e| {
                    BridgeError::InvalidArgument(format!("sparse {}: {e}", member.name))
                })?;
                Ok(Box::new(sparse))
            } else {
                Ok(reader)
            }
        }
    }
}

/// Read a prepared member's entire contents, refusing to truncate when it is
/// larger than `max_len`.
#[allow(dead_code)]
pub fn read_prepared_bytes(member: &PreparedArchiveMember, max_len: usize) -> Result<Vec<u8>> {
    let limit = max_len.checked_add(1).ok_or_else(|| {
        BridgeError::InvalidArgument(format!(
            "prepared member {} size limit overflow",
            member.name
        ))
    })?;
    let mut reader = open_prepared_reader(member)?;
    let mut data = Vec::new();
    let mut buf = [0u8; 8192];
    while data.len() < limit {
        let want = (limit - data.len()).min(buf.len());
        let n = reader.read(&mut buf[..want]).map_err(|e| {
            BridgeError::Io(format!("read prepared member {}: {e}", member.name))
        })?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
    }
    if data.len() > max_len {
        return Err(BridgeError::InvalidArgument(format!(
            "prepared member {} exceeds size limit of {max_len} bytes",
            member.name
        )));
    }
    Ok(data)
}

/// LZ4 frame header constraints a bootloader's compressed-transfer path
/// accepts: frame version 1, independent blocks, no block checksums, no
/// dictionary, and an explicit content size.
#[derive(Debug, Clone)]
pub struct Lz4FrameIndex {
    /// Total decompressed size declared in the frame header.
    pub content_size: u64,
    pub block_max_size: u64,
    /// Stored blocks in stream order.
    pub blocks: Vec<Lz4Block>,
    pub file_len: u64,
}

#[derive(Debug, Clone)]
pub struct Lz4Block {
    /// Offset of the block's 4-byte size field in the frame file.
    pub offset: u64,
    /// Stored (possibly compressed) data length, excluding the size field.
    pub stored_len: u32,
    /// True when the block is stored uncompressed (size field high bit).
    #[allow(dead_code)]
    pub uncompressed: bool,
}

/// A whole-block slice of a compressed frame, ready to announce with
/// `0x66/0x06` and commit with `0x66/0x07`.
///
/// The slice payload is exactly the bytes a bootloader's LZ4 block decoder
/// consumes: each block's 4-byte size field followed by its stored data, for
/// consecutive whole blocks. The frame header and end mark are NOT part of
/// any slice - the device decodes independent blocks itself rather than
/// parsing an LZ4 frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lz4Slice {
    /// File offset of the first block's size field.
    pub offset: u64,
    /// Bytes in the slice payload, including each block's 4-byte size field.
    pub stored_len: u64,
    pub decompressed_len: u64,
}

const LZ4_FRAME_MAGIC: u32 = 0x184D_2204;
/// Samsung bootloaders only accept LZ4 passthrough with 1 MiB frame blocks.
pub const LZ4_PASSTHROUGH_BLOCK_SIZE: u64 = 1024 * 1024;

/// Parse an LZ4 frame's structure without decoding it: header constraints,
/// declared decompressed size, and the stored size/offset of every block.
/// Fails when the frame is not one a bootloader accepts for passthrough
/// (callers then fall back to host-side decompression).
pub fn lz4_frame_index(path: &Path) -> Result<Lz4FrameIndex> {
    let mut f = File::open(path).map_err(|e| BridgeError::Io(format!("{path:?}: {e}")))?;
    let file_len = f
        .metadata()
        .map_err(|e| BridgeError::Io(e.to_string()))?
        .len();
    let label = format!("{path:?}");
    lz4_frame_index_reader(&mut f, file_len, &label)
}

/// Index an LZ4 frame of `frame_len` bytes starting at the reader's current
/// position. Returned block offsets and `file_len` are relative to the frame
/// start (0-based).
fn lz4_frame_index_reader<R: Read + Seek>(
    f: &mut R,
    frame_len: u64,
    label: &str,
) -> Result<Lz4FrameIndex> {
    let base = f
        .stream_position()
        .map_err(|e| BridgeError::Io(e.to_string()))?;
    if frame_len < 15 {
        return Err(BridgeError::InvalidArgument(format!(
            "lz4 header {label}: failed to fill whole buffer"
        )));
    }
    let mut header = [0u8; 15];
    f.read_exact(&mut header)
        .map_err(|e| BridgeError::InvalidArgument(format!("lz4 header {label}: {e}")))?;
    let magic = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if magic != LZ4_FRAME_MAGIC {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: not an LZ4 frame (magic 0x{magic:08x})"
        )));
    }
    let flg = header[4];
    let bd = header[5];
    let version = (flg >> 6) & 0x03;
    if version != 1 {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: unsupported LZ4 frame version {version}"
        )));
    }
    let block_independence = flg & 0x20 != 0;
    let block_checksum = flg & 0x10 != 0;
    let content_size_flag = flg & 0x08 != 0;
    let content_checksum = flg & 0x04 != 0;
    let dict_id = flg & 0x01 != 0;
    if !block_independence {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: LZ4 linked blocks are not accepted for passthrough"
        )));
    }
    if block_checksum || dict_id {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: LZ4 block checksums/dictionary are not accepted for passthrough"
        )));
    }
    if !content_size_flag {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: LZ4 frame has no content size"
        )));
    }
    let block_max_size = match (bd >> 4) & 0x07 {
        4 => 64 * 1024,
        5 => 256 * 1024,
        6 => LZ4_PASSTHROUGH_BLOCK_SIZE,
        7 => 4 * 1024 * 1024,
        other => {
            return Err(BridgeError::InvalidArgument(format!(
                "{label}: invalid LZ4 block size code {other}"
            )))
        }
    };
    let content_size = u64::from_le_bytes([
        header[6], header[7], header[8], header[9], header[10], header[11], header[12], header[13],
    ]);
    if content_size == 0 {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: LZ4 frame declares zero content"
        )));
    }
    // Header layout: magic(4) FLG(1) BD(1) contentSize(8) [dictID] HC(1).
    // Dict ID is rejected above, so the data starts right after 15 bytes.
    let mut offset: u64 = 15;
    let mut blocks = Vec::new();
    loop {
        if offset.checked_add(4).map_or(true, |end| end > frame_len) {
            return Err(BridgeError::InvalidArgument(format!(
                "{label}: truncated LZ4 block table"
            )));
        }
        let abs = base.checked_add(offset).ok_or_else(|| {
            BridgeError::InvalidArgument(format!("{label}: LZ4 block offset overflow"))
        })?;
        f.seek(SeekFrom::Start(abs))
            .map_err(|e| BridgeError::Io(e.to_string()))?;
        let mut sz = [0u8; 4];
        f.read_exact(&mut sz)
            .map_err(|e| BridgeError::Io(e.to_string()))?;
        let field = u32::from_le_bytes(sz);
        if field == 0 {
            offset += 4; // end mark
            break;
        }
        let stored_len = field & 0x7FFF_FFFF;
        if stored_len == 0 {
            return Err(BridgeError::InvalidArgument(format!(
                "{label}: LZ4 block with zero stored length"
            )));
        }
        let uncompressed = field & 0x8000_0000 != 0;
        if uncompressed && stored_len as u64 > block_max_size {
            return Err(BridgeError::InvalidArgument(format!(
                "{label}: uncompressed LZ4 block larger than its block size"
            )));
        }
        blocks.push(Lz4Block {
            offset,
            stored_len,
            uncompressed,
        });
        offset = offset
            .checked_add(4 + stored_len as u64)
            .ok_or_else(|| BridgeError::InvalidArgument(format!("{label}: LZ4 block overflow")))?;
        if offset > frame_len {
            return Err(BridgeError::InvalidArgument(format!(
                "{label}: LZ4 block exceeds file size"
            )));
        }
    }
    if content_checksum {
        offset += 4;
    }
    if offset != frame_len {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: LZ4 frame length mismatch (parsed {offset} of {frame_len} bytes)"
        )));
    }
    if blocks.is_empty() {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: LZ4 frame has no blocks"
        )));
    }
    // Every block except the last decompresses to exactly block_max_size.
    let full_blocks = blocks.len() as u64 - 1;
    if full_blocks * block_max_size >= content_size
        || blocks.len() as u64 * block_max_size < content_size
    {
        return Err(BridgeError::InvalidArgument(format!(
            "{label}: LZ4 content size {content_size} is inconsistent with {} block(s) of {block_max_size} bytes",
            blocks.len()
        )));
    }
    Ok(Lz4FrameIndex {
        content_size,
        block_max_size,
        blocks,
        file_len: frame_len,
    })
}

/// Index an LZ4 frame stored inside a larger file at `[offset, offset + len)`.
/// Returned block offsets and `file_len` are relative to the frame start.
pub fn lz4_frame_index_range(path: &Path, offset: u64, len: u64) -> Result<Lz4FrameIndex> {
    let mut f = File::open(path).map_err(|e| BridgeError::Io(format!("{path:?}: {e}")))?;
    let file_len = f
        .metadata()
        .map_err(|e| BridgeError::Io(e.to_string()))?
        .len();
    let end = offset.checked_add(len).ok_or_else(|| {
        BridgeError::InvalidArgument(format!("{path:?}: LZ4 frame range overflow"))
    })?;
    if end > file_len {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: LZ4 frame range {offset}+{len} exceeds file size {file_len}"
        )));
    }
    f.seek(SeekFrom::Start(offset))
        .map_err(|e| BridgeError::Io(e.to_string()))?;
    let label = format!("{path:?} @ {offset}");
    lz4_frame_index_reader(&mut f, len, &label)
}

/// True when this frame can be streamed to a bootloader that advertises
/// compressed transfer (1 MiB blocks, no per-block wrappers).
pub fn lz4_passthrough_ok(index: &Lz4FrameIndex) -> bool {
    index.block_max_size == LZ4_PASSTHROUGH_BLOCK_SIZE
}

/// Group a frame's blocks into whole-block slices of at most
/// `max_decompressed` decompressed bytes each (the bootloader's staging
/// limit). Every slice starts and ends on a block boundary, so the device
/// can decompress it independently.
pub fn lz4_passthrough_slices(index: &Lz4FrameIndex, max_decompressed: u64) -> Vec<Lz4Slice> {
    let max_decompressed = max_decompressed.max(index.block_max_size);
    let n = index.blocks.len();
    let mut slices = Vec::new();
    let mut i = 0usize;
    while i < n {
        let mut stored = 0u64;
        let mut decompressed = 0u64;
        let start_offset = index.blocks[i].offset;
        while i < n {
            let block = &index.blocks[i];
            let block_decompressed = if i + 1 == n {
                index.content_size - (n as u64 - 1) * index.block_max_size
            } else {
                index.block_max_size
            };
            if decompressed > 0 && decompressed + block_decompressed > max_decompressed {
                break;
            }
            stored += 4 + block.stored_len as u64;
            decompressed += block_decompressed;
            i += 1;
        }
        slices.push(Lz4Slice {
            offset: start_offset,
            stored_len: stored,
            decompressed_len: decompressed,
        });
    }
    slices
}

const DDP_LP_GEOMETRY_MAGIC: u32 = 0x616C_4467; // "gDla" at super + 0x1000
const DDP_SUPER_USED_SIZE_OFFSET: usize = 0x400;
const DDP_PREFIX_LEN: usize = 0x1000 + 4;

/// Validate a prefix that covers the DDP header region and extract the
/// nonzero `super_used_size` field.
fn ddp_used_size_from_prefix(buf: &[u8]) -> Option<u32> {
    if buf.len() < DDP_PREFIX_LEN {
        return None;
    }
    let magic = u32::from_le_bytes(buf[0x1000..0x1004].try_into().ok()?);
    if magic != DDP_LP_GEOMETRY_MAGIC {
        return None;
    }
    let used = u32::from_le_bytes(
        buf[DDP_SUPER_USED_SIZE_OFFSET..DDP_SUPER_USED_SIZE_OFFSET + 4]
            .try_into()
            .ok()?,
    );
    (used > 0).then_some(used)
}

/// Materialize only the first `DDP_PREFIX_LEN` logical bytes of an Android
/// sparse image stream, honoring RAW/FILL/DONT_CARE chunks and skipping
/// CRC32 chunks. Returns `None` on malformed/truncated/out-of-bounds input.
fn sparse_super_used_size(f: &mut File, file_len: u64) -> Option<u32> {
    const SPARSE_CHUNK_RAW: u16 = 0xCAC1;
    const SPARSE_CHUNK_FILL: u16 = 0xCAC2;
    const SPARSE_CHUNK_DONT_CARE: u16 = 0xCAC3;
    const SPARSE_CHUNK_CRC32: u16 = 0xCAC4;
    const SPARSE_HEADER_MIN: u16 = 28;
    const SPARSE_CHUNK_HEADER_MIN: u16 = 12;
    const SPARSE_BLK_MAX: u32 = 1 << 26;

    f.seek(SeekFrom::Start(0)).ok()?;
    let mut header = [0u8; 28];
    f.read_exact(&mut header).ok()?;
    let magic = u32::from_le_bytes(header[0..4].try_into().ok()?);
    if magic != crate::sparse::SPARSE_MAGIC {
        return None;
    }
    let major = u16::from_le_bytes(header[4..6].try_into().ok()?);
    if major != 1 {
        return None;
    }
    let file_hdr_sz = u16::from_le_bytes(header[8..10].try_into().ok()?);
    let chunk_hdr_sz = u16::from_le_bytes(header[10..12].try_into().ok()?);
    if file_hdr_sz < SPARSE_HEADER_MIN || chunk_hdr_sz < SPARSE_CHUNK_HEADER_MIN {
        return None;
    }
    if file_hdr_sz as u64 > file_len {
        return None;
    }
    let blk_sz = u32::from_le_bytes(header[12..16].try_into().ok()?);
    if blk_sz == 0 || blk_sz % 4 != 0 || blk_sz > SPARSE_BLK_MAX {
        return None;
    }
    let blk_sz = blk_sz as u64;

    let mut offset = file_hdr_sz as u64;
    let mut logical_pos: u64 = 0;
    let mut prefix = vec![0u8; DDP_PREFIX_LEN];
    let mut chunk_hdr = vec![0u8; chunk_hdr_sz as usize];
    let prefix_len = DDP_PREFIX_LEN as u64;

    while logical_pos < prefix_len {
        let hdr_end = offset.checked_add(chunk_hdr_sz as u64)?;
        if hdr_end > file_len {
            return None;
        }
        f.seek(SeekFrom::Start(offset)).ok()?;
        f.read_exact(&mut chunk_hdr).ok()?;
        let ctype = u16::from_le_bytes(chunk_hdr[0..2].try_into().ok()?);
        let chunk_sz = u32::from_le_bytes(chunk_hdr[4..8].try_into().ok()?) as u64;
        let total_sz = u32::from_le_bytes(chunk_hdr[8..12].try_into().ok()?) as u64;
        if total_sz < chunk_hdr_sz as u64 {
            return None;
        }
        let next_offset = offset.checked_add(total_sz)?;
        if next_offset > file_len {
            return None;
        }
        let payload_len = total_sz - chunk_hdr_sz as u64;
        let payload_start = offset + chunk_hdr_sz as u64;
        let chunk_bytes = chunk_sz.checked_mul(blk_sz)?;
        match ctype {
            SPARSE_CHUNK_RAW => {
                if payload_len < chunk_bytes {
                    return None;
                }
                let need = chunk_bytes.min(prefix_len - logical_pos);
                if need > 0 {
                    let start = logical_pos as usize;
                    let end = start + need as usize;
                    f.seek(SeekFrom::Start(payload_start)).ok()?;
                    f.read_exact(&mut prefix[start..end]).ok()?;
                }
                logical_pos = logical_pos.checked_add(chunk_bytes)?;
            }
            SPARSE_CHUNK_FILL => {
                if payload_len < 4 {
                    return None;
                }
                f.seek(SeekFrom::Start(payload_start)).ok()?;
                let mut fill = [0u8; 4];
                f.read_exact(&mut fill).ok()?;
                let need = chunk_bytes.min(prefix_len - logical_pos) as usize;
                let start = logical_pos as usize;
                for (i, b) in prefix[start..start + need].iter_mut().enumerate() {
                    *b = fill[i % 4];
                }
                logical_pos = logical_pos.checked_add(chunk_bytes)?;
            }
            SPARSE_CHUNK_DONT_CARE => {
                // Prefix buffer is already zero-filled.
                logical_pos = logical_pos.checked_add(chunk_bytes)?;
            }
            SPARSE_CHUNK_CRC32 => {
                // No logical output; just advance to the next chunk.
            }
            _ => return None,
        }
        offset = next_offset;
    }
    ddp_used_size_from_prefix(&prefix)
}

/// Samsung DDP `super_used_size` (in 512-byte sectors) from a raw or Android
/// sparse `super` image: the field lives at logical offset 0x400 and is only
/// meaningful when the liblp geometry magic is present at 0x1000. Returns
/// `None` for standard (non-DDP) images and for truncated/malformed prefixes.
pub fn super_used_size_from_raw(path: &Path) -> Option<u32> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    let first = u32::from_le_bytes(magic);
    if first == crate::sparse::SPARSE_MAGIC {
        return sparse_super_used_size(&mut f, file_len);
    }
    f.seek(SeekFrom::Start(0)).ok()?;
    let mut buf = vec![0u8; DDP_PREFIX_LEN];
    let mut got = 0usize;
    while got < buf.len() {
        match f.read(&mut buf[got..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    if got < DDP_PREFIX_LEN {
        return None;
    }
    ddp_used_size_from_prefix(&buf)
}

/// Staging directory guard used while preparing a standalone image; removes
/// the directory recursively on drop unless disarmed on success.
struct StagingDirGuard {
    path: Option<PathBuf>,
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if let Some(p) = &self.path {
            let _ = fs::remove_dir_all(p);
        }
    }
}

static NEXT_STANDALONE_IMAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// A standalone image ready for flashing: either the user's original raw
/// image untouched, or a decompressed/sparse-expanded copy in a unique temp
/// staging directory that is removed when this value is dropped.
#[derive(Debug)]
pub struct PreparedStandaloneImage {
    pub prepared: PathBuf,
    pub lz4_source: Option<PathBuf>,
    pub size: u64,
    _staging_dir: Option<PathBuf>,
}

impl Drop for PreparedStandaloneImage {
    fn drop(&mut self) {
        if let Some(dir) = &self._staging_dir {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// True when `path` starts with the Android sparse image magic.
fn starts_with_sparse_magic(path: &Path) -> bool {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok()
        && u32::from_le_bytes(magic) == crate::sparse::SPARSE_MAGIC
}

/// Prepare a standalone partition image (not inside a TAR) for flashing:
/// decompress LZ4/zstd and sparse-expand when needed into a unique temp
/// staging directory, leaving plain raw images at their original path.
pub fn prepare_standalone_image(src: &Path, index: usize) -> Result<PreparedStandaloneImage> {
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image");
    let lname = file_name.to_ascii_lowercase();
    let is_lz4 = lname.ends_with(".lz4");
    let is_zstd = lname.ends_with(".zst") || lname.ends_with(".zstd");
    let compressed = is_lz4 || is_zstd;
    let sparse = starts_with_sparse_magic(src);
    if !compressed && !sparse {
        let size = fs::metadata(src)
            .map_err(|e| BridgeError::Io(format!("{src:?}: {e}")))?
            .len();
        return Ok(PreparedStandaloneImage {
            prepared: src.to_path_buf(),
            lz4_source: None,
            size,
            _staging_dir: None,
        });
    }

    // Create a fresh directory exclusively instead of deleting any existing
    // path: the staging dir holds decompressed firmware and must not be
    // pre-empted by a stale or hostile entry in the shared temp directory.
    let mut created = None;
    for _ in 0..64 {
        let seq = NEXT_STANDALONE_IMAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = std::env::temp_dir().join(format!(
            "fp_odin_image_{}_{}",
            std::process::id(),
            seq
        ));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                created = Some(candidate);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(BridgeError::Io(format!("{candidate:?}: {e}"))),
        }
    }
    let dir = created.ok_or_else(|| {
        BridgeError::Io("could not create a unique standalone-image staging directory".into())
    })?;
    let mut guard = StagingDirGuard {
        path: Some(dir.clone()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| BridgeError::Io(format!("{dir:?}: {e}")))?;
    }

    let staged_name = format!("image_{index}");
    let mut current;
    if is_lz4 {
        let out = dir.join(&staged_name);
        decompress_lz4(src, &out)?;
        current = out;
    } else if is_zstd {
        let out = dir.join(&staged_name);
        decompress_zstd(src, &out)?;
        current = out;
    } else {
        current = src.to_path_buf();
    }
    if starts_with_sparse_magic(&current) {
        let raw = dir.join(format!("{staged_name}.raw"));
        crate::sparse::expand_file(&current.to_string_lossy(), &raw.to_string_lossy())?;
        current = raw;
    }
    let size = fs::metadata(&current)
        .map_err(|e| BridgeError::Io(format!("{current:?}: {e}")))?
        .len();
    let staging_dir = guard.path.take();
    Ok(PreparedStandaloneImage {
        prepared: current,
        lz4_source: is_lz4.then(|| src.to_path_buf()),
        size,
        _staging_dir: staging_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::FirmwareError;

    /// Build a real tar member and append a valid 66-byte `.tar.md5` trailer.
    fn make_tar_md5(tmp: &tempfile::TempDir) -> (String, String) {
        let body = b"hello firmware".to_vec();
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_path("test.img").unwrap();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_cksum(); // MUST be called last (computes checksum over the header)
        b.append(&h, body.as_slice()).unwrap();
        let tar_bytes = b.into_inner().unwrap();
        let md5 = to_hex(&Md5::digest(&tar_bytes));

        let mut full = tar_bytes.clone();
        let fname = "fw.tar";
        let mut trailer = format!("{md5}  {fname}\n").into_bytes();
        trailer.resize(66, 0);
        full.extend_from_slice(&trailer);

        let path = tmp.path().join("fw.tar.md5");
        fs::write(&path, &full).unwrap();
        (path.to_string_lossy().to_string(), md5)
    }

    #[test]
    fn trailer_validates_and_strips() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, expected) = make_tar_md5(&tmp);
        let md5 = verify_md5_trailer(&p).unwrap();
        assert_eq!(md5, expected);
        let (plain, again) = strip_md5_trailer(&p).unwrap();
        assert_eq!(again, expected);
        let member = extract_tar(&plain, tmp.path()).unwrap().pop().unwrap();
        assert_eq!(member.file_name().unwrap(), "test.img");
        assert_eq!(fs::read(&member).unwrap(), b"hello firmware");
    }

    #[test]
    fn trailer_rejects_tampered() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, _) = make_tar_md5(&tmp);
        let mut data = fs::read(&p).unwrap();
        // Flip a byte inside the tar body (first byte of member content).
        data[0] ^= 0xFF;
        // but keep the trailer intact (last 66 bytes untouched)
        fs::write(&p, &data).unwrap();
        assert!(verify_md5_trailer(&p).is_err());
    }

    #[test]
    fn prepare_archive_stages_plain_tar_in_order() {
        // Exercises the parallel member-preparation path end-to-end with a
        // multi-member plain tar: staging must preserve tar order.
        let tmp = tempfile::tempdir().unwrap();
        let mut b = tar::Builder::new(Vec::new());
        for (i, name) in ["boot.img", "recovery.img", "vbmeta.img"]
            .iter()
            .enumerate()
        {
            let body = vec![b'A' + i as u8; 1024];
            let mut h = tar::Header::new_ustar();
            h.set_path(name).unwrap();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append(&h, body.as_slice()).unwrap();
        }
        let tar_bytes = b.into_inner().unwrap();
        let path = tmp.path().join("fw.tar");
        fs::write(&path, &tar_bytes).unwrap();
        let out_dir = tmp.path().join("stage");
        let staged = prepare_archive(&path.to_string_lossy(), &out_dir).unwrap();
        let names: Vec<&str> = staged.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["boot.img", "recovery.img", "vbmeta.img"]);
        for (name, p) in &staged {
            assert!(p.exists(), "{name} not staged");
            assert_eq!(fs::metadata(p).unwrap().len(), 1024);
        }
    }

    #[test]
    fn plain_tar_passes_through_without_trailer() {
        let tmp = tempfile::tempdir().unwrap();
        let body = b"firmware payload".to_vec();
        let path = tmp.path().join("fw.tar");
        fs::write(&path, &body).unwrap();
        assert!(!has_md5_trailer(&path.to_string_lossy()));
    }

    /// Build a tar with an arbitrary (possibly hostile) member name by
    /// hand-crafting the ustar header: the `tar` crate's safe builder
    /// refuses `..`/absolute paths, but real malicious archives are raw
    /// bytes — which is exactly what extract_tar must reject.
    fn make_raw_tar(tmp: &tempfile::TempDir, member: &str, filename: &str) -> String {
        let body = b"evil";
        let mut hdr = [0u8; 512];
        let name = member.as_bytes();
        assert!(name.len() < 100, "member name too long for ustar");
        hdr[..name.len()].copy_from_slice(name);
        hdr[100..108].copy_from_slice(b"0000644\0");
        let size = format!("{:011o}\0", body.len());
        hdr[124..136].copy_from_slice(size.as_bytes());
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[148..156].copy_from_slice(b"        ");
        let sum: u32 = hdr.iter().map(|b| *b as u32).sum();
        let cks = format!("{sum:06o}\0 ");
        hdr[148..156].copy_from_slice(cks.as_bytes());
        let mut tar_bytes = hdr.to_vec();
        let mut content = [0u8; 512];
        content[..body.len()].copy_from_slice(body);
        tar_bytes.extend_from_slice(&content);
        tar_bytes.extend_from_slice(&[0u8; 1024]); // end-of-archive
        let path = tmp.path().join(filename);
        fs::write(&path, &tar_bytes).unwrap();
        path.to_string_lossy().to_string()
    }

    #[test]
    fn traversal_member_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let stage = tmp.path().join("stage");
        for (i, evil) in ["../escape.img", "../../escape.img", "sub/../../escape.img"]
            .iter()
            .enumerate()
        {
            let p = make_raw_tar(&tmp, evil, &format!("evil{i}.tar"));
            let err = extract_tar(&p, &stage).unwrap_err();
            assert!(
                matches!(err, BridgeError::Firmware(FirmwareError::ArchiveError(_))),
                "member {evil}: unexpected {err}"
            );
        }
        assert!(
            !tmp.path().join("escape.img").exists(),
            "traversal member escaped the staging dir"
        );
    }

    #[test]
    fn absolute_member_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let stage = tmp.path().join("stage");
        let p = make_raw_tar(&tmp, "/tmp/absolute.img", "abs.tar");
        let err = extract_tar(&p, &stage).unwrap_err();
        assert!(
            matches!(err, BridgeError::Firmware(FirmwareError::ArchiveError(_))),
            "unexpected {err}"
        );
    }

    /// Build a one-member tar payload (no trailer).
    fn tar_payload(member: &str, body: &[u8]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_path(member).unwrap();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append(&h, body).unwrap();
        b.into_inner().unwrap()
    }

    /// The trailer parser must accept every real-world digest-line variant,
    /// not just the fixed 66-byte two-space form. The digest always covers
    /// the payload bytes that precede the digest line (for a block-aligned
    /// trailer that includes the padding, as any writer of such a file
    /// would have hashed exactly those bytes).
    #[test]
    fn trailer_variants_verify_and_strip() {
        let tmp = tempfile::tempdir().unwrap();
        let tar_bytes = tar_payload("test.img", b"hello firmware");
        let mut padded = tar_bytes.clone();
        padded.extend_from_slice(&vec![0u8; 512 - (tar_bytes.len() % 512)]);
        let digest = |payload: &[u8]| to_hex(&Md5::digest(payload));
        let cases: Vec<(&str, Vec<u8>, Vec<u8>)> = vec![
            (
                "classic",
                tar_bytes.clone(),
                format!("{}  fw.tar\n", digest(&tar_bytes)).into_bytes(),
            ),
            (
                "single-space",
                tar_bytes.clone(),
                format!("{} fw.tar\n", digest(&tar_bytes)).into_bytes(),
            ),
            (
                "binary-mode",
                tar_bytes.clone(),
                format!("{} *fw.tar\n", digest(&tar_bytes)).into_bytes(),
            ),
            (
                "digest-only",
                tar_bytes.clone(),
                format!("{}\n", digest(&tar_bytes)).into_bytes(),
            ),
            (
                "crlf",
                tar_bytes.clone(),
                format!("{}  fw.tar\r\n", digest(&tar_bytes)).into_bytes(),
            ),
            (
                "nul-padded-before",
                padded.clone(),
                format!("{}  fw.tar\n", digest(&padded)).into_bytes(),
            ),
            (
                "nul-padded-after",
                tar_bytes.clone(),
                {
                    let mut v = format!("{}  fw.tar\n", digest(&tar_bytes)).into_bytes();
                    v.resize(66, 0);
                    v
                },
            ),
        ];
        for (label, payload, trailer) in cases {
            let mut full = payload.clone();
            full.extend_from_slice(&trailer);
            let path = tmp.path().join(format!("{label}.tar.md5"));
            fs::write(&path, &full).unwrap();
            let p = path.to_string_lossy().to_string();
            assert!(has_md5_trailer(&p), "{label}: trailer not detected");
            assert_eq!(verify_md5_trailer(&p).unwrap(), digest(&payload), "{label}");
            let (plain, again) = strip_md5_trailer(&p).unwrap();
            assert_eq!(again, digest(&payload), "{label}");
            let member = extract_tar(&plain, &tmp.path().join(format!("stage-{label}")))
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(fs::read(&member).unwrap(), b"hello firmware", "{label}");
            let _ = fs::remove_file(&plain);
        }
    }

    /// A zip renamed to `.tar.md5` (with a digest that matches the zip bytes)
    /// must be rejected by the read-only index before anything is staged.
    #[test]
    fn renamed_zip_is_rejected_before_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let mut zip = b"PK\x03\x04".to_vec();
        zip.extend_from_slice(&[0x14u8; 2000]);
        // Real zips contain NUL bytes; they are the payload/trailer separator.
        zip.extend_from_slice(&[0u8; 16]);
        let md5 = to_hex(&Md5::digest(&zip));
        zip.extend_from_slice(format!("{md5}  fw.tar\n").as_bytes());
        let path = tmp.path().join("fw.tar.md5");
        fs::write(&path, &zip).unwrap();
        // Digest is valid, so the failure has to come from the TAR index.
        assert!(verify_md5_trailer(&path.to_string_lossy()).is_ok());
        let err = stage_archive(&path.to_string_lossy(), &tmp.path().join("stage")).unwrap_err();
        assert!(
            matches!(err, BridgeError::Firmware(FirmwareError::ArchiveError(_))),
            "renamed zip not rejected: {err}"
        );
    }

    /// Staged members keep their archive-relative paths (no basename
    /// collisions) and LZ4 members keep their compressed source for
    /// bootloader-side decompression.
    #[test]
    fn stage_archive_keeps_relative_names_and_lz4_source() {
        let tmp = tempfile::tempdir().unwrap();
        let payload = vec![b'B'; 4096];
        let lz4_bytes = lz4_bytes_of(&payload, lz4_flex::frame::BlockSize::Max64KB, true);
        let mut b = tar::Builder::new(Vec::new());
        for (name, body) in [
            ("boot.img.lz4", lz4_bytes.as_slice()),
            ("meta-data/super_used_size.txt", b"4096".as_slice()),
            ("sub/vbmeta.img", b"vbmeta".as_slice()),
        ] {
            let mut h = tar::Header::new_ustar();
            h.set_path(name).unwrap();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append(&h, body).unwrap();
        }
        let path = tmp.path().join("fw.tar");
        fs::write(&path, b.into_inner().unwrap()).unwrap();
        let staged = stage_archive(&path.to_string_lossy(), &tmp.path().join("stage")).unwrap();
        let names: Vec<&str> = staged.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "boot.img.lz4",
                "meta-data/super_used_size.txt",
                "sub/vbmeta.img"
            ]
        );
        let boot = &staged[0];
        assert!(boot.lz4_source.is_some(), "lz4 source not kept");
        assert_eq!(boot.size, 4096);
        assert_eq!(fs::read(&boot.prepared).unwrap(), payload);
        assert!(staged[1].lz4_source.is_none());
    }

    /// Encode `data` as an LZ4 frame with the given block size and optional
    /// content-size field.
    fn lz4_bytes_of(
        data: &[u8],
        block_size: lz4_flex::frame::BlockSize,
        with_content_size: bool,
    ) -> Vec<u8> {
        use lz4_flex::frame::{BlockMode, FrameEncoder, FrameInfo};
        let mut info = FrameInfo::default();
        info.content_size = with_content_size.then_some(data.len() as u64);
        info.block_size = block_size;
        info.block_mode = BlockMode::Independent;
        info.block_checksums = false;
        info.content_checksum = false;
        let mut enc = FrameEncoder::with_frame_info(info, Vec::new());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn lz4_index_parses_blocks_and_groups_passthrough_slices() {
        let tmp = tempfile::tempdir().unwrap();
        let data = vec![b'A'; 2_621_440]; // 2.5 MiB
        let bytes = lz4_bytes_of(&data, lz4_flex::frame::BlockSize::Max1MB, true);
        let path = tmp.path().join("super.img.lz4");
        fs::write(&path, &bytes).unwrap();

        let index = lz4_frame_index(&path).unwrap();
        assert_eq!(index.content_size, data.len() as u64);
        assert_eq!(index.block_max_size, LZ4_PASSTHROUGH_BLOCK_SIZE);
        assert_eq!(index.blocks.len(), 3, "{:?}", index.blocks);
        assert!(lz4_passthrough_ok(&index));
        assert_eq!(index.file_len, bytes.len() as u64);

        // 1 MiB decompressed per slice -> one block each.
        let slices = lz4_passthrough_slices(&index, LZ4_PASSTHROUGH_BLOCK_SIZE);
        assert_eq!(slices.len(), 3);
        assert_eq!(
            slices.iter().map(|s| s.decompressed_len).collect::<Vec<_>>(),
            vec![1_048_576, 1_048_576, 524_288]
        );
        // Whole-block slices cover the payload between the 15-byte frame
        // header and the 4-byte end mark exactly once, in order.
        let total_stored: u64 = slices.iter().map(|s| s.stored_len).sum();
        assert_eq!(
            total_stored,
            index
                .blocks
                .iter()
                .map(|b| 4 + b.stored_len as u64)
                .sum::<u64>()
        );
        assert_eq!(slices[0].offset, 15);
        let mut reassembled = Vec::new();
        for s in &slices {
            let start = s.offset as usize;
            let end = start + s.stored_len as usize;
            reassembled.extend_from_slice(&bytes[start..end]);
        }
        assert_eq!(reassembled, &bytes[15..bytes.len() - 4]);
        assert_eq!(reassembled.len() as u64, total_stored);

        // 30 MiB slice cap (bootloader staging limit) -> one slice.
        let slices = lz4_passthrough_slices(&index, 30 * 1024 * 1024);
        assert_eq!(slices.len(), 1);
        assert_eq!(slices[0].decompressed_len, data.len() as u64);
    }

    #[test]
    fn lz4_index_rejects_unsupported_frames_and_flags_small_blocks() {
        let tmp = tempfile::tempdir().unwrap();
        let data = vec![b'C'; 4096];
        // 64 KiB blocks parse, but are not accepted for passthrough.
        let small = tmp.path().join("small.lz4");
        fs::write(
            &small,
            lz4_bytes_of(&data, lz4_flex::frame::BlockSize::Max64KB, true),
        )
        .unwrap();
        let index = lz4_frame_index(&small).unwrap();
        assert!(!lz4_passthrough_ok(&index));

        // No content size -> rejected (bootloader needs the declared size).
        let no_size = tmp.path().join("nosize.lz4");
        fs::write(
            &no_size,
            lz4_bytes_of(&data, lz4_flex::frame::BlockSize::Max1MB, false),
        )
        .unwrap();
        assert!(lz4_frame_index(&no_size).is_err());

        // Truncated frame -> rejected.
        let bytes = lz4_bytes_of(&data, lz4_flex::frame::BlockSize::Max1MB, true);
        let truncated = tmp.path().join("trunc.lz4");
        fs::write(&truncated, &bytes[..bytes.len() - 3]).unwrap();
        assert!(lz4_frame_index(&truncated).is_err());

        // Not a frame at all.
        let junk = tmp.path().join("junk.lz4");
        fs::write(&junk, b"not lz4").unwrap();
        assert!(lz4_frame_index(&junk).is_err());
    }

    #[test]
    fn super_used_size_needs_ddp_geometry_magic() {
        let tmp = tempfile::tempdir().unwrap();
        let mut raw = vec![0u8; 0x1004 + 64];
        raw[0x400..0x404].copy_from_slice(&4096u32.to_le_bytes());
        // Without the liblp geometry magic the field is meaningless.
        let p = tmp.path().join("plain.img");
        fs::write(&p, &raw).unwrap();
        assert_eq!(super_used_size_from_raw(&p), None);
        // With the magic at 0x1000 the DDP used size is reported.
        raw[0x1000..0x1004].copy_from_slice(&0x616C_4467u32.to_le_bytes());
        let p = tmp.path().join("ddp.img");
        fs::write(&p, &raw).unwrap();
        assert_eq!(super_used_size_from_raw(&p), Some(4096));
        // A zero field is treated as "not DDP".
        raw[0x400..0x404].copy_from_slice(&0u32.to_le_bytes());
        let p = tmp.path().join("zero.img");
        fs::write(&p, &raw).unwrap();
        assert_eq!(super_used_size_from_raw(&p), None);
        // Short file.
        let p = tmp.path().join("short.img");
        fs::write(&p, &raw[..100]).unwrap();
        assert_eq!(super_used_size_from_raw(&p), None);
    }

    /// A plain `.tar` whose tail merely looks like a digest line must not be
    /// rejected: trailer verification only gates `.md5`-named archives.
    #[test]
    fn plain_tar_with_trailerlike_tail_still_stages() {
        let tmp = tempfile::tempdir().unwrap();
        let mut full = tar_payload("boot.img", b"boot");
        full.extend_from_slice(b"\n");
        full.extend_from_slice(b"0123456789abcdef0123456789abcdef\n");
        let path = tmp.path().join("fw.tar");
        fs::write(&path, &full).unwrap();
        assert!(has_md5_trailer(&path.to_string_lossy()));
        let staged = stage_archive(&path.to_string_lossy(), &tmp.path().join("stage")).unwrap();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].name, "boot.img");
        assert_eq!(fs::read(&staged[0].prepared).unwrap(), b"boot");
    }

    #[test]
    fn stage_tar_md5_uses_bounded_payload_reader() {
        let tmp = tempfile::tempdir().unwrap();
        let raw = tar_payload("boot.img", b"bootdata");
        let md5 = to_hex(&Md5::digest(&raw));
        // Append a trailer whose text would look like garbage to a TAR parser
        // if archive reads were not bounded to the verified payload.
        let mut full = raw.clone();
        full.extend_from_slice(format!("{md5}  fw.tar\n").as_bytes());
        let path = tmp.path().join("fw.tar.md5");
        fs::write(&path, &full).unwrap();
        let staged = stage_archive(&path.to_string_lossy(), &tmp.path().join("stage")).unwrap();
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].name, "boot.img");
        assert_eq!(fs::read(&staged[0].prepared).unwrap(), b"bootdata");
    }

    #[test]
    fn stage_archive_rejects_traversal_member() {
        let tmp = tempfile::tempdir().unwrap();
        let p = make_raw_tar(&tmp, "../escape.img", "evil.tar");
        let err = stage_archive(&p, &tmp.path().join("stage")).unwrap_err();
        assert!(matches!(
            err,
            BridgeError::Firmware(FirmwareError::ArchiveError(_))
        ));
        assert!(!tmp.path().join("escape.img").exists());
    }

    /// `.tar.md5` without a parseable footer is a hard error (damaged
    /// download), not a silent plain-tar flash.
    #[test]
    fn md5_named_archive_without_trailer_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fw.tar.md5");
        fs::write(&path, tar_payload("boot.img", b"boot")).unwrap();
        let err = stage_archive(&path.to_string_lossy(), &tmp.path().join("stage")).unwrap_err();
        assert!(err.to_string().contains("MD5 trailer"), "{err}");
    }

    /// Build a minimal Android sparse image containing one RAW chunk.
    fn sparse_raw_fixture(blk_sz: u32, data: &[u8]) -> Vec<u8> {
        assert!(blk_sz > 0 && data.len() % blk_sz as usize == 0);
        let blocks = (data.len() / blk_sz as usize) as u32;
        let mut d = Vec::new();
        d.extend_from_slice(&0xED26FF3Au32.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes()); // major
        d.extend_from_slice(&0u16.to_le_bytes()); // minor
        d.extend_from_slice(&28u16.to_le_bytes()); // file header size
        d.extend_from_slice(&12u16.to_le_bytes()); // chunk header size
        d.extend_from_slice(&blk_sz.to_le_bytes());
        d.extend_from_slice(&blocks.to_le_bytes());
        d.extend_from_slice(&1u32.to_le_bytes()); // total chunks
        d.extend_from_slice(&0u32.to_le_bytes()); // checksum
        d.extend_from_slice(&0xCAC1u16.to_le_bytes()); // RAW
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&blocks.to_le_bytes());
        d.extend_from_slice(&(12u32 + data.len() as u32).to_le_bytes());
        d.extend_from_slice(data);
        d
    }

    #[test]
    fn super_used_size_reads_sparse_ddp_image() {
        let tmp = tempfile::tempdir().unwrap();
        let mut raw = vec![0u8; 8192]; // two 4096-byte blocks
        raw[0x400..0x404].copy_from_slice(&4096u32.to_le_bytes());
        raw[0x1000..0x1004].copy_from_slice(&0x616C_4467u32.to_le_bytes());
        let sparse = sparse_raw_fixture(4096, &raw);

        let p = tmp.path().join("super_sparse.img");
        fs::write(&p, &sparse).unwrap();
        assert_eq!(super_used_size_from_raw(&p), Some(4096));

        // Sparse non-DDP (no geometry magic) -> None.
        let plain = sparse_raw_fixture(4096, &vec![0u8; 8192]);
        let p = tmp.path().join("plain_sparse.img");
        fs::write(&p, &plain).unwrap();
        assert_eq!(super_used_size_from_raw(&p), None);

        // Sparse DDP with zero used size -> None.
        let mut zero_used = raw.clone();
        zero_used[0x400..0x404].copy_from_slice(&0u32.to_le_bytes());
        let p = tmp.path().join("zero_used_sparse.img");
        fs::write(&p, sparse_raw_fixture(4096, &zero_used)).unwrap();
        assert_eq!(super_used_size_from_raw(&p), None);

        // Truncated sparse stream -> None.
        let p = tmp.path().join("truncated_sparse.img");
        fs::write(&p, &sparse[..sparse.len() - 100]).unwrap();
        assert_eq!(super_used_size_from_raw(&p), None);
    }

    /// Build a sparse image from explicit chunks: (type, output blocks, payload).
    fn sparse_chunks_fixture(
        blk_sz: u32,
        total_blks: u32,
        chunks: &[(u16, u32, &[u8])],
    ) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&0xED26FF3Au32.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes()); // major
        d.extend_from_slice(&0u16.to_le_bytes()); // minor
        d.extend_from_slice(&28u16.to_le_bytes()); // file header size
        d.extend_from_slice(&12u16.to_le_bytes()); // chunk header size
        d.extend_from_slice(&blk_sz.to_le_bytes());
        d.extend_from_slice(&total_blks.to_le_bytes());
        d.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes()); // checksum
        for (ctype, blocks, payload) in chunks {
            d.extend_from_slice(&ctype.to_le_bytes());
            d.extend_from_slice(&0u16.to_le_bytes());
            d.extend_from_slice(&blocks.to_le_bytes());
            d.extend_from_slice(&(12u32 + payload.len() as u32).to_le_bytes());
            d.extend_from_slice(payload);
        }
        d
    }

    #[test]
    fn super_used_size_reads_sparse_fill_pattern() {
        let tmp = tempfile::tempdir().unwrap();
        // FILL repeats a 4-byte pattern and 0x1000 is block-aligned, so the
        // pattern itself lands on the liblp geometry magic while the same
        // bytes at 0x400 make the used size nonzero.
        let pattern = 0x616C_4467u32.to_le_bytes();
        let sparse = sparse_chunks_fixture(4096, 2, &[(0xCAC2, 2, &pattern)]);
        let p = tmp.path().join("fill_ddp.img");
        fs::write(&p, &sparse).unwrap();
        assert_eq!(super_used_size_from_raw(&p), Some(0x616C_4467));
    }

    #[test]
    fn super_used_size_skips_crc32_and_honors_dont_care() {
        let tmp = tempfile::tempdir().unwrap();
        let mut first = vec![0u8; 4096];
        first[0x400..0x404].copy_from_slice(&4096u32.to_le_bytes());
        let mut second = vec![0u8; 4096];
        second[0..4].copy_from_slice(&0x616C_4467u32.to_le_bytes());
        let crc = [0u8; 4];

        // CRC32 emits no logical bytes; the RAW block after it still lands at
        // logical offset 0x1000.
        let sparse = sparse_chunks_fixture(
            4096,
            2,
            &[
                (0xCAC1, 1, &first),
                (0xCAC4, 0, &crc),
                (0xCAC1, 1, &second),
            ],
        );
        let p = tmp.path().join("crc_ddp.img");
        fs::write(&p, &sparse).unwrap();
        assert_eq!(super_used_size_from_raw(&p), Some(4096));

        // DONT_CARE zeroes the block that would hold the geometry magic.
        let sparse =
            sparse_chunks_fixture(4096, 2, &[(0xCAC1, 1, &first), (0xCAC3, 1, &[])]);
        let p = tmp.path().join("dontcare_ddp.img");
        fs::write(&p, &sparse).unwrap();
        assert_eq!(super_used_size_from_raw(&p), None);
    }

    #[test]
    fn prepare_standalone_image_keeps_plain_raw_without_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("boot.img");
        let bytes = vec![b'R'; 1024];
        fs::write(&src, &bytes).unwrap();
        let prepared = prepare_standalone_image(&src, 0).unwrap();
        assert_eq!(prepared.prepared, src);
        assert!(prepared.lz4_source.is_none());
        assert_eq!(prepared.size, bytes.len() as u64);
        drop(prepared);
        assert!(src.exists());
    }

    #[test]
    fn prepare_standalone_image_decompresses_lz4_into_temp_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let payload = vec![b'L'; 8192];
        let frame = lz4_bytes_of(&payload, lz4_flex::frame::BlockSize::Max64KB, true);
        let src = tmp.path().join("boot.img.lz4");
        fs::write(&src, &frame).unwrap();
        let prepared = prepare_standalone_image(&src, 3).unwrap();
        assert_eq!(prepared.lz4_source.as_deref(), Some(src.as_path()));
        assert_ne!(prepared.prepared, src);
        assert_eq!(prepared.size, payload.len() as u64);
        assert_eq!(fs::read(&prepared.prepared).unwrap(), payload);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = prepared._staging_dir.as_ref().unwrap();
            let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "staging dir must be private");
        }
        let staged_path = prepared.prepared.clone();
        assert!(staged_path.exists());
        drop(prepared);
        assert!(!staged_path.exists(), "staged copy should be cleaned up");
        assert!(src.exists(), "user source must remain");
    }

    #[test]
    fn prepare_standalone_image_decompresses_zstd_into_temp_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let payload = vec![b'Z'; 8192];
        let compressed = zstd::stream::encode_all(payload.as_slice(), 3).unwrap();
        let src = tmp.path().join("boot.img.zst");
        fs::write(&src, &compressed).unwrap();
        let prepared = prepare_standalone_image(&src, 2).unwrap();
        assert!(prepared.lz4_source.is_none());
        assert_eq!(prepared.size, payload.len() as u64);
        assert_eq!(fs::read(&prepared.prepared).unwrap(), payload);
        let staged_path = prepared.prepared.clone();
        drop(prepared);
        assert!(!staged_path.exists());
        assert!(src.exists());
    }

    #[test]
    fn prepare_standalone_image_expands_sparse_and_cleans_up() {
        let tmp = tempfile::tempdir().unwrap();
        let raw = vec![b'S'; 8192];
        let sparse = sparse_raw_fixture(4096, &raw);
        let src = tmp.path().join("super.img");
        fs::write(&src, &sparse).unwrap();
        let prepared = prepare_standalone_image(&src, 1).unwrap();
        assert!(prepared.lz4_source.is_none());
        assert_ne!(prepared.prepared, src);
        assert_eq!(prepared.size, raw.len() as u64);
        let expanded = fs::read(&prepared.prepared).unwrap();
        assert_eq!(expanded, raw);
        assert_ne!(
            u32::from_le_bytes(expanded[0..4].try_into().unwrap()),
            0xED26FF3A
        );
        let staged_path = prepared.prepared.clone();
        drop(prepared);
        assert!(!staged_path.exists());
        assert!(src.exists());
    }

    #[test]
    fn prepare_standalone_image_rejects_invalid_lz4() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("bad.img.lz4");
        fs::write(&src, b"not an lz4 frame").unwrap();
        assert!(prepare_standalone_image(&src, 0).is_err());
    }

    fn multi_tar(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (name, body) in members {
            let mut h = tar::Header::new_ustar();
            h.set_path(name).unwrap();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append(&h, *body).unwrap();
        }
        b.into_inner().unwrap()
    }

    fn read_all_member(member: &PreparedArchiveMember) -> Vec<u8> {
        let mut r = open_prepared_reader(member).unwrap();
        let mut out = Vec::new();
        r.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn prepare_archive_members_streams_all_member_kinds_without_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let raw = (0..4096u32).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        let lz4_payload = (0..70_000u32).map(|i| (i % 239) as u8).collect::<Vec<_>>();
        let lz4 = lz4_bytes_of(
            &lz4_payload,
            lz4_flex::frame::BlockSize::Max64KB,
            true,
        );
        let zst_payload = (0..5000u32).map(|i| (i % 199) as u8).collect::<Vec<_>>();
        let zst = zstd::stream::encode_all(zst_payload.as_slice(), 3).unwrap();
        let sparse_raw = vec![b'S'; 8192];
        let sparse = sparse_raw_fixture(4096, &sparse_raw);
        let metadata = b"8192";

        let tar_bytes = multi_tar(&[
            ("boot.img.lz4", &lz4),
            ("vendor.img.zst", &zst),
            ("super.img", &sparse),
            ("raw.img", &raw),
            ("meta-data/super_used_size.txt", metadata),
        ]);
        let path = tmp.path().join("fw.tar");
        fs::write(&path, &tar_bytes).unwrap();
        let archive = path.to_string_lossy().to_string();
        let workdir = tmp.path().join("fallback-stage");
        let prepared = prepare_archive_members(&archive, &workdir).unwrap();
        assert!(
            !workdir.exists(),
            "streaming prepare must not create/extract into fallback workdir"
        );
        let names: Vec<&str> = prepared.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "boot.img.lz4",
                "vendor.img.zst",
                "super.img",
                "raw.img",
                "meta-data/super_used_size.txt"
            ]
        );
        for m in &prepared {
            assert!(matches!(
                &m.storage,
                MemberStorage::ArchiveRange { archive: a, .. } if a == &archive
            ));
        }

        let boot = &prepared[0];
        assert!(matches!(boot.encoding, MemberEncoding::Lz4Indexed { .. }));
        assert!(boot.lz4_source);
        assert_eq!(boot.stored_size, lz4.len() as u64);
        assert_eq!(boot.prepared_size, lz4_payload.len() as u64);
        assert!(boot.sparse.is_none());
        assert_eq!(read_all_member(boot), lz4_payload);

        let vendor = &prepared[1];
        assert!(matches!(vendor.encoding, MemberEncoding::Zstd));
        assert!(!vendor.lz4_source);
        assert_eq!(vendor.prepared_size, zst_payload.len() as u64);
        assert_eq!(read_all_member(vendor), zst_payload);

        let super_member = &prepared[2];
        assert!(matches!(super_member.encoding, MemberEncoding::Raw));
        assert!(!super_member.lz4_source);
        assert_eq!(super_member.prepared_size, sparse_raw.len() as u64);
        let info = super_member.sparse.expect("sparse info missing");
        assert_eq!(info.expanded_size, sparse_raw.len() as u64);
        assert_eq!(read_all_member(super_member), sparse_raw);

        let raw_member = &prepared[3];
        assert!(matches!(raw_member.encoding, MemberEncoding::Raw));
        assert_eq!(raw_member.prepared_size, raw.len() as u64);
        assert_eq!(read_all_member(raw_member), raw);

        let meta_member = &prepared[4];
        assert_eq!(
            read_prepared_bytes(meta_member, 64 * 1024).unwrap(),
            metadata
        );
        assert_eq!(
            read_prepared_bytes(meta_member, metadata.len()).unwrap(),
            metadata
        );
        let err = read_prepared_bytes(meta_member, metadata.len() - 1).unwrap_err();
        assert!(
            matches!(err, BridgeError::InvalidArgument(_)),
            "unexpected error {err}"
        );
    }

    #[test]
    fn prepare_archive_members_verifies_md5_trailer_and_bounds_payload() {
        let tmp = tempfile::tempdir().unwrap();
        let raw = tar_payload("boot.img", b"bootdata");
        let md5 = to_hex(&Md5::digest(&raw));
        let mut full = raw.clone();
        full.extend_from_slice(format!("{md5}  fw.tar\n").as_bytes());
        let path = tmp.path().join("fw.tar.md5");
        fs::write(&path, &full).unwrap();
        let archive = path.to_string_lossy().to_string();
        let workdir = tmp.path().join("stage");
        let prepared = prepare_archive_members(&archive, &workdir).unwrap();
        assert!(!workdir.exists());
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].name, "boot.img");
        assert_eq!(prepared[0].prepared_size, 8);
        assert_eq!(read_all_member(&prepared[0]), b"bootdata");
        assert!(matches!(
            prepared[0].storage,
            MemberStorage::ArchiveRange { .. }
        ));

        // Tampering with the payload must fail pre-USB validation.
        let mut bad = full.clone();
        bad[600] ^= 0xFF;
        let bad_path = tmp.path().join("bad.tar.md5");
        fs::write(&bad_path, &bad).unwrap();
        assert!(prepare_archive_members(&bad_path.to_string_lossy(), &workdir).is_err());
        assert!(!workdir.exists());
    }

    #[test]
    fn prepare_archive_members_detects_ddp_super_used_size() {
        let tmp = tempfile::tempdir().unwrap();
        let mut raw = vec![0u8; 8192];
        raw[0x400..0x404].copy_from_slice(&4096u32.to_le_bytes());
        raw[0x1000..0x1004].copy_from_slice(&0x616C_4467u32.to_le_bytes());
        let sparse = sparse_raw_fixture(4096, &raw);
        let lz4_raw = lz4_bytes_of(&raw, lz4_flex::frame::BlockSize::Max64KB, true);
        let lz4_sparse = lz4_bytes_of(&sparse, lz4_flex::frame::BlockSize::Max64KB, true);
        let zst_sparse = zstd::stream::encode_all(sparse.as_slice(), 3).unwrap();
        let tar_bytes = multi_tar(&[
            ("super_raw.img", &raw),
            ("super_sparse.img", &sparse),
            ("super_lz4.img.lz4", &lz4_raw),
            ("super_lz4_sparse.img.lz4", &lz4_sparse),
            ("super_zst_sparse.img.zst", &zst_sparse),
        ]);
        let path = tmp.path().join("fw.tar");
        fs::write(&path, &tar_bytes).unwrap();
        let prepared = prepare_archive_members(
            &path.to_string_lossy(),
            &tmp.path().join("unused-stage"),
        )
        .unwrap();
        for m in &prepared {
            assert_eq!(
                m.super_used_size,
                Some(4096),
                "{}: missing DDP used size",
                m.name
            );
            assert_eq!(m.prepared_size, raw.len() as u64, "{}", m.name);
            assert_eq!(read_all_member(m), raw, "{}", m.name);
        }
        assert!(prepared[0].sparse.is_none());
        assert!(prepared[1].sparse.is_some());
        assert!(matches!(
            prepared[2].encoding,
            MemberEncoding::Lz4Indexed { .. }
        ));
        assert!(prepared[2].sparse.is_none());
        assert!(matches!(
            prepared[3].encoding,
            MemberEncoding::Lz4Indexed { .. }
        ));
        assert!(prepared[3].sparse.is_some());
        assert!(matches!(prepared[4].encoding, MemberEncoding::Zstd));
        assert!(prepared[4].sparse.is_some());
    }

    #[test]
    fn lz4_range_index_is_frame_relative_and_bounds_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let data = vec![b'A'; 1_572_864]; // 1.5 MiB -> two 1 MiB blocks
        let lz4_bytes = lz4_bytes_of(&data, lz4_flex::frame::BlockSize::Max1MB, true);
        let tar_bytes = multi_tar(&[
            ("prefix.bin", &vec![b'P'; 777]),
            ("boot.img.lz4", &lz4_bytes),
        ]);
        let path = tmp.path().join("fw.tar");
        fs::write(&path, &tar_bytes).unwrap();
        let prepared = prepare_archive_members(
            &path.to_string_lossy(),
            &tmp.path().join("unused-stage"),
        )
        .unwrap();
        let lz4_member = &prepared[1];
        let member_offset = match &lz4_member.storage {
            MemberStorage::ArchiveRange { offset, .. } => *offset,
            other => panic!("unexpected storage {other:?}"),
        };
        assert!(member_offset > 0);
        let index = match &lz4_member.encoding {
            MemberEncoding::Lz4Indexed { index } => index.clone(),
            other => panic!("unexpected encoding {other:?}"),
        };
        assert_eq!(index.content_size, data.len() as u64);
        assert_eq!(index.block_max_size, LZ4_PASSTHROUGH_BLOCK_SIZE);
        assert_eq!(index.file_len, lz4_bytes.len() as u64);
        assert_eq!(index.blocks.len(), 2);
        assert_eq!(index.blocks[0].offset, 15, "offsets must be frame-relative");

        // A standalone file index produces the same frame-relative offsets.
        let standalone = tmp.path().join("boot.img.lz4");
        fs::write(&standalone, &lz4_bytes).unwrap();
        let file_index = lz4_frame_index(&standalone).unwrap();
        assert_eq!(file_index.content_size, index.content_size);
        assert_eq!(file_index.file_len, index.file_len);
        assert_eq!(
            file_index.blocks.iter().map(|b| b.offset).collect::<Vec<_>>(),
            index.blocks.iter().map(|b| b.offset).collect::<Vec<_>>()
        );

        let range_index =
            lz4_frame_index_range(&path, member_offset, lz4_bytes.len() as u64).unwrap();
        assert_eq!(range_index.content_size, index.content_size);
        assert_eq!(range_index.file_len, index.file_len);
        assert_eq!(
            range_index
                .blocks
                .iter()
                .map(|b| (b.offset, b.stored_len))
                .collect::<Vec<_>>(),
            index
                .blocks
                .iter()
                .map(|b| (b.offset, b.stored_len))
                .collect::<Vec<_>>()
        );

        // Passthrough slices read via archive offset + frame-relative offset
        // must be byte-identical to the frame bytes.
        let archive_bytes = fs::read(&path).unwrap();
        let slices = lz4_passthrough_slices(&index, LZ4_PASSTHROUGH_BLOCK_SIZE);
        assert_eq!(slices.len(), 2);
        let mut reassembled = Vec::new();
        for s in &slices {
            let start = member_offset as usize + s.offset as usize;
            let end = start + s.stored_len as usize;
            reassembled.extend_from_slice(&archive_bytes[start..end]);
        }
        assert_eq!(
            reassembled,
            &lz4_bytes[15..lz4_bytes.len() - 4],
            "slice reads do not match the frame payload"
        );

        let archive_len = archive_bytes.len() as u64;
        assert!(lz4_frame_index_range(&path, archive_len, 1).is_err());
        assert!(lz4_frame_index_range(&path, archive_len - 10, 11).is_err());
        assert!(lz4_frame_index_range(&path, u64::MAX, 1).is_err());
        assert!(
            lz4_frame_index_range(
                &path,
                member_offset,
                lz4_bytes.len() as u64 + 4
            )
            .is_err(),
            "trailing bytes in the range must be rejected as length mismatch"
        );
    }

    #[test]
    fn prepare_archive_members_lz4_stream_without_content_size() {
        let tmp = tempfile::tempdir().unwrap();
        let payload = (0..9000u32).map(|i| (i % 247) as u8).collect::<Vec<_>>();
        let stream_frame =
            lz4_bytes_of(&payload, lz4_flex::frame::BlockSize::Max64KB, false);
        let sparse_raw = vec![b'S'; 8192];
        let sparse = sparse_raw_fixture(4096, &sparse_raw);
        let sparse_frame =
            lz4_bytes_of(&sparse, lz4_flex::frame::BlockSize::Max64KB, false);
        let tar_bytes = multi_tar(&[
            ("boot.img.lz4", &stream_frame),
            ("super_sparse.img.lz4", &sparse_frame),
        ]);
        let path = tmp.path().join("fw.tar");
        fs::write(&path, &tar_bytes).unwrap();
        let prepared = prepare_archive_members(
            &path.to_string_lossy(),
            &tmp.path().join("unused-stage"),
        )
        .unwrap();
        let boot = &prepared[0];
        assert!(matches!(boot.encoding, MemberEncoding::Lz4Stream));
        assert!(boot.lz4_source);
        assert_eq!(boot.prepared_size, payload.len() as u64);
        assert_eq!(read_all_member(boot), payload);

        let sparse_member = &prepared[1];
        assert!(matches!(
            sparse_member.encoding,
            MemberEncoding::Lz4Stream
        ));
        let info = sparse_member.sparse.expect("sparse info missing");
        assert_eq!(info.expanded_size, sparse_raw.len() as u64);
        assert_eq!(sparse_member.prepared_size, sparse_raw.len() as u64);
        assert_eq!(read_all_member(sparse_member), sparse_raw);
    }

    #[test]
    fn prepare_archive_members_rejects_corrupt_members_without_staging() {
        let tmp = tempfile::tempdir().unwrap();
        let valid_sparse = sparse_raw_fixture(4096, &vec![b'S'; 8192]);
        let truncated_sparse = valid_sparse[..valid_sparse.len() - 100].to_vec();
        let mut bad_sparse_header = crate::sparse::SPARSE_MAGIC.to_le_bytes().to_vec();
        bad_sparse_header.extend_from_slice(&[0u8; 8]);
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("bad.img.lz4", b"not an lz4 frame".to_vec()),
            ("bad.img.zst", b"not a zstd frame".to_vec()),
            ("bad_sparse.img", truncated_sparse),
            ("bad_sparse_header.img", bad_sparse_header),
        ];
        for (i, (name, body)) in cases.iter().enumerate() {
            let tar_bytes = multi_tar(&[(name, body.as_slice())]);
            let path = tmp.path().join(format!("fw{i}.tar"));
            fs::write(&path, &tar_bytes).unwrap();
            let workdir = tmp.path().join(format!("stage{i}"));
            let err = prepare_archive_members(&path.to_string_lossy(), &workdir)
                .expect_err(&format!("{name} must be rejected"));
            assert!(
                matches!(err, BridgeError::InvalidArgument(_)),
                "{name}: unexpected error {err}"
            );
            assert!(
                !workdir.exists(),
                "{name}: regular archive fell back to staging"
            );
        }
    }

    #[test]
    fn prepare_archive_members_rejects_traversal_member() {
        let tmp = tempfile::tempdir().unwrap();
        let p = make_raw_tar(&tmp, "../escape.img", "evil.tar");
        let workdir = tmp.path().join("stage");
        let err = prepare_archive_members(&p, &workdir).unwrap_err();
        assert!(
            matches!(err, BridgeError::Firmware(FirmwareError::ArchiveError(_))),
            "unexpected {err}"
        );
        assert!(!workdir.exists());
        assert!(!tmp.path().join("escape.img").exists());
    }
}
