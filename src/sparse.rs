//! Android sparse image expansion — replaces `simg2img` for Samsung firmware
//! (super.img / vendor.img ship sparse inside Odyssey/tar archives).
//!
//! Sparse v1 format (ANDROID_SPARSE_IMG_MAGIC 0xED26FF3A):
//!   header: magic u32, major u16, minor u16, file_hdr_sz u16, chunk_hdr_sz u16,
//!           blk_sz u32, total_blks u32, total_chunks u32, image checksum u32
//!   chunk header: type u16, reserved u16, chunk_sz u32 (output blocks), total_sz u32
//!   chunk types: RAW(0xCAC1), FILL(0xCAC2), DONT_CARE(0xCAC3), CRC32(0xCAC4)

use crate::error::{BridgeError, Result};
use std::io::{self, Read, Write};

pub const SPARSE_MAGIC: u32 = 0xED26FF3A;
const CT_RAW: u16 = 0xCAC1;
const CT_FILL: u16 = 0xCAC2;
const CT_DONT_CARE: u16 = 0xCAC3;
const CT_CRC32: u16 = 0xCAC4;

/// True if `data` begins with the sparse image magic.
pub fn is_sparse(data: &[u8]) -> bool {
    data.len() >= 4 && u32::from_le_bytes([data[0], data[1], data[2], data[3]]) == SPARSE_MAGIC
}

/// Expand a sparse image in memory to the raw output image.
pub fn expand(data: &[u8]) -> Result<Vec<u8>> {
    let mut input = data;
    let mut out = Vec::new();
    expand_reader(&mut input, &mut out)?;
    Ok(out)
}

const COPY_BUF: usize = 64 * 1024;

fn sparse_truncated(what: &str) -> BridgeError {
    BridgeError::InvalidArgument(format!("sparse {what} truncated"))
}

fn read_exact_sparse<R: Read>(src: &mut R, buf: &mut [u8], what: &str) -> Result<()> {
    src.read_exact(buf).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            sparse_truncated(what)
        } else {
            BridgeError::Io(format!("read sparse {what}: {e}"))
        }
    })
}

fn skip_exact<R: Read>(src: &mut R, mut remaining: u64, what: &str) -> Result<()> {
    let mut buf = [0u8; COPY_BUF];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        read_exact_sparse(src, &mut buf[..want], what)?;
        remaining -= want as u64;
    }
    Ok(())
}

fn copy_exact<R: Read, W: Write>(
    src: &mut R,
    dst: &mut W,
    mut remaining: u64,
    what: &str,
) -> Result<()> {
    let mut buf = [0u8; COPY_BUF];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        read_exact_sparse(src, &mut buf[..want], what)?;
        dst.write_all(&buf[..want])
            .map_err(|e| BridgeError::Io(format!("write sparse {what}: {e}")))?;
        remaining -= want as u64;
    }
    Ok(())
}

fn write_zeros<W: Write>(dst: &mut W, mut remaining: u64) -> Result<()> {
    let zeros = [0u8; COPY_BUF];
    while remaining > 0 {
        let n = remaining.min(zeros.len() as u64) as usize;
        dst.write_all(&zeros[..n])
            .map_err(|e| BridgeError::Io(format!("write sparse DONT_CARE: {e}")))?;
        remaining -= n as u64;
    }
    Ok(())
}

fn write_fill<W: Write>(dst: &mut W, fill: &[u8; 4], mut remaining: u64) -> Result<()> {
    let mut buf = [0u8; COPY_BUF];
    for (i, b) in buf.iter_mut().enumerate() {
        *b = fill[i % 4];
    }
    while remaining > 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        dst.write_all(&buf[..n])
            .map_err(|e| BridgeError::Io(format!("write sparse FILL: {e}")))?;
        remaining -= n as u64;
    }
    Ok(())
}

