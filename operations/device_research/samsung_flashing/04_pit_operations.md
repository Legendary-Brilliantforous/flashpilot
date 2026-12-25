# 04 — PIT operations

Reference mapping: **Heimdall + Thor + Rodin**. FlashPilot implementation:
`src/pit.rs` and PIT paths in `src/sam_download.rs` (`dump_pit`,
`odin_pit`, `odin_pit_mtk`, `odin_send_pit_opts`, `send_pit`,
`find_pit_entry`, `validate_input_pit`).

## PIT format consensus

All four implementations agree on the core on-disk format:

- Header: **28 bytes**.
  - `0x00` magic `0x12349876` (u32 LE)
  - `0x04` entry count (u32 LE)
  - `0x08..0x10` 8-byte model/unknown field (`com_tar2` in Llucs docs)
  - `0x10..0x18` 8-byte project field (`cpu_bl_id`)
  - `0x18..0x1A` 16-bit `lu_count` (Llucs/Thor layout), `0x1A..0x1C` reserved
- Entries: **132 bytes each** from offset 28.
  - u32 fields at +0 binary type, +4 device type, +8 identifier, +12
    attributes, +16 update attributes, +20 block size/offset, +24 block count,
    +28 file offset, +32 file size.
  - ASCII fields: partition name at +36 (32 B), flash filename at +68 (32 B),
    delta/FOTA filename at +100 (32 B).
- Partition size in bytes = `block_count * block_size` where block size is
  normally 512 for eMMC; samloader-rs knows UFS 4096.

## Reference implementations

### Heimdall (`libpit/source/libpit.h`, `libpit.cpp`, `BridgeManager.cpp`)

- `PitData::Unpack` / `Pack`, `GetPaddedSize` (4096-byte multiple for PIT
  upload), `Matches`, `FindEntry` (name/identifier), validation helpers.
- PIT send sequence: `PitFilePacket(kRequestFlash)` (`0x65/0x00`), then
  `FlashPartPitFilePacket(size)` (`0x65/0x02`), raw padded buffer, 8-byte
  response, then `EndPitFileTransferPacket` (`0x65/0x03`).
- Dump: request size (`0x65/0x01`), `DumpPartPitFilePacket(index)` (`0x65/0x02`),
  then end-transfer (`0x65/0x03`); handles FlashPilot's RQT constants.
- Strength: mature PIT parse/model and standard command numbering.
- Weakness: no automatic backup/confirmation/verify-around-write safety; PIT
  upload can brick if the user supplies the wrong table.

### Thor (`TheAirBlow.Thor.Library/PIT/PitData.cs`, `PitEntry.cs`,
`FieldMapper.cs`, `Protocols/Odin.cs`)

- Parses the 28-byte header and 132-byte entries with explicit field mappers.
- Distinguishes old/new PIT variants by inspecting consecutive `BlockSize`
  values (new PITs store block sizes per entry; old layouts use offset-like
  values), which is useful for legacy compatibility.
- `FlashPIT` command sequence matches Heimdall/FlashPilot
  (`0x65/0x00`, `0x65/0x02`, data, `0x65/0x03`).
- Dump drains the ZLP before EndPIT (`_handler.ReadZLP()`), a subtle detail
  that avoids desync on some devices.

Strength: best field-level documentation and legacy layout heuristic.
Weakness: C# implementation is reference-quality but not packaged as a
reusable, validated library.

### Rodin (`src/pit.rs`)

- Parses 28-byte header and 132-byte entries.
- `flash_pit` sends `0x65/0x00`, `0x65/0x02` (size), raw data, `0x65/0x03`,
  matching Heimdall/Thor/FlashPilot.
- Supports lookup by partition name or filename.

Weaknesses:

- Partition-name comparison has a known case bug; filenames are compared
  without the normalization needed for real Samsung archives.
- No PIT health/overlap/duplicate validation or backup/verify gate.
- Less complete old/new layout handling.

## FlashPilot implementation

### Parser and validator (`src/pit.rs`)

- `PIT_MAGIC = 0x1234_9876`, `HEADER_SIZE = 28`, `ENTRY_SIZE = 132`,
  `SECTOR_SIZE = 512`, `MAX_SANE_ENTRIES = 512`.
- `PitHeader` parses unknown at 8, project at 16, and a `u32` at 24 as
  `reserved`; `model` is `unknown + project`.
- `parse_pit` validates magic, iterates declared entries, filters non-flashable
  names.
