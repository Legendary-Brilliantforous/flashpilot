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

/// Parsed metadata from an Android sparse image header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SparseInfo {
    pub blk_sz: u32,
    pub total_blks: u32,
    pub file_hdr_sz: u16,
    pub chunk_hdr_sz: u16,
    pub expanded_size: u64,
}

fn validate_header_fields(header: &[u8; 28]) -> std::result::Result<SparseInfo, &'static str> {
    let magic = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if magic != SPARSE_MAGIC {
        return Err("not a sparse image");
    }
    let hw = |off: usize| u16::from_le_bytes([header[off], header[off + 1]]);
    let file_hdr_sz = hw(8);
    let chunk_hdr_sz = hw(10);
    let blk_sz = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
    let total_blks = u32::from_le_bytes([header[16], header[17], header[18], header[19]]);
    if blk_sz == 0 || blk_sz > (1 << 26) {
        return Err("insane sparse block size");
    }
    if file_hdr_sz < 28 || chunk_hdr_sz < 12 {
        return Err("invalid sparse header sizes");
    }
    let expanded_size = (total_blks as u64)
        .checked_mul(blk_sz as u64)
        .ok_or("sparse expanded size overflow")?;
    Ok(SparseInfo {
        blk_sz,
        total_blks,
        file_hdr_sz,
        chunk_hdr_sz,
        expanded_size,
    })
}

/// Parse the first 28 bytes of a sparse image header. Returns `None` when the
/// prefix is too short, not a sparse image, or has invalid header fields.
pub fn parse_header(prefix: &[u8]) -> Option<SparseInfo> {
    if prefix.len() < 28 {
        return None;
    }
    let mut header = [0u8; 28];
    header.copy_from_slice(&prefix[..28]);
    validate_header_fields(&header).ok()
}

const SPARSE_HDR_BUF: usize = 64 * 1024;

fn read_exact_io<R: Read>(src: &mut R, buf: &mut [u8], what: &str) -> io::Result<()> {
    src.read_exact(buf).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            io::Error::new(io::ErrorKind::InvalidData, format!("sparse {what} truncated"))
        } else {
            e
        }
    })
}

#[derive(Debug, Clone, Copy)]
enum SparseState {
    NextChunk,
    Raw {
        remaining: u64,
        payload_pad: u64,
    },
    Fill {
        pattern: [u8; 4],
        phase: usize,
        remaining: u64,
        payload_pad: u64,
    },
    Zeros {
        remaining: u64,
        payload_pad: u64,
    },
    Discard {
        remaining: u64,
    },
    Done,
}

/// Streaming Android sparse image reader: exposes exactly the logical
/// expanded image bytes through [`Read`], validating every header/chunk bound
/// as it goes. It never buffers the expanded image or allocates based on
/// untrusted sizes.
pub struct SparseReader<R: Read> {
    src: R,
    info: SparseInfo,
    chunks_remaining: u32,
    produced: u64,
    state: SparseState,
}

impl<R: Read> SparseReader<R> {
    pub fn new(mut src: R) -> Result<(Self, SparseInfo)> {
        let mut header = [0u8; 28];
        read_exact_sparse(&mut src, &mut header, "header")?;
        let info = validate_header_fields(&header)
            .map_err(|m| BridgeError::InvalidArgument(m.into()))?;
        let total_chunks = u32::from_le_bytes([header[20], header[21], header[22], header[23]]);
        if (info.file_hdr_sz as usize) > header.len() {
            skip_exact(
                &mut src,
                (info.file_hdr_sz as usize - header.len()) as u64,
                "header",
            )?;
        }
        Ok((
            Self {
                src,
                info,
                chunks_remaining: total_chunks,
                produced: 0,
                state: SparseState::NextChunk,
            },
            info,
        ))
    }

    fn finish_output(&mut self, payload_pad: u64) {
        if payload_pad > 0 {
            self.state = SparseState::Discard {
                remaining: payload_pad,
            };
        } else {
            self.state = SparseState::NextChunk;
        }
    }

