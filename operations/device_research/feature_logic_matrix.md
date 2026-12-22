# Feature and logic matrix — FlashPilot engine capabilities

This is FlashPilot's own capability register: which CLI commands each engine
exposes, how a device row's transport flags map to the actions the device page
lights up, and which operations remain unwired. It is a planning document, not a
user manual — the CLI is the source of truth (`src/main.rs`).

Status legend:
- **wired/code-implemented** = a CLI/bridge path and/or Rust flow exists;
- **researched** = protocol/device behavior has source/corpus review but may not
  have a complete implementation;
- **mock/unit-tested** = synthetic, mocked, or fixture tests exercise the code;
- **live-hardware-verified** = a real device/bootloader was exercised and the
  result was captured. Unless this label is present, do not infer live success;
- **partial** = code exists but one path is incomplete or hardware-unverified;
- **absent** = no command or supported implementation.

These categories are independent: a feature may be wired and unit-tested while
remaining hardware-unverified. A lit GUI action means the model/engine row permits
that action and wiring exists; it does not prove per-model support or device success.

---

## 1. Capability flags → enabled actions

The device database (`python/gui/supported_devices.json`) stores **transport
capability**, not per-action flags. The action set for a model is derived:

```
enabled_actions(model) = actions_for(engine) ∩ model.actions
```

| Row signal | Engine | Actions that light up |
|---|---|---|
| `Brom` / `Preloader` / `auth` | `mtk` | info, da-upload, flash, read, backup, frp, imei-read/restore, factory, adb-enable |
| `Edl` | `qcom` | info, sahara/firehose, flash, partitions, backup, frp-reset |
| `spd` | `spd` | info, flash, partitions, format, backup, frp, spl-patch |
| `Odin` | `odin` | info, pit, flash, agent |
| `apple` | `apple` | detect, info |
| *(none)* | `mtk` fallback | info only |

A row with no transport flag still renders, with everything but `info` disabled.
That is deliberate: the catalogue has 212 rows whose platform was never recorded
(§ device_coverage.md), and guessing a transport is how a device gets bricked.

The GUI renders each action row with a real label and a tooltip naming the bridge
command behind it; command wiring lands per step, so a lit action means "this
engine supports it", not "this button is finished".

### Gating conditions

| Gate | Where | Effect |
|---|---|---|
| `connection: "auth"` | row | Requires an authenticated/signed session (SLA or vendor auth) before the engine accepts commands. |
| `connection: "Preloader"` | row | Device is in preloader, not BROM — needs a crash step first. |
| `status: "planned"` | row | Actions render disabled; research only. |
| loader/programmer source | runtime | MTK needs a DA/scatter, Qualcomm a Firehose programmer, SPD an FDL. FlashPilot ships no firmware images. |
| experimental flag | runtime | IMEI, NV/EFS backup and SAM/knox operations are audit-logged and confirmation-gated. |

**IMEI policy:** repair is restore-only, from a backup belonging to the same
device. Arbitrary IMEI values, foreign/device-mismatched IMEI changes, and
legitimacy circumvention are not supported policies. Where MTK/SPD change commands
exist, they are experimental workbench placeholders/gates and are not evidence of
a confirmed arbitrary NV writer. QCN/IMEI repair is likewise backed by restore
constraints, not arbitrary change capability.

---

## 2. MTK engine

BROM exploit, DA upload, scatter-driven flash, FRP, partition work.

