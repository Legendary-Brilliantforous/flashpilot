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
        let size = e
            .header()
            .size()
            .map_err(|e| BridgeError::Io(e.to_string()))?;
        members.push(TarMember { path: name, size });
    }
    Ok(ArchiveIndex { members })
}

/// Read-only TAR index: validates every member header (ustar/GNU/PAX, base
/// 256 sizes) and records names + sizes without writing anything to disk.
/// A renamed zip, a truncated download, or a corrupt header is rejected
/// here - before any device is touched or any byte staged.
pub fn index_archive(path: &str) -> Result<ArchiveIndex> {
    let f = File::open(path).map_err(|e| BridgeError::Io(format!("{path}: {e}")))?;
    index_archive_reader(f)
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
    let ext_is_md5 = Path::new(tar_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("md5"))
        .unwrap_or(false);
    let located = locate_md5_trailer(tar_path)?;
    let payload_len = match located {
        Some(t) => match verify_payload_md5(tar_path, t.payload_len, &t.md5_hex) {
            Ok(md5) => {
                eprintln!("[archive] tar.md5 trailer verified: {md5}");
                Some(t.payload_len)
            }
            Err(e) if ext_is_md5 => return Err(e),
            Err(e) => {
                eprintln!("[archive] ignoring trailer-like tail on a plain tar ({e})");
                None
            }
        },
        None if ext_is_md5 => {
            return Err(BridgeError::Firmware(
                crate::error::FirmwareError::ArchiveError(format!(
                    "{tar_path}: .tar.md5 has no valid MD5 trailer (damaged download?)"
                )),
            ));
        }
        None => None,
    };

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
pub fn prepare_archive(tar_path: &str, out_dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    Ok(stage_archive(tar_path, out_dir)?
        .into_iter()
        .map(|m| (m.name, m.prepared))
        .collect())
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
    let mut header = [0u8; 15];
    f.read_exact(&mut header)
        .map_err(|e| BridgeError::InvalidArgument(format!("lz4 header {path:?}: {e}")))?;
    let magic = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if magic != LZ4_FRAME_MAGIC {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: not an LZ4 frame (magic 0x{magic:08x})"
        )));
    }
    let flg = header[4];
    let bd = header[5];
    let version = (flg >> 6) & 0x03;
    if version != 1 {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: unsupported LZ4 frame version {version}"
        )));
    }
    let block_independence = flg & 0x20 != 0;
    let block_checksum = flg & 0x10 != 0;
    let content_size_flag = flg & 0x08 != 0;
    let content_checksum = flg & 0x04 != 0;
    let dict_id = flg & 0x01 != 0;
    if !block_independence {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: LZ4 linked blocks are not accepted for passthrough"
        )));
    }
    if block_checksum || dict_id {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: LZ4 block checksums/dictionary are not accepted for passthrough"
        )));
    }
    if !content_size_flag {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: LZ4 frame has no content size"
        )));
    }
    let block_max_size = match (bd >> 4) & 0x07 {
        4 => 64 * 1024,
        5 => 256 * 1024,
        6 => LZ4_PASSTHROUGH_BLOCK_SIZE,
        7 => 4 * 1024 * 1024,
        other => {
            return Err(BridgeError::InvalidArgument(format!(
                "{path:?}: invalid LZ4 block size code {other}"
            )))
        }
    };
    let content_size = u64::from_le_bytes([
        header[6], header[7], header[8], header[9], header[10], header[11], header[12], header[13],
    ]);
    if content_size == 0 {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: LZ4 frame declares zero content"
        )));
    }
    // Header layout: magic(4) FLG(1) BD(1) contentSize(8) [dictID] HC(1).
    // Dict ID is rejected above, so the data starts right after 15 bytes.
    let mut offset: u64 = 15;
    let mut blocks = Vec::new();
    loop {
        if offset + 4 > file_len {
            return Err(BridgeError::InvalidArgument(format!(
                "{path:?}: truncated LZ4 block table"
            )));
        }
        f.seek(SeekFrom::Start(offset))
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
                "{path:?}: LZ4 block with zero stored length"
            )));
        }
        let uncompressed = field & 0x8000_0000 != 0;
        if uncompressed && stored_len as u64 > block_max_size {
            return Err(BridgeError::InvalidArgument(format!(
                "{path:?}: uncompressed LZ4 block larger than its block size"
            )));
        }
        blocks.push(Lz4Block {
            offset,
            stored_len,
            uncompressed,
        });
        offset = offset
            .checked_add(4 + stored_len as u64)
            .ok_or_else(|| BridgeError::InvalidArgument(format!("{path:?}: LZ4 block overflow")))?;
        if offset > file_len {
            return Err(BridgeError::InvalidArgument(format!(
                "{path:?}: LZ4 block exceeds file size"
            )));
        }
    }
    if content_checksum {
        offset += 4;
    }
    if offset != file_len {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: LZ4 frame length mismatch (parsed {offset} of {file_len} bytes)"
        )));
    }
    if blocks.is_empty() {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: LZ4 frame has no blocks"
        )));
    }
    // Every block except the last decompresses to exactly block_max_size.
    let full_blocks = blocks.len() as u64 - 1;
    if full_blocks * block_max_size >= content_size
        || blocks.len() as u64 * block_max_size < content_size
    {
        return Err(BridgeError::InvalidArgument(format!(
            "{path:?}: LZ4 content size {content_size} is inconsistent with {} block(s) of {block_max_size} bytes",
            blocks.len()
        )));
    }
    Ok(Lz4FrameIndex {
        content_size,
        block_max_size,
        blocks,
        file_len,
    })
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

/// Samsung DDP `super_used_size` (in 512-byte sectors) from a raw `super`
/// image: the field lives at offset 0x400 and is only meaningful when the
/// liblp geometry magic is present at 0x1000. Returns `None` for standard
/// (non-DDP) images and for truncated prefixes.
pub fn super_used_size_from_raw(path: &Path) -> Option<u32> {
    let mut f = File::open(path).ok()?;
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
}
