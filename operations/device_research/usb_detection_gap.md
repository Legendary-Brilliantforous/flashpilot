# USB detection — capability register

**Scope:** How FlashPilot finds and classifies a device on the USB bus, and what
is still missing. Read-only review of `src/usb/`; no device was touched.

---

## 1. Executive summary

- Detection is **bus-wide**, not port-by-port: `libusb` enumeration plus an ADB
  merge, so a device is found whether it presents as BROM, EDL, download mode,
  fastboot, ADB or MTP.
- Classification is **interface-aware**: VID/PID tables give the vendor and
  stage, and descriptor classes (ADB 255/66/1, MTP class 6, HID class 3)
  disambiguate the rest.
- A device that is present but not openable is **reported, not dropped**: rows
  carry `open_error: "permission-denied" | "busy"` (§3.1), so the GUI can say
  "no access" and pull the fix from `setup-check` instead of a bare
  "no device".
- The remaining gaps are descriptor-level quirks (port reset before enumerate)
  and the fact that the PID table is only as good as the pairs actually
  observed.

Evidence status: detection and merge code is wired and unit/mock-covered; the
TECNO SPARK 8 scan observations are the limited live evidence cited here.
The busy→reset path is logic-tested, not live-hardware-verified.

---

## 2. Tables

### 2.1 Recognised phone vendor IDs (`src/usb/filtering.rs`)

| Vendor | VID | Note |
|---|---|---|
| Samsung | `0x04E8` | Odin, ADB, MTP, HID |
| Qualcomm | `0x05C6` | EDL, DIAG, modem |
| MediaTek | `0x0E8D` | BROM, preloader, DA |
| Spreadtrum/Unisoc | `0x1782` | download mode |
| Google | `0x18D1` | ADB, fastboot, MTP |
| Apple | `0x05AC` | normal/recovery/DFU |

### 2.2 MediaTek OEM VIDs

An MTK preloader or BROM frequently re-enumerates under an OEM VID rather than
`0x0E8D`. These are treated as MTK flashing stages even when the device exposes
no strings or interfaces at all, so a bare stage is never dropped:

`0x0E8D`, `0x0FCE` (Sony), `0x1004` (LG), `0x22D9` (Oppo), `0x9BB5` (InFocus).

### 2.3 Generic Android VIDs

`0x18D1` (Google), `0x0BB4` (HTC), `0x2717`/`0x2A70` (Xiaomi), `0x12D1`
(Huawei), `0x22D9` (ZTE), `0x2AE5` (OnePlus), `0x22B8` (Motorola).

### 2.4 Qualcomm PIDs (`src/qualcomm/sahara.rs`)

| Group | PIDs | Meaning |
|---|---|---|
| EDL | `0x9008`, `0x900E`, `0x901D`, `0x9025`, `0x9046`, `0x9066`, `0x90DB` | Sahara/Firehose programmable |
| DIAG | `0x9006`, `0x9026` | diag composites — never get a Sahara hello |
| Broad | `0x9091`, `0x903A`, `0x6000` | DIAG, modem |

The EDL/DIAG split matters: sending a Sahara hello to a `0x9006` composite
wedges the port.

### 2.5 Samsung PIDs (`src/usb/mod.rs`)

| Group | PIDs | Meaning |
|---|---|---|
| Download mode | `0x6601`, `0x685D`, `0x68C3`, `0x68EF`, `0x4EEE`, `0x4EEF` | Odin |
| ADB composite | `0x685E`, `0x68A3`, `0x6868` | ADB without an explicit 255/66 interface |
| MTP | `0x6860`, `0x685C` | Normal-boot MTP / mass storage — **not** a BootROM |

`0x685D` is also used by normal-boot ADB composites, so the coarse hint says
`samsung-odin` while the Python layer re-checks the ADB signature.

`0x685C` is **not** a Samsung BROM. Samsung MediaTek phones (A05/A06, A16,
etc.) expose their real BootROM/preloader/DA under the MediaTek VIDs and PIDs
(`0x0E8D:0x0003` BROM, `0x0E8D:0x2000`/preloader family, `0x0E8D:0x0004` DA).
Samsung's proprietary Odin download mode is `0x04E8:0x685D` (or HID class 3).

---

## 3. Classification

Mode labels emitted by `mode_hint` / `classify_mode`:

| Label | Condition |
|---|---|
| `mediatek-brom` | `0x0E8D:0x0003` |
| `mediatek-preloader` | `0x0E8D:0x2000`, `0x0E8D:0x2001` (preloader USB-VCOM), OEM preloader family (`0x0E8D:0xF200`, `0xD1E9`, ...) |
| `mediatek-da` | `0x0E8D:0x0004` / `0x1004`, plus full-partition-access emergency/factory variants (`0x0001` / `0x0002`) |
| `mediatek` | normal-boot MTK ADB composites (`0x0A0A`, `0x2008`, `0x2010`, `0x201C`) and any other / MTK OEM VID |
| `qualcomm-edl` | `0x05C6` + EDL PID |
| `qualcomm-diag` | `0x05C6` + DIAG PID |
| `qualcomm` | other `0x05C6` |
| `spd` | `0x1782` |
| `apple` | `0x05AC` |
| `samsung-odin` | `0x04E8` + download PID, no ADB interface |
| `samsung-hid` | `0x04E8` + HID class 3 |
| `motorola` / `motorola-adb` / `motorola-mtp` | `0x22B8` |
| `android-adb` | ADB interface 255/66, any VID |
| `android-mtp` | MTP class 6, any VID |
| `fastboot` | `0x18D1:0x4EE0` / `0xD00D` |
| `google` | `0x18D1`, not ADB/MTP |
| `other` | everything else |