/// Streaming sparse-image expansion: reads the sparse stream chunk by chunk
/// and writes the raw image to `dst` without ever materialising the whole
/// expanded image in memory. Validates every chunk/header bound before
/// writing that chunk's bytes.
pub fn expand_reader<R: Read, W: Write>(mut src: R, dst: &mut W) -> Result<()> {
    let mut header = [0u8; 28];
    read_exact_sparse(&mut src, &mut header, "header")?;
    let magic = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if magic != SPARSE_MAGIC {
        return Err(BridgeError::InvalidArgument("not a sparse image".into()));
    }
    let hw = |off: usize| u16::from_le_bytes([header[off], header[off + 1]]);
    let file_hdr_sz = hw(8) as usize;
    let chunk_hdr_sz = hw(10) as usize;
    let blk_sz = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let total_chunks = u32::from_le_bytes([header[20], header[21], header[22], header[23]]);
    if blk_sz == 0 || blk_sz > (1 << 26) {
        return Err(BridgeError::InvalidArgument(
            "insane sparse block size".into(),
        ));
    }
    if file_hdr_sz < header.len() || chunk_hdr_sz < 12 {
        return Err(BridgeError::InvalidArgument(
            "invalid sparse header sizes".into(),
        ));
    }
    if file_hdr_sz > header.len() {
        skip_exact(&mut src, (file_hdr_sz - header.len()) as u64, "header")?;
    }
    let mut chunk_hdr = vec![0u8; chunk_hdr_sz];
    for _ in 0..total_chunks {
        read_exact_sparse(&mut src, &mut chunk_hdr, "chunk")?;
        let ctype = u16::from_le_bytes([chunk_hdr[0], chunk_hdr[1]]);
        let chunk_sz =
            u32::from_le_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]) as u64;
        let total_sz =
            u32::from_le_bytes([chunk_hdr[8], chunk_hdr[9], chunk_hdr[10], chunk_hdr[11]])
                as u64;
        if total_sz < chunk_hdr_sz as u64 {
            return Err(BridgeError::InvalidArgument("sparse chunk overrun".into()));
        }
        let payload_len = total_sz - chunk_hdr_sz as u64;
        let out_len = chunk_sz
            .checked_mul(blk_sz as u64)
            .ok_or_else(|| BridgeError::InvalidArgument("sparse chunk size overflow".into()))?;
        match ctype {
            CT_RAW => {
                if payload_len < out_len {
                    return Err(BridgeError::InvalidArgument("sparse RAW overrun".into()));
                }
                copy_exact(&mut src, dst, out_len, "RAW")?;
                skip_exact(&mut src, payload_len - out_len, "RAW")?;
            }
            CT_FILL => {
                if payload_len < 4 {
                    return Err(BridgeError::InvalidArgument("sparse FILL overrun".into()));
                }
                let mut fill = [0u8; 4];
                read_exact_sparse(&mut src, &mut fill, "FILL")?;
                write_fill(dst, &fill, out_len)?;
                skip_exact(&mut src, payload_len - 4, "FILL")?;
            }
            CT_DONT_CARE => {
                write_zeros(dst, out_len)?;
                skip_exact(&mut src, payload_len, "DONT_CARE")?;
            }
            CT_CRC32 => {
                skip_exact(&mut src, payload_len, "CRC32")?;
            }
            other => {
                return Err(BridgeError::InvalidArgument(format!(
                    "unknown sparse chunk type 0x{other:04x}"
                )));
            }
        }
    }
    Ok(())
}