| Command | Operation | Status |
|---|---|---|
| `mtk-detect` | list MTK devices (BROM/preloader/DA) | wired |
| `mtk-detect-extended` | extended detection (mode + identity) | wired |
| `mtk-payload-check` | verify bundled BROM payloads resolve | wired |
| `mtk-sla-keys` | SLA key inventory (vendor, DA codes, provenance, fingerprint; `MTK_SLA_KEY_POLICY=sourced` gates the 32 codename-only keys) | wired |
| `mtk-da-upload` | upload Download Agent | wired |
| `mtk-scatter` | parse scatter file | wired |
| `mtk-flash` | flash firmware from scatter | wired |
| `mtk-flash-part` | flash a single partition | wired |
| `mtk-flash-samsung` | flash Samsung firmware over MTK (GPT-directed, boot areas skipped), verify-after-write per partition (read back + sha256) | wired |
| `mtk-backup` | back up partitions | wired |
| `mtk-read-part` | read a partition | wired |
| `mtk-verify-part` | verify a partition (SHA-256) | wired |
| `mtk-gpt` | generate GPT from device | wired |
| `mtk-scatter-gpt` | generate scatter from GPT | wired |
| `mtk-frp` | FRP bypass (scatter-based) | wired |
| `mtk-frp-brom` | FRP bypass via BROM exploit | wired |
| `mtk-frp-gpt` | FRP bypass (GPT-based) | wired |
| `mtk-adb-enable` | enable ADB via FRP bypass | wired |
| `mtk-factory` | **removed** — invented DA `0xE0`/`0xE1` factory-mode commands; use `mtk-emergency-mode --list` | absent |
| `mtk-reboot` / `mtk-reset` | reboot / reset device | wired |
| `mtk-emergency` / `mtk-emergency-mode` | detect; full-access DA console (`--list`/`--read`/`--write`/`--erase`, gated; experimental, hardware-unverified) | wired |
| `mtk-bypass` | `standard` (plain DA session, refuses a protected chip), `sla_bypass` (reports real auth state), `custom` (operator payload via `brom_run_payload`), `brom_exploit`, `da_auth_bypass`, `emergency`; `factory` is **rejected** (`NotSupported` — use `mtk-emergency-mode --list` or `--mode standard`) | wired |
| `mtk-brom-exploit` | kamakiri2 / bypass_utility exploit | wired |
| `mtk-exploit` | `mtk_bypass` (handshake + per-chip exploit + dump/patch preloader), `kamakiri2`, `custom` (payload upload), `dump_preloader` (plain BROM dump, errors on a protected chip instead of silently bypassing), `patch_da` (offline DA/preloader patch); unknown types are rejected, not re-routed | wired |
| `mtk-crash-brom` | force a BROM crash | wired |
| `mtk-dealer` | **removed** — invented DA `0xE2`–`0xE4` dealer/`0xE5`–`0xE8` unlock/FRP/secure-config commands; use `mtk-bypass standard` for a DA session, `mtk-emergency-mode --list` for capabilities | absent |
| `mtk-mem-probe` | probe RAM read/write after exploit | wired |

## 3. Qualcomm engine

Sahara handshake, Firehose XML flashing, GPT/LUN handling, MBN parsing.

| Command | Operation | Status |
|---|---|---|
| `qcom-detect` | list Qualcomm devices (Sahara/EDL) | wired |
| `qcom-sahara` | Sahara handshake, enter EDL/9008 | wired |
| `qcom-firehose` | raw Firehose session | wired |
| `qcom-flash` | full Firehose flash (XML-driven) | wired |
| `qcom-flash-one` | single-partition flash | wired |
| `qcom-verify-part` | partition verification | wired |
| `qcom-info` | device/SoC info | wired |
| `qcom-partitions` | list partitions | wired |
| `qcom-backup` | Firehose backup of every LUN's partitions + `manifest.json` | wired — hardware-unverified |
| `qcom-frp-reset` | EDL FRP erase: Firehose erase of `frp/persist/config/misc` across all LUNs, `--wipe-data` adds userdata | wired — hardware-unverified |
| `qcom-reboot` | reboot device | wired |

Protocol notes: Sahara (VID 0x05C6: PID 0x2003/0x9008/0x4003), Firehose
`rawprogram`/`patch`/`program` XML, MBN programmer parsing, GPT with LUN
awareness, VIP/auth handling for signed Firehose, sparse image support.
Storage: eMMC 4.5/5.1/5.2, UFS 2.1/2.2.

## 4. SPD/Unisoc engine

Download-mode upload, partition management, FRP, SPL patch.

| Command | Operation | Status |
|---|---|---|
| `spd-detect` | detect SPD/Unisoc devices | wired |
| `spd-info` | chip, version, security state | wired |
| `spd-partitions` | list partitions | wired |
| `spd-flash` | flash firmware | wired |
| `spd-format` | format partitions | wired |
| `spd-backup` | back up partitions | wired |
| `spd-readback` | readback partitions | wired |
| `spd-frp` | FRP bypass (wipe frp/nvdata/persistent) | wired |
| `spd-reset` | factory reset | wired |
| `spd-spl-patch` | SPL patch (bypass security checks) | partial — hardware-unverified |
| `spd-magic-pack` | build a custom pack | wired |
| `spd-boot` | boot to download mode | wired |

Protocol notes: VID 0x1782 (PIDs 0x0001/0x0002), FDL1/FDL2 upload, BSL
handshake, NVRAM backup via `SP_META_*` semantics.

## 2c. Rockchip engine

