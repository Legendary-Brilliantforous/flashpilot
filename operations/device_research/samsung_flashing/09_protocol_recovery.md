# 09 — Protocol recovery

Reference mapping: **official Odin4** (requested). Evidence status:
**unavailable / unverified**. Supporting source-capable references used where
official Odin4 evidence is missing: Llucs odin4, Rodin, Heimdall, and
FlashPilot's own live-device fix log.

## Important evidence limitation

**Canonical evidence limit:** this register is not live-hardware proof for all
Samsung devices or official Odin4 behavior. Distinguish wired recovery code,
mock/unit-tested framing, and fixes observed on named live devices.

Official Samsung Odin4 is closed-source and was not inspected in this
workspace. The bundled binary at `root/tools/odin4` reports
`odin4 version 5.0.4-40a0096` with a Llucs copyright; it is a Llucs build, not
Samsung's official Odin4. The cloned `Llucs/odin4` source is also an
open-source reimplementation of the Thor/Odin protocol.

Therefore:

- We **cannot** claim what official Odin4 does or does not do on recovery
  failures without a trace/binary/source from Samsung's official tool.
- Statements in FlashPilot's module header about "odin4 bugs" should be read as
  observations against the bundled/reference `odin4` workflow (Llucs binary and
  the code path being compared), not as proven behavior of Samsung's official
  Odin4 unless separately verified.
- This area should be revisited if an authorized official Odin4 binary and
  USB trace/capture are available for comparison.

## Source-capable recovery comparison (Llucs odin4 + others)

### Llucs odin4 (`src/usb/usb_device.cpp`, `odin_protocol.cpp`)

- `handshake()` calls `odin_handshake()` (send 4-byte `ODIN`, read 512 bytes,
  expect `LOKE` with two read attempts); on failure logs and calls
  `reset_and_reopen()` once, then retries handshake once.
- `reset_and_reopen()`: `libusb_reset_device`, releases interface, closes stale
  handle, re-enumerates the original path or a unique matching candidate with
  1-second waits.
- `reset_link()` is used after `EndSession` in `--check-only` mode so the next
  run can talk to the device without a reboot.
- USB layer retry policy: bulk retry up to 5 attempts with exponential backoff
  (100 ms up to 1500 ms), clears halt on `LIBUSB_ERROR_PIPE`, shrinks max chunk
  to `0x4000` on PIPE/timeout, detects ZLP capability and disables on failure,
  retries device scan.
- `odin_fail_check` treats progress codes `-7..-2` as success when
  `allow_progress` is set (including `-5`/`-6` at end-sequence sites).

Strengths: re-enumerates by path/candidate after reset; clears halt; graceful
ZLP detection; reset_link keeps device usable after non-flashing checks.

Weaknesses: only one reset/handshake retry; no blind EndSession rescue before
reset; permissive progress-code handling can mask auth/size failure; no
control-transfer handshake fallback.

### Rodin (`src/odin.rs`, `usb.rs`)

- `connected()` recovery ladder: three `ODIN`/`LOKE` tries with sleeps;
  control-transfer handshake fallback; clear-halt on endpoints `0x01`/`0x81`
  with 300 ms settle; direct blind `EndSession` + `RebootToOdin` with 60 s
  re-enumeration polling; pre-handshake `RESET`.
- Pre-handshake commands (`RESET`, `DVIF`, etc.) and multi-command sessions.
- `Drop`/session cleanup resets USB.

Strengths: broadest set of recovery fallbacks; handles stalled endpoints and
control-only bootloaders; leaves device in known mode.

Weaknesses: broad attempts can obscure root cause; unwrap-heavy; recovery is
Linux USBFS-specific; reset may change device address and CLI has limited
re-discovery.

### Heimdall (`BridgeManager.cpp`)

- Bulk transfer retries a few times with fixed 250 ms delay; basic handshake
  retry; no rich reset/reopen ladder or kernel-driver eviction choreography.

Strengths: simple and predictable. Weaknesses: least resilient to wedged
Loke/session state.

## FlashPilot recovery behavior

From `src/sam_download.rs`:

1. **Open + handshake ladder (`open_and_handshake`)**
   - Up to 3 open/handshake attempts.
   - Handshake failure triggers `handle.reset()` (USB port reset) if not
     cancelled and not last attempt, 1800 ms wait, close handle, reopen same
     target.
   - Open failure waits 1200 ms and retries.
