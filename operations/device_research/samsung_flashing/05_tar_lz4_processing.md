# 05 — TAR and LZ4 processing

Reference mapping: **Llucs odin4 + EnneaODIN**. FlashPilot implementation:
`src/fwtar.rs` (plus archive mapping in `src/sam_download.rs::odin_flash_tar`).

## What Samsung firmware archives contain

A typical `*.tar.md5` is a TAR with members such as:

- `sboot.bin.lz4`, `boot.img.lz4`, `dtbo.img.lz4`, `vbmeta.img.lz4`
- `super.img.lz4`, `system.img.ext4.lz4`, `vendor.img.lz4`
- `modem.bin.lz4`, `userdata.img.lz4`
- `meta-data/fota.zip`, `meta-data/super_used_size.txt`
- root-level `.pit` in some packages

Members may be Android sparse images inside LZ4 frames. Streaming support needs
to know member sizes (from TAR header and LZ4 frame header) and must not load
multi-GB AP images into RAM.

## Reference implementations

### Llucs odin4 (`src/firmware/firmware_package.cpp`,
`tar_md5_trailer.h`)

- Scans the tail for the MD5 trailer rather than assuming a fixed 66-byte
  suffix; handles block-aligned trailers and labels the payload boundary.
- Verifies the full TAR header including GNU long names, PAX headers, and
  base-256 sizes.
- Skips `meta-data/fota.zip` and root-level `.pit`; rejects duplicate PIT
  partition IDs; maps sanitized basenames to PIT entries.
- When the bootloader advertises compressed transfer, streams LZ4 blocks
  directly; otherwise decompresses to a temporary file and streams that.
- Sequence/file transfer has its own LZ4 framed stream handling.

Strengths: robust TAR parsing and trailer scanning; true compressed-transfer
path; avoids unnecessary full decompression when device supports it.

Weaknesses: temp-file fallback still uses disk for non-compressed devices;
C++ implementation has a larger dependency surface (CryptoPP/LZ4); PIT-send
numbering discrepancy noted in area 04/01.

### EnneaODIN (`OdinCore/Firmware/FirmwarePackage.cs`,
`TarArchiveReader.cs`, `Lz4FrameIndex.cs`, `ImageStreams.cs`)

- Opens a `.tar`/`.tar.md5` as a random-access package without extracting all
  members to disk; bounds parsing by payload length so a trailing MD5 line is
  not parsed as archive content.
- Detects common download mistake: a zip renamed to `.tar.md5` by checking TAR
  header magic.
- Computes/validates package digest, indexes TAR members, exposes each member
  as an image stream; LZ4 frame index allows seeking/streamed decompression
  and size calculation; supports metadata (`meta-data/super_used_size.txt`).
- `FlashPlanner` uses member lengths for size checks before streaming.

Strengths: best streaming/indexing model in the references; no multi-GB temp
staging; supports sparse/LZ4 size calculations; keeps planning and execution
separate.

Weaknesses: C#/vendored Heimdall stack; more complex code and some
Heimdall-derived constraints.

## FlashPilot implementation (`src/fwtar.rs`)

- `verify_md5_trailer(path)`: assumes exactly 66-byte trailer
  (`size - 66`), computes MD5 over body, reads last 66 bytes, compares first
  32 chars. Does not parse arbitrary footer line lengths or filename.
- `has_md5_trailer`: returns true only if filename extension is `.md5`.
- `strip_md5_trailer`: writes the body to
  `std::env::temp_dir()/<file-stem>.tar`, returns path + computed MD5.
- `extract_tar`: iterates TAR entries, skips directories, rejects absolute
  paths and `..` components (good path-traversal guard), writes every member
  under `out_dir`.
- `prepare_member`: decompresses `.lz4` via `lz4_flex::frame::FrameDecoder`,
  `.zst`/`.zstd` via `zstd::decode_all` (reads entire compressed file into
  memory for zstd), then detects Android sparse magic and expands to `.raw`.
- `prepare_archive`:
  - creates workdir;
  - if `.md5`, verifies and strips trailer;
  - extracts TAR;
  - spawns one scoped thread per member to decompress/sparse-expand in
    parallel, collecting results in spawn order, using `join().unwrap()`;
  - returns `(member_filename, prepared_path)` in TAR order.
- `odin_flash_tar` then normalizes member basenames with
  `pit::normalize_part_name`, maps to PIT entries, sorts `up_param` last and
  `userdata` near-last, computes total bytes and flashes.

### Strengths

- Complete pipeline exists natively: MD5 verify, trailer strip, TAR extract,
  LZ4/zstd decompress, sparse expand, parallel member prep.
- Path-traversal guard is a real security improvement over naive extraction.
- Parallel per-member preparation substantially reduces wall time for large
  AP archives on multi-core hosts.
- Supports zstd and sparse expansion, which the basic references may not.
- Archive staging happens before the device session/writes (though PIT mapping
  happens after opening the device).

### Weaknesses

1. **Whole archive on disk.** Extract + decompress + sparse-expand duplicates
   the firmware several times under `/tmp`; large AP packs can exhaust disk
   space or fail on small storage. EnneaODIN and Llucs (compressed path) avoid
   this.
2. **Fixed 66-byte trailer assumption.** Trailer variants with different
   newline/spacing/filename lengths fail despite valid MD5. The module header
   itself mentions real odin4 mis-parse of two-space/newline variants, but
   `verify_md5_trailer` still hard-codes 66 bytes.
3. **Extension-gated verification.** `has_md5_trailer` keys on `.md5`; a
   `.tar` with an appended digest is ignored, and a `.md5` archive with a
   malformed footer fails before a clearer diagnosis.
4. **Temp path collision/race.** `strip_md5_trailer` writes
   `temp_dir/<stem>.tar` without PID/random suffix; concurrent runs or stale
   files can collide. `odin_flash_tar` workdir uses PID, which is better, but
   the intermediate `.tar` is global.
5. **zstd loads entire compressed file into memory** (`fs::read`) before
   decoding, unsafe for large images.
6. **`join().unwrap()` in `prepare_archive`** converts a worker panic into a
   process panic instead of a structured error.
7. **No LZ4 passthrough.** Even when the bootloader advertises compressed
   transfer, FlashPilot always decompresses host-side.
8. **No streaming/member-index API.** All callers must stage files; no
   random-access image stream or preflight length calculation from LZ4 frame
   headers.
9. **Member names lose directory context.** `prepare_archive` returns only
   `file_name`; two members with the same basename in different directories
   collide in the staged result (and `extract_tar` writes to `out_dir/name`,
   preserving directories during extraction, but the returned name is
   basename). EnneaODIN retains member paths and skips any `meta-data` path.

## Engineering verdict

FlashPilot's archive pipeline is feature-complete for classic flashing but
architecturally behind Odin4/EnneaODIN. The highest-value improvement is a
read-only TAR/LZ4 index that validates and plans directly from the archive,
then streams members to the device (with LZ4 passthrough when supported).
Until then, at minimum fix the 66-byte trailer assumption, temp-file collision,
zstd memory blow-up, and member path/basename handling. Preserve the existing
path-traversal guard and parallel preparation where streaming is not possible.
