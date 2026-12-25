# Rockchip boot payloads

These files are the official Rockchip mask-ROM download payloads from the
[`rockchip-linux/rkbin`](https://github.com/rockchip-linux/rkbin) repository
(branch `master`). They are aggregated here so `flashpilot-bridge` can resolve
and upload them at runtime when a device is sitting in Rockchip mask-ROM
("MASKROM"/loader) mode and no DDR has been trained yet.

Every blob below was fetched from
`https://raw.githubusercontent.com/rockchip-linux/rkbin/master/bin/<dir>/<file>`
and kept under its original upstream filename.

## What the blobs are

A Rockchip SoC in mask-ROM mode has no DRAM and runs only the tiny ROM stub.
Two separate payloads are needed before anything can be read or written:

* **DDR init binary** (`*_ddr_*.bin`) — a position-independent code blob the ROM
  copies into SRAM and executes to initialise the DRAM controller and train the
  DRAM. Once it returns, DRAM is usable.
* **usbplug** (`*_usbplug_*.bin`) — the USB download/loader firmware. The ROM
  uploads it after DDR is up; it is what actually speaks the Rockchip loader
  protocol (`0x471`/`0x472` download, `0x30` run, `0x34` read LBA, `0x35`
  write LBA, ...) and what `rkdeveloptool`/`upgrade_tool` talk to.

They are separate because they are two independent stages with different
requirements: DDR init must run with no DRAM available and is tiny, SoC- and
board-specific code, whereas usbplug is a full firmware image that runs from
DRAM and is shared by many boards of the same SoC family (`rk356x`, `rk33`...).

Both are raw Rockchip loader blobs, not ELF: a DDR init starts with the SoC
tag (`RK32`/`RK33`/`RK35`) or a bare ARM/AArch64 branch instruction, and a
usbplug is normally an `RSAK`-tagged signed image. The resolver performs a
lightweight sanity check (magic/format tag plus a minimum size) so that an
HTML error page or truncated download is never handed to a device.

## Why the DDR blob must match the SoC *and* the DDR part

The DDR init binary embeds the DRAM controller register sequences, PHY training
algorithm, and the frequencies it is compiled for. It is not a generic driver:
the same SoC with a different memory population needs a different blob, which
is why upstream ships e.g. `rk3566_ddr_1056MHz_v1.26.bin`,
`rk3566_ddr_920MHz_v1.26.bin`, and `rk3566_ddr_1056MHz_ultra_v1.26.bin`, and why
RK3588 blobs encode both LPDDR4 and LPDDR5 frequencies in the name
(`rk3588_ddr_lp4_2112MHz_lp5_2400MHz_v1.24.bin`).

A wrong DDR blob does not fail loudly and does not damage anything: the device
simply **never trains DRAM** (the ROM/loader hangs or resets), so every later
step times out. This is the single most common reason a Rockchip download
session "does nothing". Never guess between two candidate DDR blobs — the
resolver in `src/rockchip_payload.rs` refuses to pick one and reports the
candidates instead.

## Contents

| SoC | Upstream path | File |
|-----|---------------|------|
| RK3566 | `bin/rk35/` | `rk3566_ddr_1056MHz_v1.26.bin` |
| RK3566 | `bin/rk35/` | `rk356x_usbplug_v1.17.bin` |
| RK3568 | `bin/rk35/` | `rk3568_ddr_1056MHz_v1.26.bin` |
| RK3568 | `bin/rk35/` | `rk356x_usbplug_v1.17.bin` |
| RK3588 | `bin/rk35/` | `rk3588_ddr_lp4_2112MHz_lp5_2400MHz_v1.24.bin` |
| RK3588 | `bin/rk35/` | `rk3588_usbplug_v1.11.bin` |
| RK3399 | `bin/rk33/` | `rk3399_ddr_933MHz_v1.30.bin` |
| RK3399 | `bin/rk33/` | `rk3399_usbplug_v1.30.bin` |
| RK3326 | `bin/rk33/` | `rk3326_ddr_333MHz_v2.12.bin` |
| RK3326 | `bin/rk33/` | `rk3326_usbplug_v1.42.bin` |
| RK3288 | `bin/rk32/` | `rk3288_ddr_400MHz_v1.12.bin` |
| RK3288 | `bin/rk32/` | `rk3288_usbplug_v2.63.bin` |

RK3566 and RK3568 share the same `rk356x_usbplug` (identical upstream file),
but their DDR init blobs differ.

## Why `MiniLoaderAll.bin` is not bundled

Upstream also ships pre-merged `MiniLoaderAll.bin` containers, produced by
Rockchip's `boot_merger`: it concatenates the DDR init blob and the usbplug
(and, for some SoCs, an MCU/OP-TEE snippet) with a small table of load
addresses. FlashPilot does not need that container — it sends the two blobs
itself, which is exactly what `boot_merger` merges:

* DDR init blob → vendor request **`0x471`** (download to SRAM, then run)
* usbplug → vendor request **`0x472`** (download to DRAM)

Having the two pieces separately is what allows `src/rockchip_payload.rs` to
validate each one and to report which stage a device is stuck in.

## Redistribution terms

`rkbin` is **not** GPL/open-source-clean; it ships under a Rockchip EULA-style
licence. The full upstream text is at
<https://raw.githubusercontent.com/rockchip-linux/rkbin/master/LICENSE>:

> Copyright © 2017-2023, Rockchip Electronics Co., Ltd. All rights reserved.
>
> Rockchip hereby grants to you a non-exclusive license (a) to use, copy,
> distribute the Software; (b) to modify any source code as part of Software (if
> any) and sublicense, distribute such modifications.
> Except as expressly authorized by Rockchip in writing, you may NOT:
> (a) decompile, reverse-engineer, disassemble, or attempt to derive any source
> code from the Software;
> (b) remove or obscure any copyright, patent, or trademark statement or notices
> contained in the Software.

(the rest of the upstream file is the usual "AS IS", no-warranty and
no-liability disclaimer, plus the same restrictions in capitals when the
software is obtained through download.)

Consequences for this directory:

* Redistribution is permitted **only** as unmodified, complete blobs with all
  notices intact — which is why the upstream filenames and this notice are
  kept. Do not patch, repack or re-name these files.
* The `flashpilot-bridge` crate itself is MIT-licensed. These payload binaries
  are **separate works**: they are neither compiled into nor linked with the
  crate. They are shipped as standalone data files and uploaded as opaque blobs
  at runtime.
* None of the files here is activation-gated, licence-keyed, or encrypted; they
  are the same bytes anyone gets from `rkbin`.

## Runtime lookup order

`flashpilot_bridge::rockchip_payload::resolve(soc)` searches, most specific
first:

1. `$FLASHPILOT_ROCKCHIP_DIR/<soc>/`
2. `<directory of the executable>/payloads/rockchip/<soc>/`
3. `/usr/share/flashpilot/payloads/rockchip/<soc>/` and, if present,
   `/usr/share/flashpilot/root/tools/rockchip/<soc>/`
4. `<crate source>/payloads/rockchip/<soc>/` (development builds only)

Each directory is also tried without the `<soc>` level, so a flat directory of
`rk3566_ddr_*.bin` / `rk356x_usbplug_*.bin` files works as well. Set
`FLASHPILOT_ROCKCHIP_DIR` to point at your own `rkbin` checkout if you prefer
not to use the bundled copies.
