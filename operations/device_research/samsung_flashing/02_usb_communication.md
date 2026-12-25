# 02 — USB communication

Reference mapping: **Rodin + Heimdall**. FlashPilot implementation:
`src/sam_download.rs` (`open_and_handshake`, `open_device`, `Device`,
`send_raw`, `recv_raw`, `send_file_part`) and USB helpers in
`src/usb/mod.rs`.

## What matters on Samsung download mode

Samsung Download mode exposes a CDC-Data interface (`0x0A`) with bulk IN/OUT.
Typical failures are not protocol errors but USB-layer races:

- `cdc_acm` or ModemManager binds the interface (`EBUSY` / "Resource busy").
- Device enumerates unconfigured (`active_config = 0`, no interfaces).
- A previous process leaves the endpoint stalled (bulk write/read timeout or
  `LIBUSB_ERROR_PIPE`).
- Re-enumeration changes the device address after reset.
- Some bootloaders expect a zero-length packet after a transfer that ends on a
  packet boundary, others do not.

## Reference implementations

### Heimdall (`BridgeManager.cpp`)

- Lists devices by Samsung VID/PID, opens the config descriptor, finds the CDC
  data interface with two bulk endpoints, claims interface.
- Handshake sends 4-byte `ODIN`, reads up to 4 bytes for `LOKE`.
- Bulk send/receive retries up to a few times with a fixed 250 ms delay on
  failure.
- On transfer errors it does not have FlashPilot's detach-before-config or
  claim-retry strategy, nor a broad handshake reset ladder.

Strengths: simple, readable, proven; explicit endpoint discovery and
phone/modem packet handling.

Weaknesses: limited kernel-driver race handling, limited recovery ladder,
fixed retry timing, older libusb API assumptions.

### Rodin (`src/usb.rs`, `src/ioctl.rs`, `src/odin.rs`)

- Uses raw Linux USBFS ioctls (`USBDEVFS_CLAIMINTERFACE`,
  `USBDEVFS_RELEASEINTERFACE`, `USBDEVFS_CLEAR_HALT`,
  `USBDEVFS_BULK`, `USBDEVFS_CONTROL`), not libusb.
- Accepts only Samsung PID `0x685D` for download-mode open in `usb.rs` (even
  though its listing recognizes other Samsung PIDs).
- Descriptor parser requires CDC-Data class `0x0A`; chooses bulk endpoints.
- Clear-halt has a 300 ms settle delay.
- `Odin::connected()` recovery ladder is the broadest of the references:
  3 bulk `ODIN`/`LOKE` attempts with sleeps, control-transfer handshake
  fallback (`bmRequestType 0x40/0xC0`, request `0x01`, value `0x0200`),
  clear-halt on `0x01`/`0x81`, direct blind `EndSession` +
  `RebootToOdin` with 60 s polling, and a pre-handshake ASCII `RESET` command.
- Supports raw commands, multi-command sessions, and pre-handshake commands
  (`RESET`, `DVIF`, etc.).

Strengths: no libusb dependency; very extensive recovery attempts; explicit
ZLP/clear-halt handling; good Linux USBFS struct-size assertions.

Weaknesses: single hard-coded PID for opening; panic/unwrap-heavy code;
raw ioctls are Linux-specific; broad recovery can mask the original failure;
some retry paths are ad hoc.

## FlashPilot implementation

`src/sam_download.rs`:

- `open_device(target)`:
  - Requires target `vid:pid@bus:addr`; finds exact VID/bus/address in
    `usb::collect_devices(0x04e8)`.
  - If interfaces are empty, opens libusb device, calls
    `set_active_configuration(1)`, waits 600 ms, re-enumerates.
    **Note:** this block is duplicated verbatim in the current file.
  - Picks interface with `class == 10` (CDC Data), falling back to any
    interface with bulk IN and bulk OUT endpoints.
  - Opens device, enables auto-detach kernel driver, explicitly detaches
    kernel drivers **before** `set_active_configuration(1)` (avoiding EBUSY
    from cdc_acm/ModemManager), sets config only if active config differs from
    1, then claims the interface with 4 attempts (250 ms backoff) and
    re-detaches before each attempt.
- `open_and_handshake(target)`:
  - Up to 3 attempts: `open_device` -> `handshake`.
  - On handshake failure writes `ODIN`, and if not cancelled and not last
    attempt calls `Device::reset_port()` (`handle.reset()`) and sleeps 1800 ms.
  - On open failure sleeps 1200 ms and retries the **same target string**.
- `handshake()`:
  - Two rounds. Second round sends blind `EndSession` (`0x67/0x00`), sleeps
    300 ms, drains up to 4 stale 1-second reads.
  - Before each round drains stale frames; then two `ODIN` writes with
    `send_raw_fast` (2 s timeout) and up to 3 s reads expecting prefix `LOKE`.
  - A stalled OUT endpoint escalates immediately ("device needs reset").
- `send_raw` retries transient USB errors up to 3 times with 50/100 ms
  backoff; `recv_raw` always allocates at least 512 bytes to avoid
  `LIBUSB_ERROR_OVERFLOW`; `send_file_part` retries ACK reads up to 5 times.
- `is_transient_usb_error` classifies timeout/pipe/stall/no-device/overflow/not
  found as retryable.

### FlashPilot strengths

- Explicit detach **before** set_config is the correct fix for the cdc_acm /
  ModemManager race; stronger than Heimdall and simpler than Rodin.
- Claim retry with re-detach handles a real race.
- Unconfigured-device recovery (`set_active_configuration(1)`) handles real
  enumeration states.
- 512-byte minimum read buffer avoids overflow from full bulk packets.
- Blind EndSession rescue + USB port reset gives good wedged-session recovery
  without requiring replug.
- Target string is addressed by VID/PID/bus/address rather than "first
  Samsung device", which is safer for multi-device setups.

### FlashPilot weaknesses

- **Bus/address pinning across reset.** `open_and_handshake` retries the
  original `vid:pid@bus:addr` after `handle.reset()`. If the kernel
  re-enumerates the device at a new address, the retry cannot find it. The
  module header claims "re-resolve targets by stable port path", but the code
  does not currently use `port_numbers` for Odin re-resolution; Llucs
  `reset_and_reopen()` and Rodin's polling re-enumerate by path/candidate.
- **Duplicated unconfigured-device block** in `open_device` (dead duplicate
  branch) should be removed once changes are approved.
- **No control-transfer handshake fallback** (Rodin) and no direct
  `RebootToOdin` recovery; those cover bootloaders whose bulk endpoints are
  dead but control endpoint still answers.
- **No clear-halt (`clear_halt`) recovery** for `LIBUSB_ERROR_PIPE`; only the
  broader port reset.
- Interface selection falls back to any bulk interface if no class-10
  interface exists; that is permissive and could pick the wrong function on a
  composite device, though Samsung download mode is normally class 10.
- `open_flash` / CLI flow fallback selects the first download-mode device when
  the caller provides no target (`flow_odin_flash_tar`), which conflicts with
  the multi-device safety rule for ambient callers.

## Engineering verdict

FlashPilot's USB layer is better than Heimdall's and has two real-device
fixes Rodin lacks (detach before config, claim retry). The main risk is reset
re-enumeration addressing: after a port reset, resolve by USB port path or
re-scan the same VID/PID with a unique candidate, as Odin4/Rodin do. Removing
the duplicated block and adding clear-halt/control-handshake fallbacks would
close most of the remaining gap without weakening existing behavior.