    fn add_produced(&mut self, out_len: u64) -> io::Result<()> {
        let next = self
            .produced
            .checked_add(out_len)
            .filter(|&total| total <= self.info.expanded_size)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "sparse expanded size mismatch: chunks exceed header size {}",
                        self.info.expanded_size
                    ),
                )
            })?;
        self.produced = next;
        Ok(())
    }

    fn load_next_chunk(&mut self) -> io::Result<()> {
        if self.chunks_remaining == 0 {
            if self.produced != self.info.expanded_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "sparse expanded size mismatch: chunks produce {} bytes, header declares {}",
                        self.produced, self.info.expanded_size
                    ),
                ));
            }
            self.state = SparseState::Done;
            return Ok(());
        }
        let chunk_hdr_sz = self.info.chunk_hdr_sz as usize;
        let mut chunk_hdr = [0u8; SPARSE_HDR_BUF];
        read_exact_io(&mut self.src, &mut chunk_hdr[..chunk_hdr_sz], "chunk")?;
        self.chunks_remaining -= 1;
        let ctype = u16::from_le_bytes([chunk_hdr[0], chunk_hdr[1]]);
        let chunk_sz =
            u32::from_le_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]) as u64;
        let total_sz =
            u32::from_le_bytes([chunk_hdr[8], chunk_hdr[9], chunk_hdr[10], chunk_hdr[11]]) as u64;
        if total_sz < chunk_hdr_sz as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "sparse chunk overrun",
            ));
        }
        let payload_len = total_sz - chunk_hdr_sz as u64;
        let out_len = chunk_sz.checked_mul(self.info.blk_sz as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "sparse chunk size overflow")
        })?;
        match ctype {
            CT_RAW => {
                if payload_len < out_len {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "sparse RAW overrun",
                    ));
                }
                self.add_produced(out_len)?;
                self.state = SparseState::Raw {
                    remaining: out_len,
                    payload_pad: payload_len - out_len,
                };
            }
            CT_FILL => {
                if payload_len < 4 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "sparse FILL overrun",
                    ));
                }
                let mut fill = [0u8; 4];
                read_exact_io(&mut self.src, &mut fill, "FILL")?;
                self.add_produced(out_len)?;
                self.state = SparseState::Fill {
                    pattern: fill,
                    phase: 0,
                    remaining: out_len,
                    payload_pad: payload_len - 4,
                };
            }
            CT_DONT_CARE => {
                self.add_produced(out_len)?;
                self.state = SparseState::Zeros {
                    remaining: out_len,
                    payload_pad: payload_len,
                };
            }
            CT_CRC32 => {
                self.state = SparseState::Discard {
                    remaining: payload_len,
                };
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unknown sparse chunk type 0x{other:04x}"),
                ));
            }
        }
        Ok(())
    }
}

