# Changelog

## Unreleased

### MTK BROM wait + payload selector (new)
- New **Wait for BROM (VCOM)** button on the MTK page, next to `Detect
  MediaTek`: polls `mtk-detect` for up to 180 s until a BROM-stage device
  (`0e8d:0003`) appears. It never calls crash-to-BROM and never runs a
  payload. Success and timeout both explain that Samsung MTK phones enumerate
  as `0e8d:0003` BROM / `0e8d:2000` preloader — not under the Samsung VID
  `04e8`.
- New **PAYLOAD SET (BROM / VCOM)** panel on the MTK page (between
  Combination Flash and Advanced Tools): a picker for the bundled per-SoC
  payloads with their chip and the device models that use that chip, a
  `Custom payload file…` entry with a file dialog, a read-only resolved-path
  field, and a word-wrapped compatibility label. Unknown chip text matches
  nothing; custom payloads show "compatibility unknown; verify before
  sending." Picking a custom file while a bundled row is still selected sends
  the picked file as a custom payload, never the bundled blob.
- `Send payload (BROM)` requires a payload path and an authorized BROM-stage
  device (otherwise it toasts and does nothing), then asks through the
  confirmation overlay — warning explicitly when the payload's chip does not
  match the detected device hw code — before running the existing
  `mtk-exploit custom <target> <payload>`.
- New bridge command `mtk-payload-list` (JSON rows `file`/`chip`/`hwcode`/
  `available`/`path` from the exploit chip table; generic stage blobs are
  never listed), wrapped by `bridge.mtk_payload_list()` and enriched with
  model compatibility by `python/gui/mtk_payloads.py`.

## 1.2.5 (Assistant: small talk, off-topic, capability & intent)

### AI — local FlashPilot Assistant (bug fix)
- The assistant now recognises **small talk**: greetings (`hi`, `hey`, `hello`,
  `good morning`, …), farewells/acks (`thanks`, `bye`, `ok`, …).
- **Capability questions** (`what can you do?`, `who are you?`, `help`, …) get a
  grounded capability answer instead of an empty retrieval.
- **Off-topic questions** are politely refused from the FlashPilot-only domain
  (flashing / FRP / lock removal / diagnostics) instead of falling through to a
  bare "no answer".
- Turns are classified via a new public `FlashPilotAssistant.intent()` and small
  talk / meta turns are answered by the **local assistant** even when a provider
  backend is configured — deterministic, read-only, no provider round-trip.

### AI — assistant knows the new failure modes
- The known-cause catalogue now grounds the errors this release introduced:
  detection's `open_error: permission-denied` / `open_error: busy`, the
  descriptor dump's "Access:" lines, the setup-check report's udev / plugdev
  problems, the `usbmuxd-absent` report, unknown `mtk-exploit` types, and the
  protected-BROM "no preloader signature in RAM" dump failure (fix: run
  `mtk-exploit <target> mtk_bypass` first).
- udev / plugdev / ModemManager / usbmuxd tokens now route questions into
  device-context mode, so "why is my phone not accessible?" gets the
  setup-check answer with live device context.

### AI — developer knowledge contribution
- New developer guide: `docs/ai/training.md` (where AI knowledge lives, how to
  add flows / notes / failure causes, how to rebuild the local index, PR checklist).
- `CONTRIBUTING.md` and `docs/ai-advisor.md` now point contributors at it.

### AI — packaged keyring backend (bug fix)
- `packaging/build-deb.sh` no longer deletes every `*.dist-info` directory in
  the bundled venv. That strip removed `keyring`/`secretstorage` entry-point
  metadata, so installed builds fell back to `keyring.backends.fail.Keyring`
  ("no Secret Service backend") and left the assistant's Send button disabled.
  Only metadata for stripped packages is dropped now, with a build-time
  assertion that the `keyring.backends` entry points survive.

### Knox server + MDM server detection (new)
- **`mdm_server_detect` (read-only)**: over authorized ADB, reads device
  owners/admins, scans for the known Samsung Knox / KME and Google Android
  Enterprise packages, reads the Knox Guard/RMM properties, and prints a
  verdict naming the detected server family (Knox / KME, Android Enterprise,
  both, or none). Never writes to the device.
- **`knox_server_bypass` (EXPERIMENTAL)**: fetches per-part command lists
  from a third-party Moto-M-compatible Knox server (default
  `https://studiomaiky.com`, endpoints `get-kg|mdm|eula-lock-commands` with
  `HWID`/`TIMESTAMP`/`VERSION-HASH` headers and an optional bearer token) and
  runs them over authorized ADB after the typed-phrase `I UNDERSTAND` +
  ownership confirm. FlashPilot does not review the server's command list;
  `--dry-run` fetches and prints it without touching ADB and without needing
  a device. Configured via `FLASHPILOT_KNOX_*` env vars
  (`operations/mdm/server_flows.md`); no credentials are bundled. The local
  static `knox_bypass` flow is unchanged.

### Firmware Hub — Samsung FUS engine + multi-brand providers (new)
- **Firmware Hub** replaces the old FUS wording across the app
  (`python/core/fus.py` → `firmware_hub.py`, `python/gui/pages/fus.py` →
  `firmware_hub.py`, tests, docs, section key `firmware_hub`). Existing
  `fus/<key>` QSettings are still read as a fallback so saved model/region/output
  paths survive the rename.
- **Samsung FUS now lives in Rust** (`src/firmware_hub.rs` on `samloader-fus`,
  Apache-2.0): resumable single-pass download + decrypt, MD5 verification,
  `.part` atomic staging, disk-space pre-check and retry/backoff. The Python
  module is now a thin bridge wrapper (`firmware-hub-history`,
  `firmware-hub-info`, `firmware-hub-download`).
- **Multi-brand official firmware providers** (`firmware-hub-check`,
  `firmware-hub-details`, `firmware-hub-download <brand>`): Samsung,
  Transsion (Tecno/Infinix/itel via Google check-in OTA), Oplus
  (Oppo/Realme/OnePlus BBK Query_Update + downloadCheck), Xiaomi/Redmi/Poco
  (c.mi.com + fullrom), Motorola (Lenovo LMSA) and Apple (ipsw.me). Lookups are
  read-only; HTTPS hosts are allow-listed, response fields capped, and downloads
  stream to `.part` until size/checksum verification passes. Protocol register:
  `operations/device_research/firmware_sources.md`.
