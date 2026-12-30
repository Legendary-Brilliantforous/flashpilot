# MTK BROM wait + payload selector (MTK page)

Two controls on the MediaTek tools page make BROM work less blind:

## Wait for BROM (VCOM)

Next to `Detect MediaTek`. Clicking it polls `mtk-detect` in a worker until a
device whose boot stage is `brom` (`0e8d:0003`) appears or a 180 s timeout
expires.

* It never calls crash-to-BROM and never runs a payload — it only watches the bus.
* On success the status + console show `0e8d:<pid>`, the stage, `bus/addr` and
  the chip name when the handshake reports one.
* Samsung MTK phones enumerate as `0e8d:0003` (BROM) / `0e8d:2000`
  (preloader) — **not** under the Samsung VID `04e8` (that PID `685c` is a
  normal-boot MTP interface). The timeout status spells this out.

## Payload set (BROM / VCOM)

A panel under `COMBINATION FLASH` that lists every bundled per-SoC payload
from the Rust exploit chip table (`mtk-payload-list`: `file`, `chip`,
`hwcode`, `available`, `path`). Generic stage blobs (stage1 / loader /
patcher / dump) are internal and are never listed.

* `mtk_payload_combo` — `mt6763_payload.bin — MT6763 — N model(s)` style
  labels, plus a final `Custom payload file…` entry that opens a file dialog
  into the read-only `mtk_payload_path` field.
* `mtk_payload_models` — the device models whose chip the payload targets,
  matched from `supported_devices.json` by explicit chip tokens (`MT6768`,
  `Helio G85`, `Dimensity 700`, …). Unknown chip text matches nothing; a
  custom payload shows `compatibility unknown; verify before sending.`
* The path field is authoritative for the send: selecting `Browse...` while a
  bundled row is still selected sends that picked file as a **custom**
  payload, not the bundled blob. The confirm overlay then treats the
  payload as compatibility-unknown.
* `Send payload (BROM)` requires a payload path and an authorized BROM-stage
  device (no toast-past: with no BROM device it toasts and does nothing — it
  never crashes the phone into BROM itself). Sending goes through the
  confirmation overlay, which warns loudly when the payload chip does not
  match the detected device hw code (continuing is still possible).

## Safety

**A wrong payload can hard-brick the device.** A payload executes on the
BootROM; sending the blob built for a different SoC (or an arbitrary custom
file) is unchecked by the device. Always read the compatibility list against
the phone model before confirming, and prefer the bundled payload that
matches the detected hw code.

Bridge plumbing: `mtk-payload-list` (`src/mtk_exploit.rs` `payload_list_json`,
dispatched in `src/main.rs`), wrapped by `python/core/bridge.py
mtk_payload_list()`, enriched by `python/gui/mtk_payloads.py` and rendered on
`python/gui/pages/mtk.py`.
