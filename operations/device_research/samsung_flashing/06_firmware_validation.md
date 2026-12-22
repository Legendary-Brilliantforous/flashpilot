# 06 — Firmware validation

Reference mapping: **Llucs odin4 + samloader-rs** (with EnneaODIN digest
planner noted). Historical snapshot: gaps below must be reconciled against the
current tree date; a gap name does not itself mean the mechanism is absent if
an addendum or source change has landed. Evidence remains implementation-level
until a named live-device trace proves it.

FlashPilot implementation: `src/fwtar.rs`,
`src/sam_download.rs::odin_flash_tar`, `src/pit.rs::validate_pit`,
`src/flows.rs::flow_odin_check_tar`.

## Reference implementations

### Llucs odin4 (`src/firmware/firmware_package.cpp`,
`tar_md5_trailer.h`)

Validation performed before transfer:

- Locates and verifies the trailing MD5 over the TAR payload (tail scan,
  block-aligned trailer handling).
- Full TAR header validation including GNU long names, PAX headers, base-256
  sizes.
- Skips `meta-data/fota.zip` and root `.pit` so they are not flashed as
  partitions.
- Rejects duplicate PIT partition IDs.
- Maps sanitized basenames to PIT entries.
- Refuses malformed archives rather than silently flashing partial content.

Weaknesses:

- Still assumes PIT/package mapping rules that differ across firmware
  generations; no partition-size/dynamic-super validation in the inspected
  code.
- Uses CryptoPP/LZ4 dependencies.

### EnneaODIN (`OdinCore/Firmware/ArchiveDigest.cs`,
`Flash/FlashPlanner.cs`)

- Verifies archive digest at open and turns a damaged digest into a hard
  planning error before any wire write; warns when a package has no digest.
- Rejects local PIT vs device PIT mismatch when not repartitioning.
- Requires a PIT when repartitioning.
- Rejects unresolved images (blocking) and checks image length against PIT
  partition size (unless skipped/T-Flash).
- Warns on read-only PIT targets and removes duplicate targets (last wins).

### samloader-rs (`odin/src/firmware/package.rs`, `firmware/tar.rs`,
`firmware/lz4.rs`, `firmware/lp.rs`, `flash.rs`, `pit/src/lib.rs`)

Validation performed:

- MD5 footer scanner reads the last 512 bytes, handles null separator/final
  line variants, enforces minimum size and payload boundary.
- TAR index validates headers/entries and sizes without device access.
- PIT crate validates PIT structure/size and fixed-size string fields.
- `prepare()` is device-independent: validates packages, options, skip
  targets, LZ4 headers, dynamic `super_used_size` from
  `meta-data/super_used_size.txt` or DDP header at offset `0x400`, and
  validates sales code (3 uppercase ASCII) before USB.
- On device, verifies PIT partition size (unless `skip_size_check`),
  checks `super` capacity via `0x6a/0` when supported, rewrites AVB vbmeta
  flags, and enforces a `30 MiB` max slice for LZ4 passthrough.
- Mock USB tests assert exact protocol events and validation failures.

Strengths: strongest and most testable validation pipeline; clean separation of
input validation from device execution.

Weaknesses: larger codebase/async complexity; strictness may reject unusual
vendor packages unless explicit skip options are used.

## FlashPilot validation path

What FlashPilot does well:

- `fwtar::prepare_archive` verifies the `.tar.md5` trailer via a real digest
  round-trip before extraction/flashing, and stages all members before the
  device session.
- `extract_tar` rejects absolute and `..` path traversal members (whole
  archive refused).
- `pit.rs::validate_pit` gives strong PIT health validation (magic, count,
  truncation, printable names, duplicate names/IDs, zero-size warning,
  overlaps).
- `validate_input_pit` blocks invalid PIT writes and `odin_send_pit_opts`
  requires confirmation, backs up current PIT, and verifies read-back.
- `odin_flash_tar` does a model preflight before writing: extracts `SM-...`
  or `AxxxF` token from the archive filename and compares its alphanumeric
  core against the PIT model string. It refuses on mismatch; skips check if
  either model is unknown.
- Archive member PIT mapping happens before `SetTotalBytes`/writes; unknown
  members are refused by default in the flow (`allow_unknown=false`).

Gaps found:

1. **Rigid MD5 trailer parser** (area 05): assumes exactly 66 bytes and `.md5`
   extension; does not validate the filename/newline portion or scan variable
   footer lengths the way Odin4/samloader-rs do.
2. **No device-PIT health gate during archive flash.** `odin_flash_tar` calls
   `pit::parse_header` for the model but never `validate_pit` on the dumped
   device PIT. A corrupt/foreign/overlapping table can proceed to mapping and
   writes. `validate_pit` is currently only enforced for PIT *write*.
3. **No partition-size check against PIT `block_size * block_count`.** The
   image can exceed the target partition; the bootloader may reject late with
   `-6 Size`, after earlier partitions were already written.
4. **No duplicate-target policy.** If two archive members map to the same
   partition (commonly `vbmeta` present in both AP and CSC), FlashPilot writes
   both in order instead of EnneaODIN's explicit last-wins dedup/warning.
   Wasted writes and subtle ordering risk.
5. **No metadata skip.** `meta-data/...` members are not explicitly skipped
   before mapping; they become `unknown` members and cause a whole-archive
   refusal unless `--allow-unknown`. EnneaODIN treats all `meta-data` paths as
   metadata, not partition images.
6. **PIT member handling.** A root `.pit` in the archive is not automatically
   treated as a PIT/upload candidate; it falls into unknown mapping unless
   explicitly allowed/handled.
7. **No repartition-vs-device PIT comparison.** FlashPilot never sends a local
   PIT during firmware flash (by design, matching its live-device finding), but
   it also does not compare a supplied/local PIT against the device PIT for
   mismatch warnings or verify `repack`/A/B layout. EnneaODIN aborts on mismatch
   unless repartitioning.
8. **No dynamic partition/super capacity validation** (`0x6a`, DDP
   `super_used_size`, or `super_used_size.txt`).
9. **Model-file check is filename-token based**, not PIT/member-based; unusual
   archive names skip it silently. It is a useful heuristic, not a substitute
   for PIT/size validation.
10. **`odin_check_tar` stages/extracts the archive** rather than doing
    read-only validation, so checking a huge archive has the same temp-disk
    cost as flashing.

## Engineering verdict

FlashPilot's validation is respectable for MD5 + PIT write safety + path
traversal + model heuristic, but weaker than Odin4/samloader-rs/EnneaODIN for
archive-level validation before flashing. A safe next step is a pure preflight
`validate_archive()` that: scans footer variants, validates TAR headers,
skips metadata, enforces PIT health, resolves every member (case/normalization
consistent), checks partition sizes, deduplicates targets with warnings, and
returns a blocking plan before USB is opened. Keep the existing MD5 round-trip
and traversal guard.
