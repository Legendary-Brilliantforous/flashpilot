# 01 — Odin/LOKE protocol

Reference mapping: **Heimdall + Llucs odin4** (with Thor wire-format notes where
they clarify a field). FlashPilot implementation: `src/sam_download.rs`.

## What the protocol looks like

- USB CDC-Data interface (`0x0A`), bulk IN/OUT.
- Handshake: host sends `ODIN` (4 bytes), device replies `LOKE`.
- Command frame: 1024-byte request box. `id` at offset 0 (region/command),
  `data` at offset 4 (subcommand), `intData[9]` at offset 8, `charData[128]` at
  offset 44, `md5[32]` at offset 172, padding to 1024. Response: 8-byte
  `id`/`ack` box.
- Regions: `0x64` session, `0x65` PIT, `0x66` transfer, `0x67` close,
  `0x69` device info, `0x6a` dynamic partition/DDP.
- Version negotiation: `0x64/0x00` with requested max `0x7FFFFFFF`; the reply
  encodes protocol version in the upper 16 bits and bit `0x8000` as compressed
  transfer support. Legacy v0/v1 uses 128 KiB packets and 240 packets/sequence;
  v2+ negotiates 1 MiB via `0x64/0x05` and uses 30 packets/sequence.
- Transfer: `SetTotalBytes` (`0x64/0x02`), `RequestFileFlash` (`0x66/0x00`),
  `RequestSequence` (`0x66/0x02`), raw chunks with per-chunk index ACK, then
  `EndSequence` (`0x66/0x03`) with size, PIT types/identifier, last flag,
  EFS-clear and bootloader-update flags.

## Reference implementations

### Heimdall (`heimdall/source/BridgeManager.cpp`, packet headers)

Strengths:

- Clean packet-per-command structure (`BeginSessionPacket`,
  `FilePartSizePacket`, `TotalBytesPacket`, `EndPhoneFileTransferPacket`,
  `EndModemFileTransferPacket`, `PitFilePacket`, etc.).
- Correctly separates phone (AP) and modem (CP) end-sequence payload layouts.
- Uses `kEmptyTransferBeforeAndAfter` for end-sequence semantics and drains
  the response.
- Receives sequence effective byte count from actual file length (not padded).

Weaknesses:

- Older protocol surface: no compressed transfer, no DDP, limited retry logic.
- Error reporting is terse; recovery depends on the caller/CLI.

### Llucs odin4 (`src/usb/odin_protocol.cpp`, `docs/THOR_PROTOCOL.md`)

Strengths:

- Documents the full Thor-style command surface and version-dependent packet
  sizes/timeouts.
- Supports compressed transfer commands `0x66/0x05`-`0x66/0x07` and LZ4 stream
  handling.
- Parses version/compressed bit from `0x64/0x00`; negotiates 1 MiB on v2+.
- Supports PIT dump/send, reboot-to-Odin, reset flash count, and device type
  query.

Weaknesses / discrepancies found:

- `odin_end_sequence_flash` passes `is_last` on the last sequence of *each
  partition*; FlashPilot's live-device fix uses `is_last` only on the final
  partition of a session. This is firmware-dependent wire semantics, not a
  simple "who is right" answer.
- Llucs source pads compressed transfers, and its uncompressed path reports
  exact `real_size`; FlashPilot pads final large-partition sizes to 512 bytes,
  which Llucs explicitly warns can fail sparse-image writes on some
  bootloaders.
- PIT-send subcommand numbering in the inspected Llucs source (`0x65/0x00`,
  `0x65/0x01`, `0x65/0x02`) differs from Heimdall/Thor/Rodin/FlashPilot
  (`0x65/0x00`, `0x65/0x02`, `0x65/0x03`). Do not treat Llucs as normative for
  official Odin4 without live verification.
- `odin_fail_check` treats all progress codes `-2..-7` as success when
  `allow_progress` is true, including `-5` (Auth) and `-6` (Size) at
  end-sequence sites.

## FlashPilot implementation

`src/sam_download.rs`:

- Constants: `CTRL_SESSION=0x64`, `CTRL_PIT_FILE=0x65`,
  `CTRL_FILE_TRANSFER=0x66`, `CTRL_END_SESSION=0x67`; PIT requests
  `0/1/2/3`; `PACKET_SIZE=1024`, `RECV_PART_SIZE=512`.
- `control_frame`/`send_control`, `odin_command`, `begin_session_v2`,
  `set_total_bytes`, `request_file_flash`, `request_sequence_flash`,
  `send_file_part`, `end_sequence_flash`, `reset_flash_count`,
  `dump_pit`, `dump_device_info`, `request_device_type`.
- `begin_session_v2` negotiates `0x7FFFFFFF`, extracts version and compressed
  bit, supports `ODIN_LEGACY=1` override, negotiates 128 KiB or 1 MiB.
- Implements the 11 live-device fixes documented in the module header:
  blind EndSession rescue, USB port reset, driver detach before claim, 512-byte
  read buffers, trailer verification, grand total once, `up_param` last,
  session-final `is_last`, `boot_update` for bootloader partitions,
  EndSequence `-5` retry with backoff, explicit ZLP.
- `odin_fail_check` is stricter than Llucs: `-5` (Auth) and `-6` (Size) are
  always fatal; `ODIN_STRICT=1` makes progress codes fatal too.

### FlashPilot strengths

- Stronger error classification and `sam_errors.rs` explanations than the
  references.
- Honors `ODIN_LEGACY` for MTK/J3-class agents that reject modern framing.
- Explicit ZLP and 512-byte receive buffers avoid common overflow/desync bugs.
- Grand-total-once and `up_param`/`is_last`/`boot_update` fixes address real
  device failures that basic protocol implementations miss.

### FlashPilot weaknesses

- **No compressed transfer implementation**: the compressed bit is parsed and
  logged but never used; all images are decompressed host-side.
- **No `0x6a` DDP support**, no dynamic partition `super_used_size` check.
- **No native erase userdata (`0x64/0x07`), T-Flash (`0x64/0x08`), sales/region
  code (`0x64/0x09`), or reboot-to-Odin (`0x67/0x02`)** in this module.
- Large-partition final-size 512-byte padding can conflict with sparse-image
  bootloaders (Llucs comment).
- `send_file_part` treats an index mismatch as a resendable ACK read and
  re-reads without resending data; on a truly missing ACK this can consume
  later frames. This is safer than aborting immediately, but should be
  monitored against live traces.
- Full-compressed-transfer support, A/B slot awareness, and newer
  protocol-v5 features are not present.

## Engineering verdict

FlashPilot's protocol core is production-oriented for the classic uncompressed
path and includes real-device safeguards observed on specific Samsung devices;
this is not a broad all-model/all-firmware production certification. Llucs odin4 has a
wider protocol surface (compression, erase, region, reboot-to-Odin). The
highest-value parity work is compressed transfer + DDP support, while any
change to `is_last` or end-sequence size must be validated on the live devices
that produced the current fixes.
