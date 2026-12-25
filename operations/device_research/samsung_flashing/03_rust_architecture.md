# 03 — Rust architecture

Reference mapping: **Rodin + Ragnaroek**. FlashPilot implementation:
`src/sam_download.rs`, `src/fwtar.rs`, `src/pit.rs`, `src/sam_errors.rs`,
`src/sam_setup.rs`, with flows in `src/flows.rs` and CLI dispatch in
`src/main.rs`.

## FlashPilot structure

- `sam_download.rs` is a self-contained ~2,400-line module containing:
  - protocol constants and `OdinError`;
  - libusb `Device` open/claim/read/write and protocol commands;
  - PIT dump/send and PIT-entry lookup;
  - raw partition flash, multi-partition flash, TAR archive flash;
  - an interactive JSON-lines "agent" mode (`odin_agent`);
  - PIT repartition safety gate and backup/verify logic;
  - unit tests and fake PIT builders.
- `fwtar.rs` handles MD5 trailer, TAR extraction, LZ4/zstd decompression,
  Android sparse expansion, parallel member preparation.
- `pit.rs` is the single parser/validator/health/overlap/model/find engine for
  PIT bytes; Python delegates raw-bytes decisions to it through CLI commands.
- `sam_errors.rs` maps raw errors to human explanations and hints.
- `sam_setup.rs` checks udev rules/group membership.
- `flows.rs` and `main.rs` remain the orchestration/CLI layer; the engine is
  called synchronously from flow handlers.

### Strengths

- Single source of truth for PIT byte parsing (`pit.rs`) and one engine module
  for Odin protocol behavior; no hidden Python flash logic.
- Strong user-facing diagnostics (`sam_errors.rs`) and environment overrides
  (`ODIN_LEGACY`, `ODIN_STRICT`, `ODIN_BOOT_UPDATE`, `ODIN_EFS_CLEAR`) for
  field debugging.
- Agent mode keeps one Loke session alive across multiple CLI calls, which is
  essential for one-session-per-plug firmware.
- Unit tests cover PIT entry lookup, payload framing, and some safety gates.
- Everything is synchronous blocking Rust, which is simple to reason about for
  USB transfers and has no async runtime/state-machine race surface.

### Weaknesses

- `sam_download.rs` mixes USB transport, wire protocol, PIT lookup, archive
  staging/orchestration, safety policy, and CLI agent loop. That makes it hard
  to unit-test protocol logic against a mock device (samloader-rs does exactly
  this with a mock USB backend).
- Error/response checking is inconsistent between `send_control` paths and
  `odin_command` paths (e.g., some control commands do not validate expected
  IDs, some PIT transfers use manual reads).
- Global env-var switches and stderr progress lines are the only diagnostics;
  no structured event or bench trace integration.
- Platform-specific assumptions (libusb, `/tmp` staging, `$HOME/.cache`) are
  spread through the engine; no transport trait.
- `fwtar.rs` always stages to temp disk; large AP archives require multiple
  gigabytes free.
- Python bridge and Rust CLI duplicate some target/device selection logic.

## Reference architectures

### Rodin (`src/usb.rs`, `ioctl.rs`, `odin.rs`, `pit.rs`, `main.rs`)

- Clean separation: USBFS transport (`usb.rs`), raw ioctl wrappers
  (`ioctl.rs`), protocol/session (`odin.rs`), PIT model (`pit.rs`), CLI
  (`main.rs`), progress (`progress.rs`).
- Own transport implementation avoids libusb but is Linux-only; code contains
  many `unwrap`/`expect` and ad hoc error strings.
- Multi-command session and pre-handshake commands are handled in the protocol
  layer, not the CLI.

Takeaway: separation is better; implementation robustness/error typing is
weaker than FlashPilot.

### Ragnaroek (`ragnaroek/src/comms`, `download_protocol`, `upload_protocol`,
`pit/src`, `odintar/src`)

- Workspace crates split protocol, PIT, odintar metadata, CLI, GUI, and upload.
- `comms` abstracts USB (`usb.rs`) and NetOdin TCP (`net_connect.rs`), so the
  protocol is transport-agnostic. USB chooses the first viable Samsung device
  and picks endpoints from descriptors.
- Protocol types split `cmd.rs`, `cmd_packet.rs`, `cmd_reply.rs`,
  `begin_session.rs`, `download_pit.rs`, `flash_pit.rs`, `flash/*`,
  `end_session.rs`, `magic_handshake.rs`; upload mode has its own module.
- Error types are enumerated (`OdinError`/`UploadProtocolError`/`OdinTarError`).

Takeaway: best Rust layering of the references for transport abstraction and
workspace packaging, but the implementation has known correctness shortcuts
(first-device selection, fixed 3-PID whitelist, panic/unwrap paths, suspected
PIT endianness/field bugs, `recv_exact` loop gaps, limited recovery).

### samloader-rs (bonus architecture comparison)

- `odin/src` splits `protocol.rs` (wire types/commands with binrw), `session.rs`
  (connection/session), `flash.rs` (prepare/plan/execute), `firmware/*`
  (TAR/LZ4/package/image), `usb` (with a mock backend), `pit` crate.
- `prepare()` validates all inputs before any device is opened; `execute()`
  streams and flashes. Tests use a mock USB device and assert exact protocol
  events, which is the strongest testing model in the reference set.

Takeaway: the prepare/execute split and mock USB backend are the highest-value
borrowings for FlashPilot's architecture.

## Engineering verdict

FlashPilot's Rust code is pragmatic and field-tested, with better error text and
live-device fixes than Rodin/Ragnaroek. Its main architectural debt is the
monolithic `sam_download.rs` and lack of a mockable transport boundary. A
step-by-step refactor (not required for any single bug fix) should extract:
`usb_transport`, `odin_protocol`, `pit_model`, `firmware_plan`, while keeping
the existing CLI/flow contracts stable. Any refactor must preserve the current
safety gates, env overrides, agent protocol, and live-device ordering fixes.