- **Firmware Hub page design pass**: token-based controls, a "Supported brands"
  strip (Samsung active; Tecno, Itel, Infinix, Oppo, Redmi, Motorola and Apple
  show as planned/disabled), and an explicit note that firmware downloads are
  lock-independent — only flashing needs Download mode.

### USB — serial discovery, hotplug watch and udev rules (new)
- New Linux-only Rust commands: `serial-list` (sysfs USB serial ports with
  driver + mode), `serial-session <port> [baud]` (long-lived JSON-lines
  termios session), `serial-poke <port> [baud] [cmd] [ms]` (one-shot probe),
  and `usb-watch [--seconds N]` (USB/tty add/remove events; udevadm primary,
  dmesg fallback, 200 ms debounce). Python wrappers: `bridge.serial_list`,
  `usb_watch`, `serial_poke`.
- **New `root/60-flashpilot-qcom.rules`**: 05c6 access, ModemManager ignore,
  and the stable `flashpilot-qdl` alias. The MTK rule now carries
  `ID_MM_DEVICE_IGNORE` / `ID_MM_PORT_IGNORE`, a `flashpilot-mtk0` alias and the
  corrected BROM/preloader PID comment; SPD adds `flashpilot-spd0` / `spd1`
  aliases. `root/setup-usb.sh` reports kernel driver/ModemManager state and
  keeps ModemManager masking behind an explicit `--allow-mm-mask`.
- `packaging/build-deb.sh` now installs all five bundled udev rule files
  (including the new Qualcomm rule); a preflight test keeps the packaging list
  in sync with `root/60-*.rules`.

### Samsung — locked-device handling
- **Native MTP browser launch (`mtp-browser <target>`).** `src/mtp.rs` now has
  an MTP write path (session + SendObject) used to open the browser on setup/
  FRP screens without ADB. Every attempt is logged; the documented vendor op
  `0x101B` is reported as accepted-not-verified until hardware-confirmed, with
  a standard SendObject fallback. OpenSession refusal (`0x2002`) is a typed
  `MtpSessionRefused`; the GUI surfaces "unlock the screen and retry" at the
  MTP probe points (throttled per port).
- **KG/Knox reads are mode-aware.** `kg_state_check` and `knox_check` skip
  with an explicit "requires authorized ADB — not readable in Download mode"
  line when the transport is a Samsung/MTK bootloader; `knox_bypass` refuses
  instead of half-running. `adb_frp` now preflights `ro.frp.pst` and the KG
  state before any write and warns (never blocks) when Knox Guard appears
  active.
- **Download-mode entry copy** is single-sourced
  (`download_mode_entry_guidance`): Volume Up on newer models is a **long
  press** until the blue "Downloading..." screen; Knox/MDM-locked units may
  show an extra lock screen first.
- **GUI honesty:** Samsung UNLOCK tab warning strip for unauthorized ADB,
  ADB triage note for One UI 6.1+ Auto Blocker (plus a latent `in_oobe`
  NameError fix), and the Firmware Hub lock-independence note.

### Device Owner — signed FlashPilot DPC APK + Easy Login rename
- **`frp_fake_login*` renamed to `frp_easy_login*`** across Rust flow keys,
  QR names, Python handlers, tests and docs (matches the existing "Easy Login"
  UI branding); protocol literals stay unchanged.
- **FlashPilot DPC rebuilt** (`mdm_qr/serve/flashpilot-dpc.apk`, package
  `org.flashpilot.dpc`): `build.sh` auto-detects the installed Android SDK
  build-tools/platform (with `~/Android/Sdk` fallback), fixes keystore signing
  flags, supports release keystore overrides (`FP_KEYSTORE`, `FP_KEY_ALIAS`,
  `FP_KEY_PASS`), and `FpAdminReceiver` uses reflection for hidden
  `setUserSetupComplete`. The signed APK is attached to this release and linked
  from Quick Start; its SHA-256 is the release asset digest.
- **DPC email gate removed; QR scanner added.** The never-provided technician
  access-email prompt (`FP_ACCESS_EMAIL` / `fp_email` / `AccessConfig`) is gone
  from the APK, flows, QR generator and sample payloads — device-owner
  enrollment is the authorization, with setup auto-completing when already
  owner. The APK now requests CAMERA and ships an in-app provisioning QR scanner
  (`QrScanActivity`/`QrPayload`) backed by vendored ZXing core 3.5.3
  (`android/FlashPilotDPC/libs/`, Apache-2.0 with provenance) that decodes and
  validates provisioning JSON and shows guidance; enrollment still happens by
  scanning the QR in the Android setup wizard. The GUI QR generator now hashes
  the real signing-certificate DER for `PROVISIONING_DEVICE_ADMIN_SIGNATURE_CHECKSUM`.
- **DPC self-unenroll.** A "Remove management enrollment" button (confirm
  dialog) calls `clearDeviceOwnerApp` so an enrolled phone can drop its device
  owner without ADB; `completeSetup` still enables ADB automatically on
  enrollment. Removing the owner never wipes user data.

### GUI — reliability, layout and translations
- Fixed the `_pick_device` deadlock (the poll timer is re-armed inside `_tick`
  with the remaining budget), so device-picker gates no longer hang.
- **What's New now also fires on first run.** The one-shot changelog window
  used to appear only after an in-app auto-update; a fresh .deb install never
  saw it. The first launch of any version this profile has not seen (including
  the very first download) now shows the same rundown, stamped by the
  installed version so a stale pending tag can never re-show it.
- Regenerated the i18n catalogs (11 languages) and the UI inventory golden;
  new Firmware Hub / Samsung lock / DPC strings are translated.

### MTK / BROM — flash safety and exploit engine depth
- **Verify-after-write on the full flash path.** `mtk-flash` / `mtk-flash-auto`
  (the GUI's primary MTK entry) wrote partitions and reported success without
  ever reading them back; only `mtk-flash-part` verified. Every written region
  is now read back and compared byte-for-byte, a mismatch is a hard failure,
  and the JSON checkpoint records `ok=false` so `--resume` retries it.
  `--no-verify` restores the old behaviour.
- **Watchdog disabled before the exploit.** The protected-BROM DA open path now
  writes the MTK "disable WDT" word (`0x22000064`) before dumping/priming, as
  the `brom_bypass` path already did. Removes mid-dump resets with no diagnostic.
- **Bypass payloads are patched per SoC.** The generic `bypass_utility` payload
  blobs carry the default watchdog address and UART base in their last 8 bytes;
  they are now rewritten from the detected chip's table entry, so the five
  published SoCs with a non-default watchdog base (MT6261, MT6735, MT6737M,
  MT6753, MT6799) no longer upload a payload pointing at the wrong register.
- **The exploit result is verified.** `BypassUtility::exploit` now decodes the
  payload's 4-byte status magic (`0xA1A2A3A4`, `0xC1C2C3C4`, or the two-word
  variant) instead of ignoring it. A payload that never replies is reported as
  a failure — previously a dead payload looked like a completed auth bypass.