2. **Handshake rescue (`handshake`)**
   - Two rounds; second round sends blind `EndSession` (`0x67/0x00`), waits
     300 ms, drains up to four stale reads, then retries `ODIN`/`LOKE`.
   - Before each round drains pending stale frames.
   - Stalled OUT endpoint fails fast as "device needs reset".
3. **USB error handling**
   - `send_raw`: 3 tries on transient errors with 50/100 ms backoff.
   - `recv_raw`: minimum 512-byte buffer to avoid overflow.
   - `odin_command`: 4 retries with 100 ms linear backoff on transient
     USB/response errors.
   - `send_file_part`: retries ACK reads up to 5 times, handles stale index
     ACKs, never retries hard bootloader failure.
   - `EndSequence -5`: retries with `[500,1000,2000,4000,5000,6000]` ms
     backoff because the bootloader is asynchronously validating md5hdr; other
     errors fatal.
4. **Session/teardown**
   - `end_session_v2` failure is nonfatal by default (teardown only) but fatal
     under `ODIN_STRICT=1`.
   - Agent mode keeps one session open across JSON-line commands; warning on
     agent end session is nonfatal.
   - `ODIN_LEGACY=1` forces 128 KiB protocol for MTK/J3-class agents.
5. **Concrete device fixes encoded in module header**
   - one session per plug / blind EndSession rescue;
   - stale `/dev/bus/usb` path / re-enumeration;
   - cdc_acm/ModemManager resource busy (detach before config + claim retries);
   - 512-byte receive buffers for overflow;
   - md5 trailer parsing;
   - grand total bytes once;
   - `up_param` last;
   - `is_last` only session-final;
   - `boot_update` for bootloader partitions;
   - EndSequence -5 retry;
   - explicit ZLP.

### FlashPilot strengths

- Strongest double-layer rescue for the common real-world failure (prior
  process leaves Loke deaf): blind EndSession + drain, then USB port reset and
  reopen.
- Kernel-driver eviction before set_config and claim retry handles the
  cdc_acm/ModemManager race more reliably than Heimdall/Llucs.
- EndSequence `-5` retry with long backoff and fatal `-5`/`-6` validation in
  `odin_fail_check` avoids both false failures and false success.
- `ODIN_STRICT` escape hatch preserves strict semantics when needed.
- Agent mode avoids the one-session-per-plug limitation by multiplexing
  commands in one process, matching how real Odin operates.
- Readable remediation messages (`sam_errors.rs`) and setup checks.

### FlashPilot weaknesses / open risks

1. **Reset retries the original bus/address**, not a stable port path or fresh
   candidate (area 02). If re-enumeration changes the address, recovery fails
   until the user rescans.
2. **No clear-halt endpoint recovery** for `LIBUSB_ERROR_PIPE`; it escalates to
   full port reset.
3. **No control-transfer handshake fallback** (Rodin) and no direct
   `EndSession` + `RebootToOdin` blind rescue path.
4. **No explicit reset_link/check-only cleanup** equivalent to Llucs; after a
   check/dump session, the next command relies on the blind EndSession rescue
   or port reset and may still require replug on one-session firmware.
5. **`send_file_part` index mismatch handling** re-reads ACKs rather than
   resending the chunk; if the device truly missed the chunk, repeated reads
   may time out after consuming later frames. Live traces should confirm.
6. **Recovery is mostly stderr logs**, not structured diagnostics for the
   bench/GUI.
7. **Large-partition final-size padding** may trigger write errors on some
   bootloaders (Llucs explicitly avoids it for uncompressed sparse images).
8. **`is_last` semantics conflict with newer Llucs source**; FlashPilot's
   session-final rule is based on its live-device fixes and should not be
   changed without regression testing on those exact devices.

## Engineering verdict

FlashPilot already implements the most valuable recovery fixes and is stronger
than Heimdall/Llucs for wedged Loke sessions and cdc_acm races. The requested
"official Odin4" comparison remains an evidence gap, not a conclusion. Next
steps (after approval) should be: stable-port re-resolution after reset,
clear-halt/control-handshake fallbacks from Rodin, explicit reset_link for
check-only sessions, structured recovery diagnostics, and live-device
regression tests before touching `is_last`/size semantics. Do not attribute
FlashPilot's fixes to official Odin4 behavior until a genuine official binary
and trace are examined.