- `normalize_part_name` lowercases and repeatedly strips `.img`, `.bin`,
  `.mbn`, `.elf`, `.lz4`, `.zst`, `.zstd`, `.ext4`, `.raw`.
- `find_in` matches normalized partition name first, then normalized flash
  filename.
- `validate_pit` checks magic, zero/insane count, truncation, clean printable
  names, duplicate partition names, duplicate identifiers, zero-size flashable
  entries, and overlapping ranges (`significant_overlaps` vs normal meta
  containment); returns `fail`/`warn`/`info` findings and verdict.
- Python PIT commands (`pit-parse`, `pit-health`, `pit-find`,
  `pit-overlaps`, `pit-model`) delegate raw-byte logic to this Rust module.

### Protocol paths (`src/sam_download.rs`)

- `dump_pit`: requests size (`0x65/0x01`), streams 500-byte blocks via
  `0x65/0x02`, requests end (`0x65/0x03`) and reads the queued response so the
  next operation is not poisoned. Has a streaming fallback when the size is
  implausible/zero.
- `odin_pit_mtk`: MTK download agents answer `ODIN` with raw PIT bytes instead
  of `LOKE`; streams until magic/count-derived length or idle.
- `send_pit`: pads to a **4096-byte multiple**, sends `0x65/0x00`,
  `0x65/0x02` with padded length, raw data, reads 8-byte ACK, sends
  `0x65/0x03`.
- `odin_send_pit_opts` safety chain:
  1. Refuses real write without `--i-understand` (before USB).
  2. Rejects empty/oversized/invalid input PIT; `fail` findings abort.
  3. Opens session, dumps current PIT.
  4. Saves the current PIT to `$HOME/.cache/flashpilot/pit-backups/` under a
     unique timestamped name before writing (unless `--no-backup` with
     acknowledgement).
  5. `--dry-run` stops after validating/dumping/saving.
  6. Writes, then re-dumps and prefix-compares against the input.

### FlashPilot strengths

- Strongest PIT write safety of every implementation reviewed: explicit
  confirmation, dry-run, undo backup, unique backup path kept out of GUI PIT
  cache, input health gate, padded send, read-back verification.
- `pit.rs` is shared between Rust write gating and Python tools, with rich
  health/overlap/duplicate checks and cross-implementation tests.
- Handles both Qualcomm/Exynos and MTK download-agent PIT paths.
- Reads/drains the queued PIT end response (fixes second-dump corruption).

### FlashPilot weaknesses / defects found

1. **Header size vs trim mismatch.** `dump_pit` and `odin_pit_mtk` compute
   needed length as `32 + count * 132`; the real header is 28 bytes. MTK
   truncation can keep 4 trailing bytes, and the header model treats
   `lu_count`/reserved as one `u32` instead of the documented 16-bit
   `lu_count` + reserved.
2. **Lookup inconsistency.** `pit::find_in` is normalized/case-insensitive;
   `sam_download::find_pit_entry` compares raw `pname == name` or
   `fname == name` case-sensitively. Real PITs include uppercase names such as
   `BOOTLOADER`, `MODEMST1`, `TZSW`, while archive mapping lowercases and
   strips suffixes. Old/uppercase PITs can therefore fail to map or map the
   wrong entry.
3. **No PIT validation in `odin_flash_tar` before flashing.** The device PIT is
   parsed only for its model string and used for lookups; `validate_pit` is
   called for PIT writes but not for the device table used during firmware
   flashing. A corrupt/foreign overlapping PIT is not blocked there.
4. **No partition capacity check** (same root cause as area 08): PIT
   `block_size`/`block_count` are read and discarded in
   `flash_one_partition_ext`, so an oversized image is only caught by the
   bootloader (or not at all).
5. **PIT-send subcommand discrepancy with Llucs.** FlashPilot/Heimdall/Thor/
   Rodin use `0x65/0x02` start and `0x65/0x03` complete; the inspected Llucs
   source uses `0x65/0x01` start and `0x65/0x02` complete. FlashPilot's choice
   matches three independent references and its live devices, but this is
   another reason not to equate Llucs behavior with official Odin4.

## Engineering verdict

FlashPilot's PIT safety process is clearly the strongest. Before relying on it
as a general-purpose flasher, fix the parser/trimming mismatch and route all
partition matching through `pit.rs` (or an equivalent shared normalizer), and
call `validate_pit` on the device PIT during archive flashes. Preserve the
current backup/confirmation/verify gates exactly; they are a model for the
other tools.
