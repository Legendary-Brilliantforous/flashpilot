# Rockchip MaskROM / loader engine

Status: **engine + CLI implemented, no hardware verification yet.** Everything
below is exercised by unit tests only. Treat any write on a real device as
unverified until it has been run on a known-good unit.

## Why Rockchip is not MediaTek

| MediaTek | Rockchip |
|---|---|
| BROM (`0e8d:0003`) | MaskROM (`2207:11xx`) |
| Preloader (`0e8d:2000`), a flash partition | Loader (`2207:3xxx`), **host-supplied**, never stored |
| DA upload over an exploit chain | Vendor request `0x0471` (DDR) + `0x0472` (usbplug) |
| Scatter file | `parameter.txt` (`mtdparts=` list) |

There is no "enter preloader" state to boot into. The device sits in MaskROM
(held by a recovery/maskrom key or a shorted eMMC clock/data line), the host
pushes DDR init and usbplug, and the device re-enumerates as a loader. No auth
check exists to bypass: MaskROM accepts any well-formed stage, which is why
fused/secure-boot parts are the exception rather than the rule.

## Protocol (implemented in `src/rockchip.rs`)

- CBW 31 bytes (`USBC`) / optional data / CSW 13 bytes (`USBS`).
  Tag is big-endian, transfer length little-endian, CDB address and length
  big-endian.
- Commands used: `TEST_UNIT_READY` 0x00, `READ_FLASH_ID` 0x01, `READ_LBA` 0x14,
  `WRITE_LBA` 0x15, `READ_FLASH_INFO` 0x1A, `READ_CHIP_INFO` 0x1B,
  `ERASE_LBA` 0x25, `READ_CAPABILITY` 0xAA, `DEVICE_RESET` 0xFF.
- Boot-stage upload: `bmRequestType=0x40`, `bRequest=0x0C`, `wIndex=0x0471` or
  `0x0472`, payload chunked at 4096 bytes with a CRC-CCITT (poly 0x1021,
  init 0xFFFF) appended. The ROM pads to the 4 KiB boundary in two special
  cases (4094 → trailing zero-length packet, 4095 → one pad byte), replicated
  exactly from `RKU_DeviceRequest`.
- LBA transfers are chunked at 1024 sectors (512 KiB) per command.

## Payloads

`payloads/rockchip/<soc>/` holds the DDR init and usbplug blobs, taken from
`rockchip-linux/rkbin` with provenance in `payloads/rockchip/README.md`.
Resolution requires **both** blobs in one directory and never guesses between
two DDR images: a wrong DDR part trains nothing and the device simply never
enumerates.

## Commands

```
rk-detect                      list 2207 devices, stage inferred from the PID
rk-info <t>                    chip, flash id, sectors, capabilities
rk-load <t> <soc>              MaskROM: upload bundled DDR + usbplug
rk-upload <t> <ddr> <usbplug>  MaskROM: explicit images
rk-payloads                    bundled payload inventory
rk-parts <t> <parameter.txt>   resolve the table against the device geometry
rk-read <t> <sector> <count> <out>
rk-write <t> <sector> <file> "I UNDERSTAND"
rk-erase <t> <sector> <count> "I UNDERSTAND"
rk-dump-part <t> <parameter.txt> <part> <out>
rk-erase-part <t> <parameter.txt> <part> "I UNDERSTAND"
rk-frp <t> <parameter.txt> <backup_dir> "I UNDERSTAND"
rk-adb-enable <t> <parameter.txt> <out_dir>
rk-reset <t> <normal|maskrom|poweroff|msc|disconnect>
```

## FRP and ADB — what actually happens

- **FRP** is an Android framework feature, not silicon. The flag lives in the
  persistent data block at the end of `persist`; the account/lock state lives
  in `userdata`. `rk-frp` backs up `persist`, then erases `userdata` and
  `persist`. On a TV box or a vendor-locked tablet the "lock" is usually an
  MDM/anti-theft app inside `system`/`vendor` instead — erasing `persist` plus
  `userdata` will not remove that, and no chipset-level tool can.
- **ADB** has no enable packet. Turning it on means patching the boot ramdisk
  (`ro.adb.secure=0`, `persist.sys.usb.config=adb`, `ro.debuggable=1`) and
  writing `boot` back. `rk-adb-enable` performs the dump and prints the patch
  recipe; the write-back is deliberately manual in this slice.

## Safety

- Every destructive entry point requires the exact phrase `I UNDERSTAND`.
- Erase ranges are always resolved from the device's own `parameter.txt` and
  the loader-reported sector count, never from a bare user-supplied number.
- Reads and writes are bounds-checked against the loader's reported geometry.
- `persist` is backed up before `rk-frp` erases anything.

## Hardware notes

- 2026-12-02: an InCar `M10_R04` (`2207:0007`, serial `B10K944BD015983`) was
  attached in normal Android/MTP mode (interface class 6). `rk-detect` reports
  `stage: "android"` and `rk-info`/`rk-load` refuse immediately with the
  MaskROM instructions instead of timing out. No MaskROM/loader session has
  been run yet, so upload/read/write remain unverified on hardware.

## Not done yet

- Partition-level flash from an `update.img` / per-partition images with
  verify-after-write (the MTK engine has this; Rockchip does not).
- `MiniLoaderAll.bin` container parsing — the separate DDR + usbplug pair is
  accepted instead, which is what `boot_merger` merges anyway.
- SPI-NOR / SD targets (`SWITCH_STORAGE` / `GET_STORAGE_MEDIA`).
- ~~GUI transport mode (`Rockchip`) and flow registration~~ — **done
  (2026-12)**: five flows registered in the `Rockchip` mode
  (`rk_detect`, `rk_info`, `rk_payloads`, `rk_parts`, `rk_frp`), the device
  page shows the matching action groups, and `rk_frp` refuses without the
  typed confirmation and the engine's own MaskROM-stage gate. The refusal
  paths are exercised live (no Rockchip device attached → honest
  `count: 0` detect; `rk_frp` without confirmation → refusal before the
  parameter file is even read); MaskROM write sessions remain
  hardware-unverified until a `2207:xxx` board is available.
- Secure-boot parts: only Rockchip-signed loaders are accepted by the ROM.