- **BootROM dump.** New `mtk-brom-dump <target> <out>` (and `MTK_BOOTROM_OUT`
  for the existing bypass paths) saves the 0x20000-byte BootROM when the
  payload offers one, in bulk or word-interleaved mode.
- **Three preloader crash methods, now with bounded retries.** The preloader
  crash sends the `ldr/bx` + jump, the zero-signature SEND_DA, and a bare
  `READ32(0)`; the latter needs no `SEND_DA` at all, so it works on preloaders
  that reject `0xD7`. A bounded loop (3 attempts by default, `[attempts]`
  argument) re-enumerates the preloader and retries after a lost jump instead
  of giving up after one pass.
- **`var_1` sweep harness for unknown SoCs.** New
  `mtk-bypass-sweep <t> <payload> <var1_hex> <count> [watchdog] [payload_addr] [uart]`
  (bounded at 4096 values) tries the per-SoC BROM trigger index until the
  payload replies, reports the value that worked, and on a wedged device tells
  the operator which `var_1` to resume from after replug.
- **Per-model preloader corpus fallback.** When the bundled `MTK_DA_V5/V6`
  containers have no entry for the detected `hw_code`, the DA path now looks
  for that model's preloader dump in `$FLASHPILOT_MTK_PRELOADER_DIR`,
  `~/.local/share/flashpilot/preloaders`, or `payloads/mtk/preloader`. The
  corpus is user/vendor-supplied (no 835-blob set is bundled); lookups accept
  an `index.json` or exact `hw_code` filename tokens and validate the `MMM\x01`
  header. `mtk-preloader-corpus` / `mtk-preloader-lookup` inspect it.
- **DA auth bypass (`da_auth_bypass`) implemented.** The mode used to return
  "not implemented". It now runs the mtkclient `carbonara` flow: upload stock
  DA1, refuse a DA1 already patched against carbonara, apply the legacy DA2
  security/CMD-0xF0/readmem patches, locate the DA2 checksum slot in DA1
  (MD5/SHA-1/SHA-256 with V5/V6 fallbacks), rewrite it in RAM, and boot the
  patched DA2 over XFlash `BOOT_TO`. Requires the V5/V6 container (a single
  `.bin` has no stage 2).
- **ADB enable is a real boot-image patch.** `mtk-adb-enable <target>
  <da|auto> <scatter>` replaces the stubbed flow: it reads `boot`/`boot_a`/
  `boot_b` over the DA, requires the `ANDROID!` magic, saves the untouched
  partition dump as `<part>.original.img`, and patches only the boot image's
  own byte extent (never the partition's zero padding) with the tested
  `src/imgtools.rs` code (`ro.adb.secure=0`, `ro.debuggable=1`, `ro.secure=0`,
  `persist.sys.usb.config=mtp,adb`, `sys.usb.configfs=1`; a `default.prop`
  symlink is handled with `--prop-file`). A patch that would not fit the
  partition is refused; otherwise it is written and read back byte-for-byte
  unless `--no-verify`. Adds a `<part>.preflash.img` backup (an existing undo
  image is never overwritten — a re-run writes `-2`, `-3`, …), a JSON checkpoint
  after each verified partition (`--checkpoint`, default
  `<out>/adb_enable_checkpoint.json`) whose resume skips an identical
  already-written image, and `--dry-run` that patches to `--out` without
  writing flash. Optional `--patch-vbmeta` clears the AVB flags (`0x03`) on
  `vbmeta`, since a patched boot breaks AVB verification; it is opt-in and will
  not claim success when the read-back fails. Removed the invented DA
  `SET_PROP` (`0xC8`) path, the fake boot-patch stub, the never-working
  filesystem edit and the FRP-wipe fallback. **Not yet hardware-verified —
  EXPERIMENTAL;** booting the patched image may need the vbmeta step or an
  unlocked bootloader.
- **Emergency mode is a real full-access DA console.** `mtk-emergency-mode
  <target> <da|auto>` used to return `NotSupported` while `mtk-bypass …
  emergency` reported `{"results":["Emergency mode"]}` without touching the
  device. It now opens the DA (auto DA selection, BROM exploit when protected),
  reads the device GPT and reports chip identity, the partition table and the
  capabilities — read-only until an operation is requested. `--list`,
  `--read <part>=<file>` (SHA-256), `--write <part>=<file>` and `--erase
  <part>` are gated: write/erase need `--i-understand` and validate before USB
  is touched, take a `<part>.preflash.img` backup (512 MiB cap, larger needs
  `--no-backup --i-understand`), and read back byte-for-byte unless
  `--no-verify` (erase reports `verify: n/a` for FORMAT, zero-fill verified on
  the first 4 KiB). Backups are never clobbered: a second write/erase to the
  same partition writes `<part>.preflash-2.img` and leaves the pristine undo
  image intact. Adds `--dry-run`, `--checkpoint` resume and opt-in
  `--reboot`. "Emergency" is a FlashPilot console over existing DA primitives,
  not a vendor command. **Not yet run on MTK hardware — EXPERIMENTAL.**
- **Invented factory/dealer DA commands removed.** `mtk-factory` and
  `mtk-dealer` sent DA `0xE0`–`0xE8` (factory mode, dealer mode/auth,
  bootloader unlock, FRP erase, secure config) and reported "Entered factory
  mode" / "Dealer mode enabled" / "Bootloader unlock command sent" / "Secure
  config written (ADB enabled)" from the BROM echo; mtkclient's
  `mtk_da_handler.py` and `xflash_lib.py` contain none of them, so both
  commands are **deleted** — use `mtk-emergency-mode --list`, `mtk-frp-gpt` or
  `mtk-adb-enable`. `mtk-bypass` modes now do real work: `standard` opens a DA
  session and refuses a protected chip, `sla_bypass` reports the real auth
  state, `custom` runs the operator's payload (via
  `mtk-exploit … custom <payload>` / `MtkBypassConfig.payload_path`), and the
  `factory` mode is rejected
  instead of printing a string (`--skip-auth` is accepted but reported as not a
  DA command). Fixes `mtk-auth-flash`, whose default `MTK_BYPASS_MODE=auto` was
  not a valid mode and whose bypass failure was swallowed, so an
  "AUTH-BYPASS FLASH" did a plain flash; the default is now `brom_exploit` and a
  bypass failure is fatal unless `MTK_SKIP_BYPASS=1` is set explicitly.
  Nothing now reports unlock, FRP or ADB success without doing the work.
  **Not hardware-verified — EXPERIMENTAL.**

