# 07 — Device compatibility

Reference mapping: **Ragnaroek**. FlashPilot implementation: USB PID table in
`src/usb/mod.rs`, Samsung flows in `src/flows.rs`, device database
`python/gui/supported_devices.json`, and Samsung-specific paths in
`src/sam_download.rs`.

## Reference implementation: Ragnaroek

From `ragnaroek/src/comms/usb.rs`, `net_connect.rs`, `net_bind.rs`,
`download_protocol/*`, `upload_protocol/*`, `pit/src`, `odintar/src`, and
`ragnaroek-cli/src/main.rs`:

Strengths:

- **Transport abstraction.** The protocol layer is decoupled from the
  transport: USB (`rusb`) and NetOdin TCP connections share protocol logic.
  This is the main compatibility advantage over FlashPilot, Rodin, and Llucs.
- **Broad Samsung identity handling for USB.** Chooses the first device with
  Samsung VID `0x04e8` and download PIDs `[0x6601, 0x685D, 0x68C3]`, finds
  CDC-Data class `0x0A` endpoints, and supports reset (ignoring macOS reset
  errors where unsupported).
- **Explicit protocol capability negotiation.** Negotiates protocol V1-V4
  (`0x64/0x00` max 4), reads version/compression bit, negotiates 1 MiB on V2+,
  uses V1 800x128 KiB vs V2+ 30x1 MiB sequence limits, 64-bit total sizes only
  on V4, PIT chunk 500 bytes, protocol-v3+ empty-transfer exchange on PIT end,
  factory reset (`0x64/0x07`), T-Flash (`0x64/0x08`), and upload-mode probes.
- **Upload mode** (`upload_protocol`) and NetOdin transport cover scenarios
  outside USB download mode.
- **`odintar` metadata** parses Odin TAR trailer metadata (`BUILD_ID`,
  `original_tar_file_size`, MD5, original filename) separately.

Weaknesses:

- "First viable USB device" only, with no stable port-key targeting and no
  multi-device selection; explicit 3-PID whitelist.
- Panic/unwrap-heavy paths; `recv_exact` may not loop for full reads; limited
  timeout/retry/recovery ladder; `Drop` resets with `unwrap`.
- Archive flashing loads entries into RAM and flashes separately, uses
  `file_stem` as partition name, lacks full PIT/size validation.
- PIT parser suspected endianness/field bugs; `odintar` metadata parser has
  unwrap-on-parse paths.
- Upload-mode and old-protocol coverage is broad but not as field-hardened as
  FlashPilot's live-device flow.

## FlashPilot current compatibility surface

- `src/usb/mod.rs::SAMSUNG_ODIN_PIDS` recognizes six download PIDs:
  `0x6601`, `0x685D`, `0x68C3`, `0x68EF`, `0x4EEE`, `0x4EEF`.
- `src/usb/mod.rs` classifies Samsung modes and enumerates device descriptors,
  port numbers, serials, and interfaces; `collect_devices(0x04e8)` returns
  rich `DeviceInfo`.
- Samsung flows (`src/flows.rs`) include `odin_preflight`, `odin_list_devices`,
  `odin_flash_tar`, `odin_check_tar`, `odin_pit_tools`,
  `odin_flash_partition`, `odin_flash_multi`, `odin_send_pit`, `odin_vbmeta`,
  `odin_advanced_flash`, `odin_efs_backup/restore`, `odin_sales_code` (ADB
  based), plus download-mode FRP/factory-reset/enable-ADB flows.
- `src/sam_download.rs` supports:
  - classic LOKE download mode;
  - MTK download-agent path (`odin_pit_mtk`, special `ODIN` -> raw PIT);
  - protocol v0/v1 legacy via `ODIN_LEGACY=1`;
  - 11 live-device fixes for specific firmware behavior (rescue, claim,
    up_param, is_last, boot_update, EndSequence retry, ZLP, etc.);
  - `ODIN_STRICT`, `ODIN_BOOT_UPDATE`, `ODIN_EFS_CLEAR` overrides.
- `supported_devices.json` contains the GUI device catalogue and action
  metadata; `odin_*` flows are registered in `src/flows.rs`, not Python.

### Strengths relative to Ragnaroek

- Six PIDs vs Ragnaroek's three.
- Stable target addressing by VID/PID/bus/address instead of first-device
  selection (though see reset address pinning in area 02).
- Stronger real-device recovery and safety gates.
- Native `boot_update`, `is_last`, `up_param` ordering and legacy override
  reflect live firmware compatibility work Ragnaroek does not have.
- Error explanations (`sam_errors.rs`) and setup diagnostics (`sam_setup.rs`)
  help users distinguish udev/permission failures from protocol failures.
- Explicit device catalogue and flow registry integration in GUI.

### Gaps and weaknesses

1. **No transport abstraction.** USB and protocol code are coupled in
   `sam_download.rs`; NetOdin/network or upload-mode scenarios are not covered
   by the same engine. Ragnaroek's transport trait is the better design for
   future compatibility.
2. **No upload-mode protocol** and no Odin TAR metadata (`odintar`) parser to
   supplement archive validation.
3. **Target pinning vs reset re-enumeration** (area 02): compatibility after a
   port reset depends on the device keeping the same bus/address.
4. **First-device fallback remains in flow wrappers** (`flow_odin_flash_tar`,
   `flow_odin_flash_multi`, `flow_odin_send_pit`) when no explicit target is
   provided; this conflicts with the multi-device safety rule.
5. **Old/uppercase PIT compatibility** is weaker than it appears because
   `find_pit_entry` is case-sensitive while real PITs include uppercase names
   (area 04). Older bootloaders also use protocol v0/v1; `ODIN_LEGACY` helps
   but is an env override rather than capability-driven negotiation.
6. **No protocol-v3/v4/v5 feature gates** beyond v2 packet size; Ragnaroek
   explicitly negotiates V1-V4 and gates 64-bit totals on V4.
7. **No factory reset / T-Flash / region / reboot-to-Odin command surface** in
   the native Odin engine (some Samsung FRP/factory-reset features use ADB or
   separate flows, not download-mode protocol commands).
8. **Device catalogue does not gate flows by protocol/PIT layout**; model
   compatibility relies largely on user selection and the archive/PIT model
   heuristic.
9. **No dynamic partition/DDP support** (area 01/08), limiting modern Galaxy
   firmware compatibility.

## Evidence scope

The live-device fixes and compatibility judgments below are scoped to the
specific recorded Samsung devices, bootloaders, and firmware traces. They do not
establish broad live success across Galaxy families, DDP layouts, upload mode,
protocol v3/v4/v5, or reset re-enumeration. Preserve the historical comparison,
but read “stronger real-device recovery” as evidence for observed cases only.

## Engineering verdict

FlashPilot has more Samsung-specific compatibility fixes than Ragnaroek and is
safer on real devices, but Ragnaroek has the better compatibility architecture
(transport abstraction, protocol-version feature gates, upload/network modes,
TAR metadata). For Samsung-only download mode, FlashPilot is ahead on hardware
quirks; for broad device coverage, add capability-based protocol negotiation,
stable-port re-resolution, and keep all targeting explicit. Preserve the six
PIDs and existing live-device fixes.