/// Expand sparse file → raw file, streaming chunk by chunk. The output file
/// is removed if validation or I/O fails part-way through.
pub fn expand_file(src: &str, dst: &str) -> Result<()> {
    let input = std::fs::File::open(src).map_err(|e| BridgeError::Io(format!("read {src}: {e}")))?;
    let output =
        std::fs::File::create(dst).map_err(|e| BridgeError::Io(format!("write {dst}: {e}")))?;
    let result = {
        let mut reader = io::BufReader::new(input);
        let mut writer = io::BufWriter::new(output);
        let r = expand_reader(&mut reader, &mut writer)
            .and_then(|_| writer.flush().map_err(|e| BridgeError::Io(format!("write {dst}: {e}"))));
        r
    };
    if result.is_err() {
        let _ = std::fs::remove_file(dst);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sparse_fixture() -> Vec<u8> {
        // sparse header: 28 bytes, chunk header 12 bytes, block size 512
        let mut d = Vec::new();
        d.extend_from_slice(&SPARSE_MAGIC.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes()); // major
        d.extend_from_slice(&0u16.to_le_bytes()); // minor
        d.extend_from_slice(&28u16.to_le_bytes()); // file hdr size
        d.extend_from_slice(&12u16.to_le_bytes()); // chunk hdr size
        d.extend_from_slice(&512u32.to_le_bytes()); // blk size
        d.extend_from_slice(&2u32.to_le_bytes()); // total blocks output
        d.extend_from_slice(&3u32.to_le_bytes()); // chunk count
        d.extend_from_slice(&0u32.to_le_bytes()); // image checksum

        // chunk 1: RAW, 1 block ("HELLO ..." 512 bytes)
        let raw = vec![b'H'; 512];
        d.extend_from_slice(&CT_RAW.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&1u32.to_le_bytes()); // chunk_sz (blocks)
        d.extend_from_slice(&(12u32 + 512).to_le_bytes()); // total_sz
        d.extend_from_slice(&raw);

        // chunk 2: FILL 0xAB, 0 blocks? -> use DONT_CARE for hole then fill.
        d.extend_from_slice(&CT_DONT_CARE.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&1u32.to_le_bytes()); // one hole block
        d.extend_from_slice(&12u32.to_le_bytes());

        // chunk 3: FILL with 0xCC everywhere (0 blocks means 0 bytes — use 0 blocks)
        d.extend_from_slice(&CT_FILL.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes()); // 0 blocks
        d.extend_from_slice(&(12u32 + 4).to_le_bytes());
        d.extend_from_slice(&0xCCCCCCCCu32.to_le_bytes());
        d
    }

    #[test]
    fn expands_raw_and_dontcare() {
        let out = expand(&sparse_fixture()).unwrap();
        assert_eq!(out.len(), 2 * 512);
        assert!(out[..512].iter().all(|&b| b == b'H'));
        assert!(out[512..].iter().all(|&b| b == 0));
    }

    #[test]
    fn rejects_non_sparse() {
        assert!(expand(b"not sparse").is_err());
        assert!(!is_sparse(b"not sparse"));
    }

    #[test]
    fn streaming_expand_file_matches_in_memory_and_cleans_up_on_error() {
        let tmp = tempfile::tempdir().unwrap();
        let good = sparse_fixture();
        let src = tmp.path().join("sparse.img");
        let dst = tmp.path().join("raw.img");
        std::fs::write(&src, &good).unwrap();
        expand_file(src.to_str().unwrap(), dst.to_str().unwrap()).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), expand(&good).unwrap());

        // A truncated chunk must fail and must not leave a partial output.
        let bad = tmp.path().join("bad.img");
        let bad_dst = tmp.path().join("bad.raw");
        std::fs::write(&bad, &good[..good.len() - 10]).unwrap();
        assert!(expand_file(bad.to_str().unwrap(), bad_dst.to_str().unwrap()).is_err());
        assert!(!bad_dst.exists(), "partial sparse output was left behind");
    }

    #[test]
    fn streaming_expand_handles_large_fill_and_holes() {
        // A 4 MiB DONT_CARE + FILL image would be wasteful to assert in the
        // old in-memory path; the streaming path writes it in fixed chunks.
        let mut d = Vec::new();
        let blocks = 1024u32;
        let blk_sz = 4096u32;
        d.extend_from_slice(&SPARSE_MAGIC.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&28u16.to_le_bytes());
        d.extend_from_slice(&12u16.to_le_bytes());
        d.extend_from_slice(&blk_sz.to_le_bytes());
        d.extend_from_slice(&(blocks * 2).to_le_bytes());
        d.extend_from_slice(&2u32.to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
        // DONT_CARE: 4 MiB of zeros.
        d.extend_from_slice(&CT_DONT_CARE.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&blocks.to_le_bytes());
        d.extend_from_slice(&12u32.to_le_bytes());
        // FILL: 4 MiB of 0xA5A5A5A5.
        d.extend_from_slice(&CT_FILL.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&blocks.to_le_bytes());
        d.extend_from_slice(&16u32.to_le_bytes());
        d.extend_from_slice(&0xA5A5A5A5u32.to_le_bytes());
        let mut r = d.as_slice();
        let mut out = Vec::new();
        expand_reader(&mut r, &mut out).unwrap();
        assert_eq!(out.len(), 8 * 1024 * 1024);
        assert!(out[..4 * 1024 * 1024].iter().all(|&b| b == 0));
        assert!(out[4 * 1024 * 1024..].iter().all(|&b| b == 0xA5));
    }
}