### Detection methods

1. **Bus enumeration** — `libusb` scan of every device, with descriptor walk.
2. **ADB merge** — `adb devices -l` rows are parsed and merged into the bus list
   by serial/VID/PID, so the same phone does not appear twice.
3. **Interface-based classification** — ADB (`255/66/1`), MTP (class 6), HID
   (class 3) checked before falling back to VID alone.
4. **Name keywords** — `android`, `phone`, and the Transsion/vendor names are a
   last-resort phone signal for devices with no matching VID.
5. **Hotplug / re-enumeration** — the bridge is re-invoked after a reset or
   exploit; the caller re-scans rather than holding a stale handle.

### 3.1 Access errors (`open_error`)

`collect_devices` never drops a device it could not open — a failed `open()`
maps through `open_error_reason` (`src/usb/mod.rs`) and the row carries the
reason, with the string descriptors left empty:

| `open_error` | libusb error | Meaning | Fix surfaced by the GUI |
|---|---|---|---|
| `permission-denied` | `Error::Access` | No udev rule for the VID, or the user is not in the rules' group | `setup-check` problems (udev / plugdev) in the no-device coach; "Access: permission denied" line in the descriptor dump |
| `busy` | `Error::Busy` | Another driver (cdc_acm, ModemManager) holds the interface | "Access: held by another driver" line + `systemctl stop ModemManager` hint |
| *(absent)* | anything else | Not an access problem — the row just looks like a normal scan entry | — |

`setup-check` (`src/sam_setup.rs`, wrapped by `bridge.setup_check()`) diagnoses
the standing causes — missing udev rules per VID, stale `plugdev` membership,
ModemManager holding download mode, absent usbmuxd — and the no-device coach
(`_coach_no_device`) prints its `udev-*` / `group-membership-*` problems with
their fixes whenever a flow fails for lack of a device.

---

## 4. Gaps

| Gap | Impact | Effort |
|---|---|---|
| ~~No port-reset retry on enumeration failure~~ | ~~Some devices only appear after a `usb_reset`~~ — **done**: `detect-retry <port>` (bounded reset + re-poll, flashing stages refused) | S |
| PID table only as good as observed pairs | Unknown PIDs fall to vendor-only labels | S (ongoing) |
| No USB descriptor quirk database | Devices with malformed descriptors can misclassify | M |
| ~~No permission preflight in the GUI~~ | ~~A missing udev rule surfaces as "no device" rather than "no access"~~ — **done**: `open_error` in detection + setup-check surfaced | S |
| ~~Multi-device ambiguity~~ | **Resolved in the GUI:** `_choose_device` presents a radio-button picker when >1 candidate matches; engine-layer `find_mtk_dev("auto")` still refuses ambiguous auto-selection. | M |

## 5. Recommendations

1. ~~**Fall back to a port reset and re-enumerate** when a scan finds nothing and
   a device was previously present.~~ **Done.** `detect-retry <port> [timeout]`
   (`src/usb/mod.rs`, wired into F5 via `bridge.detect_retry`): a present-but-
   wedged port (`open_error: busy`, normal-boot mode only) gets one
   USBDEVFS_RESET and a bounded re-poll; an absent port is never reset — it is
   polled briefly for a self re-enumeration and then reported honestly.
   Flashing stages (BROM/preloader/DA/EDL/Odin/HID/SPD/fastboot/Apple) and hubs
   are always refused, and a 30 s per-port cooldown plus the
   no-operation-running guard stop reset loops. Validated live on a TECNO
   SPARK 8 (`0e8d:201c`, port `1-2`) for the present and absent paths; the
   busy→reset path is logic-tested and needs a genuinely wedged device to
   verify on hardware.
2. ~~**Surface permission errors** distinctly from "no device" — check the udev
   rule for the VID before reporting absence.~~ **Done.** Detection rows carry
   `open_error` (§3.1), `setup-check` is reachable from Python
   (`bridge.setup_check()`), and the no-device coach prints the udev/plugdev
   fixes instead of leaving "no device" unexplained.
3. ~~**Add a device picker** for the ambiguous-bus case instead of refusing.~~
   **Done** — `_choose_device` shows a chooser dialog whenever more than one
   device matches the operation's transports; `find_mtk_dev("auto")` still
   refuses an ambiguous bus at the engine layer.
4. **Keep collecting observed VID/PID pairs** into the table; every pair should
   carry a comment naming the device it was observed on. **Convention
   established** (2026-12): the rule is written on the Qualcomm and MTK PID
   tables, pairs only get a device name when observed live by this project
   (never guessed from forum posts), and the first annotated pair is
   `0e8d:201c` — TECNO SPARK 8, normal-boot ADB composite. New observations
   land as comments on the table entry, not as new pairs.
5. **Add a descriptor-quirk table** only when a real device demands it — not
   speculatively.

## 6. Conclusion

Detection is comprehensive for the transports FlashPilot implements. The
remaining work is error-path polish (reset-and-retry, ambiguous bus), not new
protocol coverage; the permission path is closed end to end.