### MTK / BROM — SLA key provenance and policy
- The 36 bundled SLA keys were audited against mtkclient's `sla_keys.py`:
  **all 36 values match**, and upstream's per-key `vendor` / DA-code metadata
  is restored (the previous copy dropped it). Each key now records
  `artifact` provenance (4 keys traceable to a named vendor file/tool) or
  `codename` (32 keys where only a vendor codename is known).
- New `mtk-sla-keys` CLI prints the inventory as JSON: name, vendor, DA codes,
  provenance, bit size, per-key SHA-256, corpus fingerprint and the active
  policy — no device needed.
- `MTK_SLA_KEY_POLICY=sourced` (aliases `artifact`, `strict`) restricts SLA to
  the four artifact-sourced keys for operators who cannot accept the
  codename-only keys. The default still tries every key, preserving device
  support; the policy only ever narrows the set.
- The corpus fingerprint is pinned in a test (`corpus_fingerprint_is_pinned`),
  so key values cannot change silently without updating the audit.
  Full analysis: `operations/device_research/mtk_sla_keys.md`.

### Rockchip — MaskROM / loader engine (new)
- **RockUSB transport.** New `src/rockchip.rs` speaks the CBW/CSW protocol
  directly: `READ_FLASH_ID`, `READ_FLASH_INFO`, `READ_CHIP_INFO`,
  `READ_CAPABILITY`, `READ_LBA`, `WRITE_LBA`, `ERASE_LBA` and `DEVICE_RESET`,
  with transfers chunked at 512 KiB and every range bounds-checked against the
  loader's reported geometry.
- **MaskROM boot-stage upload.** `rk-load <target> <soc>` sends DDR init as
  vendor request `0x0471` and usbplug as `0x0472`, reproducing the ROM's
  padding rules and CRC-CCITT exactly (a wrong CRC is a silent stall), then
  waits for the loader to re-enumerate. `rk-upload` takes explicit images.
- **Bundled payloads.** `payloads/rockchip/<soc>/` ships DDR init + usbplug for
  RK3288, RK3326, RK3399, RK3566, RK3568 and RK3588 from
  `rockchip-linux/rkbin`, with provenance and the upstream notice in
  `payloads/rockchip/README.md`. Resolution refuses to guess between two DDR
  images: the wrong DDR part never trains.
- **`parameter.txt` parsing.** New `src/rockchip_param.rs` parses the Rockchip
  `mtdparts=` list (sector sizes, `-` = rest, `(name:flag)` suffixes) and
  resolves every partition against the device's real sector count.
- **FRP / ADB paths.** `rk-frp` backs up `persist`, then erases `userdata` and
  `persist` — the platform-standard FRP clear, since Rockchip has no lock state
  in silicon. `rk-adb-enable` dumps `boot.img` and prints the ramdisk patch
  recipe; the write-back stays manual in this slice.
- **Stage detection uses the descriptor.** A booted Rockchip Android device keeps
  VID `2207` with its normal PID (e.g. `2207:0007` on an InCar M10_R04) and only
  exposes MTP; it is now reported as `android` and rejected immediately instead
  of being mistaken for a loader and timing out. `rk-detect` also prints the
  interface classes and the bridge's mode hint.
- Every destructive command requires the exact phrase `I UNDERSTAND`.
  Rockchip is CLI-only for now (no GUI transport mode, no flow entries) and
  nothing has been verified on hardware yet — see
  `operations/device_research/rockchip_engine.md`.

### Devices — Unisoc catalogue coverage
- Every SPD row in `device_catalogue.json` (94 Unisoc devices) is now in
  `supported_devices.json`: 46 rows were missing, mostly older iTel
  A11–A56 / Vision 1 devices, plus Tecno Pop 5 Go / POP 5X and Symphony V141
  (Symphony is a new brand here). The Unisoc catalogue grows from 59 to 105
  models and iTel from 24 to 67.
- Imported rows are `status: planned` with `frp`/`info` actions, `vid 1782`
  and a note that FRP/backup still need that model's FDL1/FDL2 on the SPD tab
  — the chipset is unconfirmed, so nothing is advertised as researched.
- New `tests/test_device_catalogue.py` keeps the two tables from drifting:
  every SPD catalogue row must resolve to a supported model, SPD rows must
  use VID `1782` and declare at least one action, and model identity
  (engine/status/vid/duplicate) is validated.

### Devices — legacy brand catalogue coverage
- Added 7 new brand buckets (allview, coolpad, micromax, vsmart, yezz, amazon,
  archos) to `supported_devices.json`, importing 46 catalogue rows: Allview 10,
  Coolpad 9, Micromax 9, Vsmart 5, Yezz 6, Amazon 4, Archos 3. The database goes
  from 778 models / 23 buckets to 824 models / 30 buckets.
- Imported rows are `status: planned` with `frp`/`info` actions, `engine: mtk`,
  `vid 0e8d` and a note that the chipset is unconfirmed: FRP/backup work over
  authorized ADB, flashing needs that model's DA and scatter.
- LG and HTC stay out on purpose (LG exited the phone business; HTC is legacy
  hardware), and the 7 remaining rows with `engine: "unknown"` (Vsmart 4, LG 3)
  are left unassigned rather than guessing a chipset.
- `tests/test_device_catalogue.py` now maps Honor→Huawei and Ulefone/Blackview/
  T-Mobile→others, declares `EXCLUDED_BRANDS = {"lg", "htc"}`, and fails if any
  catalogue brand is neither mapped nor excluded — the omission that hid those
  rows from earlier coverage counts.
- `operations/device_research/device_coverage.md` was recomputed: 944 of 1,396
  catalogue rows (68%) are represented across 824 database models.

### Samsung / Odin — PIT repartition safety
- `odin-send-pit` now dumps the device's **current PIT** and saves it as an
  undo image before writing anything (`--backup <dir>`, default
  `~/.cache/flashpilot/pit-backups/`). Backups are never overwritten: a second
  run writes `pit-before-repartition-<stamp>-2.pit` instead of clobbering the
  first copy.
- A real write now requires `--i-understand`. Without it the CLI and the
  `odin_send_pit` flow refuse **before USB is opened**. `--dry-run` validates
  the selected PIT and dumps the device PIT without writing.
