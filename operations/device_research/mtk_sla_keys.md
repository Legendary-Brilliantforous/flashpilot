# MediaTek BROM SLA keys — provenance and liability audit

Scope: the 36 RSA key pairs compiled into `src/mtk_sla_keys.rs` and used by
`BromSession::handle_sla` to answer the BROM's `0xE3` SLA challenge.
No protocol behaviour changes are proposed here; this document records where
the key material came from, what cannot be traced, and the policy the project
follows when shipping it.

## 1. Where the keys come from

All 36 `d`/`n`/`e` triples were compared byte-for-byte against
[`bkerler/mtkclient`](https://github.com/bkerler/mtkclient)
`mtkclient/Library/Auth/sla_keys.py` (`brom_sla_keys`, GPLv3, B. Kerler):

- 36/36 keys present, 36/36 values identical (no drift, no invented entries).
- Upstream also records a `vendor` and optional DA codes per key. The previous
  copy dropped both; they are restored here so the corpus is auditable.
- mtkclient keeps a second, separate `da_sla_keys` list (8 entries: Tecno,
  KaiOS, Rowan, IOT, `CodeSigKey`, `SecureROSigKey`, Moto G24, Xiaomi). That
  list is for DA/dealer auth, not the BROM `0xE3` path, so it is deliberately
  out of scope here.
- Two moduli appear twice under different codenames upstream
  (`MTK_U91`/`MPK_U91`, `MPK_U7_1`/`MTK_B82`); both copies are kept so the
  corpus stays an exact mirror of upstream.

Corpus identity: `sha256(name:d:n ...)` =
`b8aadf41dcee51e1f6c39384df2bd80868ab53a1bdf334998a8f58ec452a5010`
(pinned in `corpus_fingerprint_is_pinned`, so any edit or addition fails the
test until the audit is updated).

## 2. Per-key provenance

`artifact` = the key is traceable to a named vendor file or tool symbol.
`codename` = only a vendor codename is recorded; the artifact is unknown.

| Key | Vendor | DA codes | Provenance | Bits |
|---|---|---|---|---|
| `IMG_AUTH_KEY.ini` | Generic | — | artifact | 1024 |
| `ROWAN / 0_2048_key.pem / CHIP_TEST_KEY.ini / lk/files/pbp/keys/toolauth/sla_prvk.pem` | Generic | — | artifact | 2048 |
| `SetRsaKey in libsla_challenge.so, secure_chip_tools/keys/toolauth/sla_prvk.pem V5` | Generic | — | artifact | 2048 |
| `bootloader/preloader/platform/mt6781/flash/custom/oemkey.h V6` | Generic | — | artifact | 2048 |
| `MTK_U91` | Alcatel | — | codename | 1024 |
| `MTK_OTMINI` | Alcatel | — | codename | 1024 |
| `ST513` | Alcatel | — | codename | 1024 |
| `MPK_U7` | Alcatel | — | codename | 1024 |
| `MTK_U8` | Alcatel | — | codename | 1024 |
| `MPK_U91` | Alcatel | — | codename | 1024 |
| `MTK_6577_HUIZHOU` | Alcatel | 0x6577 | codename | 2048 |
| `MTK_S_2019` | Alcatel | — | codename | 2048 |
| `MTK_6577_SHENZHEN` | Alcatel | 0x6577 | codename | 2048 |
| `MTK_S_2022` | Alcatel | — | codename | 2048 |
| `MTK_B3G` | Alcatel | — | codename | 1024 |
| `MTK_E8` | Alcatel | — | codename | 1024 |
| `MTK_C3G` | Alcatel | — | codename | 1024 |
| `MTK_K6` | Alcatel | — | codename | 1024 |
| `OPK_VLE5` | Alcatel | — | codename | 1024 |
| `OPK_U7_1` | Alcatel | — | codename | 1024 |
| `MPK_U7_1` | Alcatel | — | codename | 1024 |
| `MTK_S_AT_META` | Alcatel | — | codename | 2048 |
| `MTK_B7` | Alcatel | — | codename | 1024 |
| `MTK_BACHATA` | Alcatel | — | codename | 1024 |
| `MPK_VLE5` | Alcatel | — | codename | 1024 |
| `MTK_C7` | Alcatel | — | codename | 1024 |
| `MTK_MARTELL` | Alcatel | — | codename | 2048 |
| `OPK_U7` | Alcatel | — | codename | 1024 |
| `MTK_S_2020` | Alcatel | — | codename | 2048 |
| `MTK_U82` | Alcatel | — | codename | 1024 |
| `MTK_JADE` | Alcatel | — | codename | 1024 |
| `MTK_B82` | Alcatel | — | codename | 1024 |
| `MTK_S_2021` | Alcatel | — | codename | 2048 |
| `MTK_MINIQ2` | Alcatel | — | codename | 1024 |
| `MTK_HIGHWAY` | Alcatel | — | codename | 1024 |
| `G13` | Motorola | — | codename | 2048 |

Split: **4 artifact-sourced**, **32 codename-only** (31 tagged `Alcatel`,
1 `Motorola`). Two of the codename keys (`MTK_6577_HUIZHOU`,
`MTK_6577_SHENZHEN`) carry the MT6577 DA code; none of the others declare one.

## 3. What "cannot be sourced" means

A codename key is not fake: it is the same RSA pair mtkclient ships and it
unlocks real devices. What is missing is a chain to the vendor artifact it came
from — mtkclient records only a codename, so the project cannot independently
verify origin, exclusivity, or whether the key is still valid on a given unit.

That is a traceability gap, not evidence of fabrication, and it is why the keys
are **not removed**: BROM SLA has no fallback. A locked preloader/DA upload on
an affected SoC either gets a signature from one of these keys or fails.

## 4. Legal exposure

- **Upstream licence.** mtkclient is GPLv3. The key material is data, not code,
  but the selection/compilation came from a GPLv3 repository. FlashPilot is MIT;
  the corpus is therefore treated as **GPLv3-attributed data**, not relicensed.
  The attribution lives in the module header, `payloads/mtk/README.md` and
  `root/tools/mtk/README.md`. Anyone redistributing a modified corpus keeps the
  GPLv3 notice with it.
- **Vendor IP.** These are MediaTek/ODM RSA private keys that leaked through
  firmware and tools. Distributing them may breach MediaTek or ODM terms; it is
  not a copyright claim the project can settle. They are already published by
  multiple open-source flashing projects, which is what makes the corpus
  reproducible.
- **Use.** Possessing/using the keys to service a device you own or are
  authorised to service is the intended case. Using them to bypass security on
  a device you do not own may be illegal in your jurisdiction. The project's
  safety policy (`.opencode/skills/flashpilot-safety`) applies.
- **No warranty.** No key is guaranteed to work on any specific unit; success
  depends on the BROM accepting the signature.

## 5. Policy

1. **Default (`all`)** — `handle_sla` tries every bundled key in upstream order,
   starting with the generic `IMG_AUTH_KEY.ini`. This preserves mtkclient
   behaviour and the widest device support.
2. **Conservative (`sourced`)** — set `MTK_SLA_KEY_POLICY=sourced` (aliases
   `artifact`, `strict`) to try only the four artifact-sourced keys. Fewer
   devices unlock; nothing is invented, and operators who cannot accept the
   codename-only keys stay inside the traceable set.
3. **No silent edits** — key values/names are pinned by the corpus fingerprint
   test and each key has its own SHA-256 fingerprint. Changing the corpus
   requires updating this document in the same commit.
4. **Audit surface** — `flashpilot-bridge mtk-sla-keys` prints the inventory as
   JSON (name, vendor, DA codes, provenance, bits, per-key fingerprint, corpus
   fingerprint, active policy) with no device attached.

## 6. Follow-ups

- If an ODM artifact for a codename key is ever identified, flip its
  `provenance` to `Artifact` and record the artifact in this table.
- If MediaTek/ODM counsel requires removal, the `sourced` policy is the
  supported subset to keep; the rest can be dropped from `BROM_SLA_KEYS`
  without touching the SLA protocol itself.