impl<R: Read> Read for SparseReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            match self.state {
                SparseState::Done => return Ok(0),
                SparseState::NextChunk => {
                    self.load_next_chunk()?;
                }
                SparseState::Raw {
                    mut remaining,
                    payload_pad,
                } => {
                    if remaining == 0 {
                        self.finish_output(payload_pad);
                        continue;
                    }
                    let want = remaining.min(buf.len() as u64) as usize;
                    let n = match self.src.read(&mut buf[..want]) {
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    };
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "sparse RAW truncated",
                        ));
                    }
                    remaining -= n as u64;
                    if remaining == 0 {
                        self.finish_output(payload_pad);
                    } else {
                        self.state = SparseState::Raw {
                            remaining,
                            payload_pad,
                        };
                    }
                    return Ok(n);
                }
                SparseState::Fill {
                    pattern,
                    mut phase,
                    mut remaining,
                    payload_pad,
                } => {
                    if remaining == 0 {
                        self.finish_output(payload_pad);
                        continue;
                    }
                    let n = remaining.min(buf.len() as u64) as usize;
                    for (i, b) in buf[..n].iter_mut().enumerate() {
                        *b = pattern[(phase + i) % 4];
                    }
                    phase = (phase + n) % 4;
                    remaining -= n as u64;
                    if remaining == 0 {
                        self.finish_output(payload_pad);
                    } else {
                        self.state = SparseState::Fill {
                            pattern,
                            phase,
                            remaining,
                            payload_pad,
                        };
                    }
                    return Ok(n);
                }
                SparseState::Zeros {
                    mut remaining,
                    payload_pad,
                } => {
                    if remaining == 0 {
                        self.finish_output(payload_pad);
                        continue;
                    }
                    let n = remaining.min(buf.len() as u64) as usize;
                    buf[..n].fill(0);
                    remaining -= n as u64;
                    if remaining == 0 {
                        self.finish_output(payload_pad);
                    } else {
                        self.state = SparseState::Zeros {
                            remaining,
                            payload_pad,
                        };
                    }
                    return Ok(n);
                }
                SparseState::Discard { mut remaining } => {
                    if remaining == 0 {
                        self.state = SparseState::NextChunk;
                        continue;
                    }
                    let want = remaining.min(SPARSE_HDR_BUF as u64) as usize;
                    let mut scratch = [0u8; SPARSE_HDR_BUF];
                    read_exact_io(&mut self.src, &mut scratch[..want], "chunk payload")?;
                    remaining -= want as u64;
                    if remaining == 0 {
                        self.state = SparseState::NextChunk;
                    } else {
                        self.state = SparseState::Discard { remaining };
                    }
                }
            }
        }
    }
}