- The selected PIT is validated first (magic, size ceiling, entry table):
  `fail` findings abort the write, `warn` findings are printed. The existing
  read-back verification after the write is unchanged.
- In the GUI, the Send-PIT action asks the user to type `REPARTITION` before
  the confirm button enables; that typed ack is forwarded to the flow as
  `--i-understand`. The other Odin flash actions keep their single confirm.

## 1.2.4 (Advisor: Markdown, auto-suggest, named sessions, expanded RAG)

### Device detection — "no access" is no longer "no device"
- Devices that are on the bus but cannot be opened now say so: detection rows
  carry `open_error` (`permission-denied` for a missing udev rule or plugdev
  membership, `busy` when another driver such as ModemManager holds the
  interface). The USB descriptor dump annotates these rows with the actual
  access problem instead of showing silent empty strings.
- The no-device coach runs the Rust `setup-check` diagnostic and prints the
  udev-rule and plugdev problems (with their fixes) whenever an operation fails
  for lack of a device, so a permissions issue no longer reads as "nothing
  connected".
- `bridge.setup_check()` exposes the `setup-check` report to the Python layer.

### Device detection — VID/PID table annotation convention
- The Qualcomm and MediaTek PID tables now state the annotation rule: a pair
  gets a device-name comment only when observed live by this project, never
  guessed. First annotated pair: `0e8d:201c` (TECNO SPARK 8, normal-boot ADB
  composite).

### MTK — partition restore-in-place and region clone
- New `mtk-restore-gpt <target> <da> <backup_dir> [--only a,b] [--dry-run]
  [--no-verify] --i-understand` writes images from an `mtk-backup-gpt`
  backup back to the same partitions. Every image is sha256-verified against
  the backup manifest *before* the device is touched, and the live GPT
  geometry (offset + size) must still match the manifest or the entry is
  refused — a repartitioned or wrong-model device can never receive an
  out-of-place restore. Writes are read back and verified unless
  `--no-verify`; `--dry-run` inspects only.
- New `mtk-clone-part <target> <da> <src> <dst> [--dry-run] [--no-verify]
  --i-understand` copies one partition's content to another (e.g. a
  known-good `nvdata` over a corrupt one). The source is staged through a
  temp image first, truncation and same-partition clones are refused, the
  write is fit-checked against the GPT, and the destination is read back
  and verified.
- Both operations are engine/CLI level; no GUI wiring changed.

### Qualcomm — programmer visibility (`qcom-payload-check`)
- New read-only `qcom-payload-check [soc]` (mirrors `mtk-payload-check`):
  lists every payload directory in resolution order (per-model user dir
  first), whether it is index-driven or scanned, how many programmer
  candidates it contributes for the SoC hint, and why entries were skipped
  (missing file, sha256 mismatch) — then the full ordered list the Sahara
  layer would try and the image it would open with.
- The per-model drop-in mechanism itself
  (`~/.local/share/flashpilot/payloads/qcom/<soc>/prog.mbn`, plus
  `QCOM_SOC`/`QCOM_MODEL`/USB-product hints) already existed and is
  unchanged; the command makes it discoverable instead of invisible.

### Rockchip — GUI wiring for the MaskROM/loader engine
- The rockchip bucket's 13 models now render real action groups: Device
  Check (MaskROM/loader detect, device info, loader payload inventory,
  partition map from `parameter.txt`) and FRP Remove (`rk_frp`: persist is
  backed up to Downloads first, then persist + userdata are erased — typed
  confirmation required, and the engine refuses any write until the board is
  in MaskROM).
- Five flows registered under the new `Rockchip` transport mode
  (`rk_detect`, `rk_info`, `rk_payloads`, `rk_parts`, `rk_frp`); the
  Python `MODES` mirror and the device-page actions match the registry.
- Honesty preserved: MaskROM write sessions remain hardware-unverified, the
  rows note it, and both refusal paths (no device attached → honest
  `count: 0`; `rk_frp` without confirmation → refusal before the parameter
  file is read) are exercised live.

### MTK — Samsung-firmware-over-MTK now verifies writes
- `mtk-flash-samsung` verifies every written partition (read back, sha256
  compared against the source image, streamed through a temp file so
  multi-GB userdata images never sit in RAM). A mismatch is a hard failure;
  `--no-verify` is the explicit opt-out. This was the last MTK write path
  without read-back verification.

### USB — bounded reset-and-re-scan for a vanished phone
- New `detect-retry <port> [timeout]` (and `bridge.detect_retry`, wired into
  F5): when a scan that just found the phone empty-handed has a
  previously-seen stable port path, the port is re-scanned and, if it is
  wedged (`open_error: busy`, normal-boot mode), one USB port reset is sent
  and re-enumeration awaited for up to `timeout` seconds.
- Safety rails around the reset: absent ports are never reset (replug is the
  only fix), hubs and flashing-stage devices (BROM/preloader/DA, EDL, Odin,
  Samsung HID, SPD, fastboot, Apple) are always refused, permission-denied
  ports are reported instead of being reset pointlessly, a failed retry arms
  a 30 s per-port cooldown, and the retry never runs while an operation is
  in flight.
- Validated on hardware (TECNO SPARK 8) for the present and absent paths;
  the busy→reset path is covered by unit tests on the decision logic.

### MTK / BROM — Oppo/Realme vendor-reserve partitions are never erased
- Bulk `format all + download` on an Oppo/Realme device no longer resolves
  `opporeserve1/2/3`, `oplusreserve1/2/3`, `oppo_custom` or `oplus_custom` as
  erase targets, even when the scatter lists them and they resolve in the
  device GPT. These partitions hold factory/identity data (Widevine,
  attestation, sensor calibration) and wiping them on a working device is
  unrecoverable — and never needed for an FRP or lock wipe.
- The FRP and screen-lock wipe lists are pinned by regression tests built from
  the analysed Oppo/Realme scatter layouts (A/B + `super`), and the
  `frp_lock_partitions` list is now a named, testable function.

### MTK / BROM — mtk-exploit dispatch honesty
- `mtk-exploit <target> dump_preloader` is now the preloader RAM dump the help
  text always advertised: it handshakes, reads the preloader at `0x200000` and
  writes it to a file (`preloader.bin` by default). It previously fell through
  to the full bypass+patch path, i.e. the documented dump never ran.
- Unknown exploit types are rejected with an error naming the valid types
  (`mtk_bypass | kamakiri2 | custom | dump_preloader | patch_da`) instead of
  silently running `mtk_bypass`.