| Command | What it does | Status |
|---|---|---|
| `rk-detect` | bus scan with MaskROM/loader/Android stage classification | wired |
| `rk-info` | device + SoC info from the loader | wired |
| `rk-payloads` | bundled loader inventory | wired |
| `rk-load` / `rk-upload` | loader upload / payload upload (MaskROM only) | wired — hardware-unverified |
| `rk-parts` | partition map from `parameter.txt` | wired |
| `rk-read` / `rk-write` / `rk-erase` | raw sector I/O (`"I UNDERSTAND"` gated) | wired — hardware-unverified |
| `rk-dump-part` / `rk-erase-part` | per-partition dump / erase (`parameter.txt` resolved) | wired — hardware-unverified |
| `rk-frp` | backup persist, erase persist + userdata (`"I UNDERSTAND"` gated) | wired — hardware-unverified |
| `rk-adb-enable` | boot.img dump + ramdisk patch guidance | wired — hardware-unverified |
| `rk_frp` / `rk_detect` / `rk_info` / `rk_parts` / `rk_payloads` (flows) | GUI action groups for the rockchip bucket, `Rockchip` mode; `rk_frp` requires `--i-understand` (typed confirmation) | wired |

Protocol notes: VID 0x2207, MaskROM (interface class 0x11xx) vs loader
(0x3xxx, RockUSB) stages, `parameter.txt` partition tables, `boot_merger`
loader containers. MaskROM write sessions have not been exercised on
hardware (rockchip_engine.md).

## 5. Samsung / Odin engine

| Command | Operation | Status |
|---|---|---|
| `odin-connect` | connect in Odin download mode | wired |
| `odin-info` | bootloader/PDA/CSC versions | wired |
| `odin-pit` / `odin-pit-mtk` | read PIT (Qualcomm/Exynos and MTK) | wired |
| `odin-send-pit` | write PIT | implemented — `--i-understand` required, current PIT saved as an undo image first, `--dry-run`, input validated, read-back verified |
| `odin-flash` | flash a tar | wired |
| `odin-flash-tar` | flash an explicit tar | wired |
| `odin-flash-multi` | multi-file flash (BL/AP/CP/CSC) | wired |
| `odin-agent` | Odin agent mode | partial |
| `odin-model` | identify model from PIT | wired |

Samsung-specific flows (FRP, factory reset, ADB enable, Knox/KG) ride
`src/flows.rs` and are audit-logged.

## 6. Apple engine

| Command | Operation | Status |
|---|---|---|
| `apple-detect` | list iDevices (normal/recovery/DFU) | wired |
| `apple-info` | device info | wired |

No restore/update flow is implemented. A restore requires Apple TSS/SHSH
signing, an eligible signed IPSW/build for the target and ECID, and a compatible
recovery/DFU restore chain. `signed=true` in the ipsw.me index describes the
provider's signing status; it is not a verified local restore capability. The
Firmware Hub downloads official Apple CDN IPSWs and verifies provider checksums,
but downloaded signed or unsigned packages are not proof of restore readiness
or live-hardware support (`firmware_sources.md` §5).

## 7. Shared infrastructure

| Command | Operation |
|---|---|
| `detect-all` / `detect-merged` | unified bus scan across all engines |
| `unified-flash` | engine-agnostic flash dispatch |
| `flow-list` / `flow-run` | named operation flows |
| `actions-for` / `validate-action` | action gating used by the GUI |
| `pit-parse` / `pit-find` / `pit-model` / `pit-health` / `pit-overlaps` | Samsung PIT analysis |
| `pac-parse` / `pac-extract` / `pac-pack` | SPD PAC containers |
| `adb-*` | ADB shell/push/pull |
| `fastboot-*` | fastboot passthrough |
| `usb-*` / `bulk-*` / `hid-*` | raw USB transport helpers |

---

## 8. Comparison: what other engines in this space do that FlashPilot does not

Kept short and generic; none of it is code that can be copied.

| Area | Industry practice | FlashPilot |
|---|---|---|
| Vendor-specific flashing (LGUP/KDZ, Huawei update.app, Xiaomi fastboot ROM) | Bundled Windows EXEs driven by the GUI | absent — out of scope on Linux; fastboot and Odin cover the common cases |
| Apple restore/update | libimobiledevice + signed IPSW | absent |
| KitKat-era SPD/budget MTK | Dedicated download tools per vendor | covered generically where the BROM/DA path exists |
| IMEI/NV editing on Qualcomm | QMSL/DIAG NV item writers | partial — token-gated DIAG backup only, no NV writer |
| Preloader corpus per model | Hundreds of bundled preloaders as a fallback | absent — user supplies firmware |

---

## 9. Device-page wiring (real operations per engine)