/// Validate a complete sparse stream without materialising the expanded
/// output: consumes every chunk payload and verifies the chunks' logical
/// output matches the header's `total_blks * blk_sz`.
pub fn validate_reader<R: Read>(mut src: R) -> Result<SparseInfo> {
    let mut header = [0u8; 28];
    read_exact_sparse(&mut src, &mut header, "header")?;
    let info = validate_header_fields(&header)
        .map_err(|m| BridgeError::InvalidArgument(m.into()))?;
    let total_chunks = u32::from_le_bytes([header[20], header[21], header[22], header[23]]);
    if (info.file_hdr_sz as usize) > header.len() {
        skip_exact(
            &mut src,
            (info.file_hdr_sz as usize - header.len()) as u64,
            "header",
        )?;
    }
    let mut chunk_hdr = [0u8; SPARSE_HDR_BUF];
    let mut logical_total: u64 = 0;
    for _ in 0..total_chunks {
        read_exact_sparse(&mut src, &mut chunk_hdr[..info.chunk_hdr_sz as usize], "chunk")?;
        let ctype = u16::from_le_bytes([chunk_hdr[0], chunk_hdr[1]]);
        let chunk_sz =
            u32::from_le_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]) as u64;
        let total_sz =
            u32::from_le_bytes([chunk_hdr[8], chunk_hdr[9], chunk_hdr[10], chunk_hdr[11]]) as u64;
        if total_sz < info.chunk_hdr_sz as u64 {
            return Err(BridgeError::InvalidArgument("sparse chunk overrun".into()));
        }
        let payload_len = total_sz - info.chunk_hdr_sz as u64;
        let out_len = chunk_sz
            .checked_mul(info.blk_sz as u64)
            .ok_or_else(|| BridgeError::InvalidArgument("sparse chunk size overflow".into()))?;
        match ctype {
            CT_RAW => {
                if payload_len < out_len {
                    return Err(BridgeError::InvalidArgument("sparse RAW overrun".into()));
                }
                logical_total = logical_total
                    .checked_add(out_len)
                    .ok_or_else(|| BridgeError::InvalidArgument("sparse expanded size overflow".into()))?;
                skip_exact(&mut src, payload_len, "RAW")?;
            }
            CT_FILL => {
                if payload_len < 4 {
                    return Err(BridgeError::InvalidArgument("sparse FILL overrun".into()));
                }
                let mut fill = [0u8; 4];
                read_exact_sparse(&mut src, &mut fill, "FILL")?;
                logical_total = logical_total
                    .checked_add(out_len)
                    .ok_or_else(|| BridgeError::InvalidArgument("sparse expanded size overflow".into()))?;
                skip_exact(&mut src, payload_len - 4, "FILL")?;
            }
            CT_DONT_CARE => {
                logical_total = logical_total
                    .checked_add(out_len)
                    .ok_or_else(|| BridgeError::InvalidArgument("sparse expanded size overflow".into()))?;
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
    if logical_total != info.expanded_size {
        return Err(BridgeError::InvalidArgument(format!(
            "sparse expanded size mismatch: chunks produce {logical_total} bytes, header declares {}",
            info.expanded_size
        )));
    }
    Ok(info)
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

    fn build_sparse(
        blk_sz: u32,
        total_blks: u32,
        file_hdr_sz: u16,
        chunks: &[(u16, u32, Vec<u8>, Option<u32>)],
    ) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&SPARSE_MAGIC.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&file_hdr_sz.to_le_bytes());
        d.extend_from_slice(&12u16.to_le_bytes());
        d.extend_from_slice(&blk_sz.to_le_bytes());
        d.extend_from_slice(&total_blks.to_le_bytes());
        d.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
        if file_hdr_sz > 28 {
            d.extend_from_slice(&vec![0xEEu8; file_hdr_sz as usize - 28]);
        }
        for (ctype, blocks, payload, total_override) in chunks {
            d.extend_from_slice(&ctype.to_le_bytes());
            d.extend_from_slice(&0u16.to_le_bytes());
            d.extend_from_slice(&blocks.to_le_bytes());
            let total_sz = total_override.unwrap_or(12 + payload.len() as u32);
            d.extend_from_slice(&total_sz.to_le_bytes());
            d.extend_from_slice(payload);
        }
        d
    }

    fn mixed_sparse_fixture() -> Vec<u8> {
        let mut last = vec![0u8; 1024];
        for (i, b) in last.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let mut fill = Vec::new();
        fill.extend_from_slice(&0xA5A5_5A5Au32.to_le_bytes());
        build_sparse(
            512,
            5,
            28,
            &[
                (CT_RAW, 1, vec![b'H'; 512], None),
                (CT_FILL, 1, fill, None),
                (CT_DONT_CARE, 1, Vec::new(), None),
                (CT_CRC32, 0, vec![0u8; 4], None),
                (CT_RAW, 2, last, None),
            ],
        )
    }

    fn mixed_sparse_expected() -> Vec<u8> {
        let mut expected = Vec::new();
        expected.extend_from_slice(&vec![b'H'; 512]);
        let fill = 0xA5A5_5A5Au32.to_le_bytes();
        for i in 0..512 {
            expected.push(fill[i % 4]);
        }
        expected.extend_from_slice(&vec![0u8; 512]);
        for i in 0..1024 {
            expected.push((i % 251) as u8);
        }
        expected
    }

    #[test]
    fn parse_header_validates_fields() {
        let fixture = mixed_sparse_fixture();
        let info = parse_header(&fixture).unwrap();
        assert_eq!(info.blk_sz, 512);
        assert_eq!(info.total_blks, 5);
        assert_eq!(info.file_hdr_sz, 28);
        assert_eq!(info.chunk_hdr_sz, 12);
        assert_eq!(info.expanded_size, 5 * 512);
        assert!(parse_header(&fixture[..27]).is_none());
        assert!(parse_header(b"not sparse at all, definitely not 28 bytes").is_none());

        // Zero blk_sz is rejected.
        let mut bad = fixture.clone();
        bad[12..16].copy_from_slice(&0u32.to_le_bytes());
        assert!(parse_header(&bad).is_none());
        // Insane blk_sz is rejected.
        bad[12..16].copy_from_slice(&((1u32 << 26) + 1).to_le_bytes());
        assert!(parse_header(&bad).is_none());
        // Bad header sizes are rejected.
        let mut bad = fixture.clone();
        bad[8..10].copy_from_slice(&20u16.to_le_bytes());
        assert!(parse_header(&bad).is_none());
        let mut bad = fixture.clone();
        bad[10..12].copy_from_slice(&8u16.to_le_bytes());
        assert!(parse_header(&bad).is_none());
    }

    #[test]
    fn sparse_reader_matches_expand_and_small_buffers() {
        let fixture = mixed_sparse_fixture();
        let expected = mixed_sparse_expected();
        assert_eq!(expand(&fixture).unwrap(), expected);
        assert_eq!(expand(&mixed_sparse_fixture()).unwrap(), expected);

        let (mut reader, info) = SparseReader::new(fixture.as_slice()).unwrap();
        assert_eq!(info.expanded_size, expected.len() as u64);
        let mut out = Vec::new();
        // Odd-sized read buffer forces every chunk boundary and FILL pattern
        // phase to be resumed mid-buffer.
        let mut buf = [0u8; 7];
        loop {
            let n = reader.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, expected);

        // Extra file-header bytes are skipped on the streaming path too.
        let with_extra = build_sparse(
            512,
            1,
            32,
            &[(CT_RAW, 1, vec![b'X'; 512], None)],
        );
        assert!(parse_header(&with_extra).is_some());
        let (mut reader, info) = SparseReader::new(with_extra.as_slice()).unwrap();
        assert_eq!(info.file_hdr_sz, 32);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, vec![b'X'; 512]);
    }

    #[test]
    fn validate_reader_accepts_valid_and_rejects_bad_streams() {
        let fixture = mixed_sparse_fixture();
        let info = validate_reader(fixture.as_slice()).unwrap();
        assert_eq!(info, parse_header(&fixture).unwrap());

        // Truncated RAW payload.
        let truncated = &fixture[..fixture.len() - 10];
        assert!(validate_reader(truncated).is_err());
        let (mut reader, _) = SparseReader::new(fixture.as_slice()).unwrap();
        let mut buf = [0u8; 4096];
        let mut saw_err = false;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(e) => {
                    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
                    saw_err = true;
                    break;
                }
            }
        }
        assert!(!saw_err, "unexpected error on valid stream");
        let (mut reader, _) = SparseReader::new(truncated).unwrap();
        let mut out = Vec::new();
        assert!(reader.read_to_end(&mut out).is_err());

        // Truncated header.
        assert!(SparseReader::new(&fixture[..10]).is_err());
        assert!(validate_reader(&fixture[..20]).is_err());

        // Unknown chunk type.
        let unknown = build_sparse(512, 1, 28, &[(0xCAFE, 1, vec![0u8; 512], None)]);
        let (mut reader, _) = SparseReader::new(unknown.as_slice()).unwrap();
        let mut out = Vec::new();
        let err = reader.read_to_end(&mut out).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(validate_reader(unknown.as_slice()).is_err());

        // RAW chunk payload shorter than its declared output.
        let overrun = build_sparse(512, 1, 28, &[(CT_RAW, 1, vec![0u8; 100], None)]);
        let (mut reader, _) = SparseReader::new(overrun.as_slice()).unwrap();
        assert!(reader.read_to_end(&mut Vec::new()).is_err());
        assert!(validate_reader(overrun.as_slice()).is_err());

        // total_sz smaller than the chunk header.
        let tiny_total = build_sparse(512, 0, 28, &[(CT_CRC32, 0, Vec::new(), Some(4))]);
        let (mut reader, _) = SparseReader::new(tiny_total.as_slice()).unwrap();
        assert!(reader.read_to_end(&mut Vec::new()).is_err());
        assert!(validate_reader(tiny_total.as_slice()).is_err());

        // Chunks produce fewer logical bytes than total_blks * blk_sz.
        let mismatch = build_sparse(512, 3, 28, &[(CT_RAW, 1, vec![0u8; 512], None)]);
        assert!(validate_reader(mismatch.as_slice()).is_err());
        let (mut reader, _) = SparseReader::new(mismatch.as_slice()).unwrap();
        assert!(reader.read_to_end(&mut Vec::new()).is_err());
    }
}