- A dump on a protected chip reports that the BROM refused the reads and points
  at `mtk-exploit <target> mtk_bypass` first — no silent no-op.

### Device detection & battery/network diagnostics (read-only, ADB)
- Apple (VID 0x05ac) devices are kept out of the generic-Android bucket, so the
  USB mode badge no longer mislabels an iPhone as "ANDROID DEVICE - …".
- Multi-phone: when both device scans come up empty, the device picker falls
  back to the DeviceMonitor's cached rows before giving up.

### MTK / BROM device wait
- Device picking for MTK / BROM-targeted operations now polls on a longer
  mode-aware budget (25 s) before giving up, so a phone that is mid
  power-cycle into BROM (Vol-key + USB plug) is given time to enumerate
  before tools refuse with "no device".
- The MTK Detect scan now polls on the same budget before reporting
  "no device".
- The same mode-aware budget is applied to SPD / UNISOC / Samsung-BROM picks
  and the SPD Detect scan polls on it before reporting "no device".

### MTK / BROM factory reset (all MTK families)
- New **Factory Reset (BROM)** action on the MTK tab: wipes userdata
  (factory-reset grade) over BRM via the bundled MediaTek DA
  (`mtk-screen-lock --wipe-userdata`) — the MTK-side analog of the SPD BROM
  factory reset. The BROM wipe rides the per-SoC engine dispatch
  (kamakiri2 / bypass paths), covering MTK5-class and MTK6 / recent-v6
  hardware, not just the Samsung MTK (A05/A06) family.

### MTK / BRM reset
- New **BROM Reset (MTK)** action on the MTK tab: sends the BRM-level USB
  reset (handshake reset) so the BootRM/preloader re-handshakes cleanly —
  companion to the BRM factory reset / wipe.

### AI — offline advisor fallback
- The Advisor's send path now falls back to the local FlashPilot Assistant
  (offline) when no provider backend is configured, instead of dropping the
  user straight to settings. The offline answer is still read-only.

### Battery & network diagnostics (read-only, ADB)

### AI — local FlashPilot Assistant (error, device & command awareness)
- **Error awareness**: the local assistant now grounds answers in the expanded
  failure-cause catalogue (17 known causes) and surfaces the matched cause —
  Why, Fix, Risk and the exact log line — alongside retrieved notes.
- **Device awareness**: failure/connection questions fold in live device context
  (ADB status, model, transport, mode) so "is the ADB connected?" gets a grounded reply.
- **Command awareness**: flow keys mentioned in a question are resolved against
  the real registry and near-miss commands are corrected (e.g. `frp_adb` →
  `adb_frp`).
- **Wiring**: the Ask Assistant action feeds the live console tail, selected
  device and flow registry into the local answer.

### Battery & network diagnostics (read-only, ADB)
- Battery report now prints an exact integer health percentage plus the current
  battery level (%), with an honest note when a fuel-gauge estimate is unavailable.
- Battery load test restores screen brightness on exit (the restore guard was
  previously never armed).

### AI Advisor (beta) — more features
- Answers now render as **Markdown**: headings, lists, links and fenced code blocks
  (with monospace styling) instead of plain text.
- **Failure classifier**: after each reply the advisor lists candidate
  FlashPilot flows that match the console tail, as one-click chips that open
  the relevant page (still read-only — nothing is run).
- **Named sessions**: create, rename, switch, delete and export conversations;
  each session is its own transcript file under
  `~/.local/share/flashpilot/ai_sessions/`. The legacy single transcript is
  migrated into a "Default" session on first run.
- **Expanded retrieval**: the advisor now also indexes `docs/` and the flow
  registry in `src/flows.rs`, so it can cite real flow keys and documentation,
  not only `operations/`.
- **Fixed**: the Advisor page now fits narrow viewports — the session row
  wraps via a flow layout instead of forcing a wide minimum width, so the chat
  page no longer overflows the middle panel.

## 1.2.3 (AI Advisor beta, read-only)

*AI Advisor is a beta feature: it explains flashing and lock-removal failures
from your own console tail, device state and FlashPilot's operation notes, and
never executes a flow itself. Verify its suggestions before acting.*

### AI Advisor (new, beta)
- Read-only chat assistant grounded in FlashPilot's real flow registry, the
  selected device (serial masked), the console tail and a BM25 index over
  `operations/*.md` — no tool-calling, no execution path.
- Explains failures with a fixed contract (What happened / Why / Evidence /
  Fix / Risk) and refuses off-topic requests and anything that would change an
  IMEI, bypass Knox or unlock a device you do not own.
- Providers: OpenAI, OpenRouter, Groq, Google Gemini (native API), any
  OpenAI-compatible endpoint and local servers (Ollama / llama.cpp).
- Available both as a dedicated **Advisor** page and a draggable floating
  panel (Ctrl+Shift+A); attach a text file (log/crash report) to a question.
- API keys live in the system keyring only (gnome-keyring / KWallet); with no
  backend the advisor stays disabled instead of writing keys to disk.
- Transcript persists across restarts (`~/.local/share/flashpilot/ai_history.json`,
  0600) and is deletable from the page or Settings; a hashed, secret-free
  audit log records requests.
- Settings → AI: provider, base URL, model, reply length, Test connection,
  masked key, context switches, console-line budget, transcript management.
- Rust core untouched; advisor is Python-side only over the existing bridge.

## 1.2.2 (auto-updates, 10 languages, Rockchip + modem-safe multi-device)

### Auto-updates & What's New (new)
- Updates auto-install: the downloaded `.deb` installs via sudo in the background, the app restarts, and a one-shot "what was added or changed" window shows the new version's changelog on first launch (the manual "Install Now" prompt remains when auto-install is off in Settings → Updates).

### 10-language UI + live language switch (new)
- The whole UI ships in 10 additional languages (Français, Español, Deutsch, 简体中文, Русский, Português, 日本語, العربية, हिन्दी, Türkçe): settings, device tiles, pages and console strings.
- Switching the UI language is immediate — no restart; layouts clamp to real font metrics so long translations wrap instead of clipping controls.
- Key-based JSON translation catalogs with coverage verification; CI smoke-tests the installed catalogs.

