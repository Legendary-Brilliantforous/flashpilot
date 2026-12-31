# mdm/ — Mobile Device Management + KnoxGuard
MDM unlock, KG/RMM, Knox warranty.

Sources: Rust flows (`src/flows.rs` registry, `flow-run` CLI): `mdm_qr`, `mdm_diagnostics`, `mdm_server_detect`, `mdm_unlock*`, `knox_check` / `knox_bypass` / `knox_server_bypass`
Rust: AT+KSTRINGB / KGLOCK paths in src/at.rs
Server flows: `server_flows.md` — read-only MDM server detection and the EXPERIMENTAL Moto-M-compatible Knox server bypass (config env vars, typed-phrase confirm, dry-run).
QR generator output: `mdm_qr/` (repo root)
(Retired: `python/core/knox.py`; `python/core/flows/mdm.py` was planned but never shipped — the MDM logic lives in the Rust flows.)

Structure:
```
mdm/
  devices/  — all brands EXCEPT apple (apple MDM lives under apple/mdm/)
    samsung/   — Samsung Knox MDM / KG (A-series)
    tecno/ infinix/ itel/ xiaomi/ oppo/ realme/ oneplus/ vivo/ huawei/ motorola/ nokia/ tcl_zte/ lg/ asus_sharp
    ...        — mirror of frp/devices minus apple
```

MTK low-level entry for MDM-locked phones: `mtk_payloads.md` — the `Wait for
BROM (VCOM)` button (poll-only, never crash-to-BROM) and the per-SoC payload
picker with compatibility listing (`mtk-payload-list` + `python/gui/mtk_payloads.py`).
A wrong payload can brick the device — read the safety note there first.

Will host: mdm.py splits + mdm_qr generation.
Note: apple MDM is under top-level `apple/mdm/` not here.