The device page no longer shows a "wiring lands later" toast for the primary
actions. Each action resolves the **selected** device key and runs the engine
command below with a confirmation overlay first. Bundled payloads make the
transport work without the user hunting for files; firmware images still come
from the user.

| Action | MTK | Qualcomm | Unisoc |
|---|---|---|---|
| info | `mtk-detect` | `qcom-detect` | `spd-detect` |
| FRP (no ADB) | `mtk-frp-brom auto <bundled-da-dir>` — BROM exploit, per-chip DA, erase `frp`/lock partitions from the device GPT | `qcom-frp-reset auto [--wipe-data]` — Sahara programmer, Firehose erase `frp, frp_a, frp_b, persist, config, misc` (all LUNs) | `spd-flash-pac auto <pac> --mode frp` (or `spd-frp` with FDLs typed) |

These FRP names describe wired erase/partition workflows, not guaranteed
outcomes. Success depends on model/layout and security state and remains
hardware-unverified unless a specific live-device note is cited below the row.
| screen lock (no ADB) | `mtk-screen-lock auto <da>` — erase `metadata, persistent, keystore, oemkeystore, protect1/2, misc`; `--wipe-userdata` adds `userdata, cache, nvdata` | ADB `locksettings` path; EDL `--wipe-data` BCB write to `misc` | `spd-flash-pac --mode erase` |
| backup | `mtk-backup-gpt auto <da> <dir>` — every GPT partition + `manifest.json` | `qcom-backup auto <dir>` — every partition/LUN + manifest; errors on an empty table | `spd-flash-pac --mode backup --out <dir>` (or `spd-backup`) |
| flash | `mtk-flash-auto auto <folder>` — discovers the scatter, expands sparse/`.lz4`, skips boot regions, A/B slot fallback | `qcom-flash auto <rawprogram.xml> <folder>` — sparse expansion, per-op LUN, storage auto (emmc→ufs), `<patch>`/erase semantics | `spd-flash-pac <pac> --mode flash` — FDLs read from the PAC |

Payloads bundled with the build: `payloads/mtk` (mtkclient DA/payloads, GPLv3),
`payloads/qcom` (firehose programmers + SoC index; auto-tries candidates in
order). FDL1/FDL2 for Unisoc come out of the PAC itself, so no loader store is
needed.

## 10. Recommendations

| # | Change | Payoff | Effort |
|---|---|---|---|
| 1 | ~~Wire `mtk-exploit` end-to-end (it still short-circuits to a logging stub on some paths); `mtk-factory`/`mtk-dealer` are **removed**, not pending — there is no vendor command to wire~~ **Done** — audited: every documented type does real work; the only stub was `dump_preloader` falling through to the full bypass, now a real dump that rejects unknown types | removes the "looks supported, silently does nothing" class of bug | S |
| 2 | Add the watchdog disable before long dumps (see `mtk_gap_analysis.md` §4.3) | removes mid-dump resets on armed BROMs | S |
| 3 | ~~Extend the Qualcomm programmer index beyond the bundled set (per-model `~/.local/share/flashpilot/payloads/qcom/<soc>/`)~~ **Done** — the per-model user dir, alphabetical drop-in subdirs and SoC/env-hint resolution already existed and are index/sha-verified; the missing piece was visibility, now covered by `qcom-payload-check [soc]` (per-dir candidates, skip reasons, Sahara try order) | covers models whose programmer is not in the bundle | M |
| 4 | Add more FRP bypass methods for MTK/QC/SPD | already covered per engine; more variants possible | M |
| 5 | Extend same-device IMEI restore methods only | Repair remains restore-only and audit-gated; no arbitrary/foreign IMEI-change capability is supported. MTK/SPD change entries are experimental placeholders/workbench gates, not proven NV writers. | M |
| 6 | ~~Add more partition operations (restore-in-place, region clone)~~ **Done (MTK)** — `mtk-restore-gpt` writes `mtk-backup-gpt` images back in place (manifest sha-verified first, live-GPT geometry must match or the entry is refused, `--only`/`--dry-run`/`--no-verify`, read-back verification) and `mtk-clone-part` copies one partition to another (staged via a temp image, no truncation, no same-partition clone, read-back verified); both require `--i-understand` unless `--dry-run`. Qualcomm parity: single-image restore rides `qcom-flash` | format/backup/restore/readback exist; more possible | S/M |
| 7 | Add vendor buckets for the 148 unbucketed catalogue rows | brand-count gain, no protocol work | S |

All of the above need hardware to validate. Nothing here should ship on
table-only reasoning.