### Rockchip + smarter detection (new)
- New Rockchip brand page: RK28xx–RK35xx family via fastboot mode.
- Detection identifies model, brand and form factor — not just the chip.
- Every flashing stage is caught (TFT parity): MediaTek BROM/preloader/DA across the full stage PID set and OEM VIDs (including preloader VCOM 0x2000/0x2001), the extended Qualcomm EDL download-PID family, the SPD download-PID union, and Qualcomm HS-USB Diagnostics named as its own mode.
- The mode badge follows the SELECTED device and names the actual USB protocol (ADB/MTP/PTP/DIAG/storage/RNDIS) instead of OTHER: only flashing PIDs claim the low-level MediaTek label, Qualcomm EDL keeps its badge chip, and the 'MEDIATEK'/'download' substring fall-throughs are fixed.

### Motorola FRP (new)
- CVE-2016-10277 fastboot FRP chain, own-DPC fake-login QR provisioning (TestDPC / Device Policy / Adobe), staged fastboot FRP with flash + reboot cycles, and a factory-bootmode ADB cycle.

### Real engine paths (new)
- Real MTK/QCOM/Unisoc/Samsung flash, FRP and lock paths in the Rust core.
- odin4 is gone: the native Rust Odin engine handles the full tar pipeline, PIT and every known odin4 issue class; Apple usbmuxd/lockdown moved to Rust; the core is Rust-only (all Python device/protocol fallbacks removed).

### Modem-safe ADB (fixed)
- Poll/monitor/display paths are zero-touch (`adb-devices --no-probe`): no open/claim/handshake from loops — USB modems stop re-enumerating every cycle (verified live: 114 quiet poll cycles on an MSM8916 modem).
- Claim fights delegate down a ladder: native → Rust server transport (explicit serial) → host binary → rescue kill (last resort), so ADB ops succeed while the system server holds the interface.
- USB-ADB merge fix (row strings are parsed, so rows actually carry ADB state), busy-holder rescue + transient retry + honest busy state, babble/overflow guard, claim-test isolation command, modern adb CNXN values, and the QCOM/MTK corners show the ADB overlay like sibling branches.

### Multi-device reliability (fixed)
- Pick with settle-retry: every tool runner retries once after 2.5 s when a scan transiently misses a re-enumerating device, instead of refusing with "no device" while the GUI shows it connected.
- ADB AUTH keeps SHA-256 in play across token rounds (odd SHA-256, even SHA-1), so a lost round-1 signature no longer walls into a false "not authorized"; `_wait_for_adb` tolerates transient scan failures.
- Target-identity binding: a replaced device occupying a reused bus:addr is refused (zero-touch serial check) — the transport never follows a different phone.
- Device-list switching: the connection-bar rebuild retries when the second scan drops a device, switching devices no longer falls back to the first phone, and ADB tools fall back to the ADB daemon row when the USB pick misses ("shows connected but actions say no adb").
- Device classification + picker: unmatched devices report USB instead of a wrong MTP label, and a missed USB pick offers the daemon-row picker ("Run on this device" / "Cancel") instead of refusing.

### Honest results & GUI polish (fixed)
- FRP flows require verified flags and a real shell exit status; a non-zero bridge exit raises a failure with the log tail — no more false "completed" toasts.
- GUI: per-row job chips, window memory, toast cap, keyboard navigation, device-aware STOP (one job cancels that device), kg_unlock moved to a worker thread (30-second chains no longer freeze the window), splash tracks the real build, deferred pages stay retryable, toasts clear the top bar.

### Security & robustness
- Private-by-default outputs, symlink-proof temp names, symlink checks.
- Firmware verify-after-write by default + model gate + numeric fixes.
- FRP: the DPC signing certificate is read natively and the provisioning checksum is fixed.
- HIL hardware test harness: multi-device / device-replacement / USB-storm regressions on real hardware; ADB-monitor backoff tests made deterministic.
- Public landing page (`website/`) with the capability matrix and protocol console.

## 1.2.1 (Stable Release)

### Multi-device support (new)
- Plug in several phones: the connection bar lists each one (model · serial ·
  transports); click a row to inspect it.
- Every operation asks which phone it applies to when several match (silent
  when 0–1 match). Console lines carry a `[device-key]` tag.
- One operation per device: different phones can flash in parallel; the same
  phone still serializes. Global STOP broadcasts to all runners.
- Stable identity (`python/core/devices.py`): `adb:<serial>` → `usb:<port-path>`
  → volatile fallback. Targets are re-resolved before sessions open, so USB
  re-enumeration no longer orphans a flash (`usb device Fail`).
- Phone-only device list: hubs, HID, webcams and card readers are filtered out.
- New `SPD` transport mode + read-only Qualcomm/SPD detect flows.

### Per-chip EXPERIMENTAL (new)
- Samsung `Knox / Warranty`, Qualcomm `QCN / Modem`, per-chip `IMEI Repair /
  Change`, `eMMC / UFS` — amber collapsibles on the owning chip page (no
  global LAB page). Every-run ownership checkbox; IMEI change additionally
  requires typing `I UNDERSTAND`. Audit-logged; persisted acks never auto-pass
  (`check_gate_strict`).

### MTK BROM (fixed + improved)
- **PID/stage mapping corrected** to mtkclient convention (`0e8d:0003`=BROM,
  `0e8d:2000`=preloader) across Rust, Python, GUI labels, logs and docs.
- New `mtk_crash_brom` bridge command + `MTK crash preloader into BROM` flow
  (registered under MTK BROM).
- `_wait_mtk_brom_target()` prefers the stable held BROM over the preloader
  window; DA discovery refuses truncated (<1KB) binaries.

### Odin / flashing (hardened)
- `_prepare_download_session()`: kernel-driver detach + 3× handshake retry
  across re-enumeration; all Odin PIDs accepted; PIT cache warmed pre-flash.
- odin4 pinned with `-d /dev/bus/usb/BBB/AAA` + one automatic retry on USB
  loss; `.tar.md5` trailer anchored to end-of-file (streaming, no full RAM read).
- Native smart flash logs per-partition MB/s + ETA.

### Robustness hardening (review-driven)
- Sahara: HELLO command/version/mode/packet-size validated at parse (was:
  any ≥32-byte blob trusted); transfer-format self-check now round-trips
  structs instead of dropping bytes; close failures logged; detach runs
  before claim; handshake reports transfer/close/reset outcomes in JSON
  instead of discarding them (reset is explicit and visible).
- ADB auth: capped exponential backoff between token rounds; one-time
  keygen pause announced instead of looking hung.
- MTK: configured packet size actually reaches the DA session (was computed
  and dropped; sessions hardcoded 64K), clamped to 512B–1MB.
- Safety backups: failures print an unmissable banner with elapsed time
  and a STOP hint (contract unchanged: never blocks the operation).
- Experimental gates: iCloud + Pixel flows migrated to strict per-run acks;
  GUI ack tokens are now counted per feature with expiry (no cross-feature
  bleed, no lost acks, no stale authorizations).

### GUI fixes
- Top-bar red borders + button shrink traced to concurrent shake/rubber
  animations and accent-tinted focus rings: animations serialized with
  `_anim_lock` + full cleanup; new neutral `focus_ring`/`sel_border` theme
  tokens (red accents can no longer leak into focus).
- `os.system()` → `subprocess` for bridge rebuild / log-dir open.
- Duplicate SPD "Enable ADB" stub, `fastboot_unlock` experimental mis-gating,
  dead FUS→AP-slot path, and missing `finished` emit fixed. Removed the dead
  LAB/Knox/QCN/PAC experimental surface.

### Restructure
- `python/core/frp.py` (god file) → `python/core/core.py` (registry + flows);
  `frp.py` is now FRP-only. Dead `python/core/flows/` split removed.
- Verb-first job names (`Remove FRP`, `Flash Firmware`, …); one canonical
  snake_case key per flow; display-name casing normalized.

### Docs
- Fresh screenshots (`docs/samsung.png`, `mtk.png`, `spd.png`), rewritten
  README highlights/matrix/layout, CONTRIBUTING architecture + flow rules,
  this changelog.

### boot.img + AVB (single native engine)
- New image-surgery engine in the Rust bridge (`src/imgtools.rs`): Android
  boot header parse, cpio newc scan, prop patching (pad-in-place or
  magiskboot-style grow with header rewrite), deterministic gzip
  (mtime=0, level 9), AVB vbmeta flags. `boot-info` / `boot-patch-adb` /
  `vbmeta-patch` CLI.
- Python `spd_adb` repack + `core._patch_vbmeta_flags` delegate with local
  fallback (signatures and return contracts unchanged).
- Equivalence work fixed two real bugs: the grow splice disagreed with the
  reader's alignment by 2 bytes (corrupting every later entry — both
  implementations), and re-patching grew by `\n` each run (both sides now
  idempotent). gzip bytes are intentionally excluded from parity (zlib
  implementations differ); decompressed content, sizes and fields match.
- 6 Rust unit tests + 9 cross-implementation tests.

### PAC (single native engine + wired GUI actions)
- New SPD PAC engine in the Rust bridge (`src/pac.rs`): parse/extract/pack
  with the YGDP layout, shared header/slot builders now also used by the
  `spd-readback` writer (byte-identical output; its historical doubled slot
  names quarantined, not propagated). `pac-parse` / `pac-extract` /
  `pac-pack` CLI.
- Python `pac.*` delegates with local fallback; new `flow_pac_extract` /
  `flow_pac_pack` (file-only, ofp-style env inputs) registered in FLOWS and
  mapped in the GUI dispatcher — the previously dead PAC buttons now run.
- Equivalence tests caught and fixed a real bug: the local packer silently
  dropped the product string (slice-copy write); plus u32 overflow guards
  with identical messages on both engines.
- 5 Rust unit tests + 7 cross-implementation tests (roundtrips both
  directions, sanitize parity incl. dir collision, error mapping).

### PIT (single native engine)
- New Samsung PIT engine in the Rust bridge (`src/pit.rs`): parse (28/132
  layout), header/model strings, name normalization, find, overlap scan,
  forensic validation + health verdicts — byte-identical messages, summaries
  and verdicts to the Python implementation on real dumps and edge cases
  (including Python-`repr` parity for junk names).
- `pit-parse` / `pit-health` / `pit-find` / `pit-overlaps` / `pit-model`
  CLI; Python `pit.*` raw-bytes paths delegate with local fallback when the
  binary is absent (contracts preserved: ValueError/None/never-raise).
  In-memory object paths and display helpers stay local and fast; shared
  rules pinned by 11 cross-implementation equivalence tests.
- 8 Rust unit tests (layout vectors, normalize table, meta overlap
  classification, summary/human-size shapes).

### ADB (native transport, no platform-tools)
- New native ADB client in the Rust bridge (`src/adb.rs`): USB transport
  (255/66/1) with kernel-driver detach, CNXN handshake, RSA-SHA256/SHA-1
  AUTH (reuses `~/.android/adbkey`, generated when missing), `shell:` and
  `sync:` (STAT/RECV/SEND) services.
- `adb-devices` keeps its `adb devices -l` line contract from a native scan
  (`device` / `unauthorized` / `no permissions`); `adb-shell` takes a serial
  (`-` = first authorized), plus new serial-pinned `adb-pull` / `adb-push`.
- Python: `bridge.adb_shell()` resolves explicit > ambient-scope > first
  authorized serial (multi-device ADB is now target-pinned); `adb.py`
  delegates to the bridge; EFS backup/restore pull/push go through the
  bridge instead of unpinned system `adb` calls. `has_adb()` now means
  "bridge built".
- 6 Rust tests (framing, banner, PKCS#1 sign/verify, DER roundtrip,
  bit-identical pubkey blob vs system adb's key) + 9 Python tests.

### Fastboot (native transport + Motorola universal)
- New native fastboot USB transport in the Rust bridge (`src/fastboot.rs`):
  `fastboot-devices` (JSON) + `fastboot-cmd <vid:pid@bus:addr> <ms> <cmd…>`
  for the command phase (getvar/oem/erase/reboot) with kernel-driver detach.
  Device-side FAIL renders as `FAILED (remote: …)` with exit 0, matching the
  system binary's transcript shape (including lone `getvar` values that ride
  in the OKAY packet on Moto MBM bootloaders).
- Shared Python helpers (`_fastboot_run`, `_wait_fastboot`,
  `_fastboot_getvar`) are native-first with system-binary fallback;
  DATA-phase commands (flash/boot/…) always use the system binary, and the
  host-side `devices` listing is served from native detect. All fastboot
  traffic is now target-pinned (`vid:pid@bus:addr`), closing the no-`-s`
  wrong-phone hazard.
- New brand-wide Motorola flows (`moto_frp_adb`, `moto_frp_fastboot`,
  `moto_oem_unlock_token`): ADB provisioning reset, official unlock-token
  flow with lock-state read + session resets, read-only token reader. Shown
  under Motorola → All Motorola / Lenovo (universal) and every Moto model;
  unlock portal URL corrected (old `motorola.com/unlockbootloader` is dead).
- `python/core/fastboot.py` (Pixel) and `usb_watch.py` (lsusb scraping) moved
  onto the bridge; 7 new `tests/test_fastboot_native.py` tests.
