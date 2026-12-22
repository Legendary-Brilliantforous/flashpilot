# Research bench — engineering spec (target: v2.0.0)

Status: **plan**. Implementation starts after this spec is approved; the whole
system ships together in **v2.0.0**. Nothing here is part of 1.2.x.

Owner: engineering. Last updated 2026-12.

Companion docs:
- `engineer_finding_gui.md` — GUI specification ("Engineer Finding")
- `feature_logic_matrix.md` — current engine capability register
- `mtk_gap_analysis.md`, `mtk_sla_keys.md`, `spd_and_other_engines_gap.md`,
  `rockchip_engine.md` — technique/coverage sources

---

## 1. Goal

Give engineers a bench that turns a connected device into **evidence**: what
bootloader stage it is in, which protections are active, which unlock / read /
extraction techniques apply, and what actually happened when a technique was
tried. Findings become flow fixes, register rows, and GitHub issues.

The bench **diagnoses and records**. It does not auto-exploit.

## 2. Non-goals

- No autonomous exploit discovery. AI ranks hypotheses; humans decide.
- No new exploit implementation is created by this work. Techniques point at
  existing gated flows.
- No cloud service, no database. Sessions are local JSON files.
- No Windows/macOS USB capture in v2.0.0 (Linux `usbmon` only; see §8.1).
- No public zero-day disclosure workflow: crash/re-enum anomalies go through the
  private channel in `SECURITY.md`, never a public issue.

## 3. Why it lives in this repo

The loop is *device → evidence → code*, and all four parts already live here:
engines, device catalogue, safety gates, and the flows that perform writes. A
separate repo would duplicate the engines and still submit changes back here.
A private corpus, if ever needed, can consume this bench's JSON export.

## 4. Glossary

| Term | Meaning |
|---|---|
| **Target** | Connected device, keyed by `python/core/devices.device_key()` (`adb:<serial>`, `usb:<port_numbers>`, fallback `usb:<vid:pid>@<bus>:<addr>`), never "the" device. |
| **Probe** | One read-only check returning evidence. |
| **Technique** | Catalogued method with preconditions + a gated flow. |
| **Finding** | Probe result + verdict + matched techniques + notes. |
| **Session** | Target + probes + findings + notes + trace refs. |
| **Trace** | Timestamped USB/protocol event stream. |
| **Campaign** | A bounded fuzz run against one protocol. |
| **Hypothesis** | AI-produced, evidence-linked candidate explanation. |

## 5. Architecture

```
┌──────────────────────────────────────────────────────────────────┐
│ GUI — "Engineer Finding" (python/gui/pages/lab.py)               │
│ Target · Posture · Findings · Techniques · Trace · Fuzz ·        │
│ Analyst · Submit                                                 │
└───────────────▲──────────────────────────────┬───────────────────┘
                │ JSON (stdout)                │ JSON (stdin/stdout)
┌───────────────┴──────────────────────────────▼───────────────────┐
│ Rust bridge                                                      │
│  audit-probe <suite>        read-only probes → ProbeResult[]      │
│  audit-trace <target>       usbmon capture → TraceEvent[]         │
│  audit-fuzz <protocol>      campaign runner → CampaignReport      │
│  (existing) mtk-*, qcom-*, spd-*, odin-*, fastboot-*, rk-*        │
└───────────────▲──────────────────────────────┬───────────────────┘
                │ libusb / usbmon              │
┌───────────────┴──────────────────────────────▼───────────────────┐
│ Device: BROM / preloader / EDL / fastboot / Odin / ADB / SPD / RK │
└──────────────────────────────────────────────────────────────────┘
        │
        ▼
Python layer: session model, technique catalog loader, redaction,
export (.json/.md), GitHub issue prefill, AI analyst (offline).
```

**Boundary rule:** Rust owns device access and returns JSON. Python owns
sessions, export, redaction, AI, and UI. No new flow logic in Python.

## 6. Data contracts

All JSON is versioned (`"schema": 1`). Field names are stable; additions are
backwards-compatible. **Every `target` / `target_key` value is the output of
`python/core/devices.device_key()`** — `adb:<serial>`, `usb:<port_numbers>`, or
the volatile fallback `usb:<vid:pid>@<bus>:<addr>` — never a hand-built
`vid:pid:bus:addr` string. Examples below use `usb:1-2`.

### 6.1 ProbeResult

```json
{
  "schema": 1,
  "probe": "mtk.brom.identity",
  "suite": "mtk",
  "stage": "brom",
  "engine": "mtk",
  "target": "usb:1-2",
  "ts": "2026-12-16T12:04:33Z",
  "verdict": "ok",
  "value": { "hw_code": "0x1209", "brom_ver": "0x05", "bl_ver": "0x01" },
  "evidence": "0xFD -> 12 09 00 00; 0xFF -> 05",
  "duration_ms": 42,
  "error": null
}
```

Probe verdicts: `ok | weak | blocked | unknown | not-applicable | error`.
`ok:false` still returns a result with `verdict: "error"` and `error` text,
never a panic — a missing permission is a finding, not a crash.

### 6.2 SuiteResult

```json
{
  "schema": 1,
  "suite": "mtk",
  "target": "usb:1-2",
  "started": "2026-12-16T12:04:33Z",
  "duration_ms": 120,
  "count": 4,
  "probes": []
}
```

`audit-probe <suite>` prints one `SuiteResult`. With no matching device it
prints `count: 0` and an empty `probes` array (never fabricates a target).

### 6.3 Finding

```json
{
  "schema": 1,
  "id": "f-20261216-001",
  "session": "s-20261216-001",
  "target": { "key": "usb:1-2", "model": "TECNO SPARK 8" },
  "probe": "mtk.brom.identity",
  "verdict": "applicable",
  "evidence": "hw_code 0x1209 in kamakiri2 table",
  "techniques": ["mtk.kamakiri2"],
  "notes": "",
  "created": "2026-12-16T12:04:33Z"
}
```

Finding verdicts: `applicable | blocked | unknown | not-applicable`.
`probe` may be `null` for a manual note finding. Derived from the probe
verdict:

| Probe verdict | Finding verdict |
|---|---|
| `weak` + matched technique | `applicable` |
| `weak` without a matched technique | `unknown` |
| `blocked` | `blocked` |
| `not-applicable` / no technique needed | `not-applicable` |
| `unknown` | `unknown` |

### 6.4 Session

```json
{
  "schema": 1,
  "id": "s-20261216-001",
  "created": "2026-12-16T12:04:33Z",
  "target": { "key": "usb:1-2", "model": "TECNO SPARK 8", "chip": "MTK", "stage": "brom" },
  "probes": [],
  "findings": [],
  "campaigns": [],
  "hypotheses": [],
  "trace": "s-20261216-001.jsonl",
  "notes": ""
}
```

Sessions are stored under the XDG **data** dir —
`${XDG_DATA_HOME:-~/.local/share}/flashpilot/sessions/` — never in the repo.
`trace` is relative to the session file. Export is explicit.

### 6.5 TraceEvent

```json
{
  "schema": 1,
  "seq": 12441,
  "session": "s-20261216-001",
  "target": "usb:1-2",
  "t0": 1734341073.250,
  "t": 4.210,
  "dir": "in",
  "type": "bulk",
  "ep": "0x01",
  "len": 0,
  "head": "",
  "status": "timeout",
  "latency_us": 1000000,
  "stage": "brom",
  "pid": "0x0003",
  "opcode": "0xA0",
  "name": "handshake",
  "anomaly": "timeout"
}
```

- `seq` is the stable evidence id (`trace:<seq>`); `t` is relative to `t0`
  (epoch seconds, absolute) and the session start.
- `opcode` is hex (or `null` when unknown); `name` is the decoder label.
- `head` is capped at **32 bytes** by the usbmon text API. A capture backend
  that supports full payloads (binary usbmon API, or a libusb stderr capture)
  may add `payload_b64` for anomalies only.

Trace files are JSONL (one event per line).

### 6.6 Campaign

```json
{
  "schema": 1,
  "id": "c-20261216-001",
  "session": "s-20261216-001",
  "target_key": "usb:1-2",
  "trace": "c-20261216-001.jsonl",
  "protocol": "mtk.brom",
  "strategy": "grammar",
  "seed": 1234567,
  "max_iters": 10000,
  "max_seconds": 600,
  "max_anomalies": 10,
  "deadline": "2026-12-16T12:14:33Z",
  "oracle": ["disconnect", "reenum", "pid_change", "timeout", "echo_mismatch", "stall", "short_read"],
  "status": "stopped",
  "stopped_by": "bound|operator|device_lost|unrecoverable",
  "recovery_attempts": 0,
  "anomalies": [],
  "started": "2026-12-16T12:04:33Z",
  "ended": "2026-12-16T12:07:11Z"
}
```

A campaign is bound to one `target_key` for its whole life. If the key changes
mid-run (device swapped or re-enumerated as a different stage), the campaign
stops immediately and `stopped_by = "device_lost"`.

**Anomaly** element:

```json
{
  "seq": 12441,
  "label": "timeout",
  "expected": "8-byte reply to 0xFD",
  "observed": "no reply after 1000 ms",
  "seed": 1234567,
  "iteration": 62,
  "bytes_hex": "a0 0a 50 05",
  "device_state": "re-enumerated 0x0e8d:0x2000",
  "repro": "repros/c-20261216-001-iter62.json"
}
```

`repro` files are local-only and never committed (see §13.6).

### 6.7 Hypothesis

```json
{
  "schema": 1,
  "id": "h-001",
  "session": "s-20261216-001",
  "created": "2026-12-16T12:08:00Z",
  "statement": "kamakiri2 preconditions met; RAM RW likely",
  "confidence": "high",
  "evidence": ["f-20261216-001", "trace:12441"],
  "flow_key": "mtk_brom_exploit",
  "experiment": "mtk-exploit kamakiri2",
  "risk": "high",
  "source": "operations/device_research/mtk_gap_analysis.md#42"
}
```

`confidence`: `low | medium | high`. `flow_key` must exist in `flows()`
(or be `null`); `experiment` is a human-readable command string only.

## 7. Probe catalog

Probe IDs are `engine.stage.name`. **Bold** = does not exist yet.

Source column convention — one exact invocation per entry:

- `bridge <command>` — a `src/main.rs` CLI command
- `flow-run <flow_key>` — a flow registered in `src/flows.rs`
- `py <module>.<function>` — a Python helper

### 7.1 Identity (always)

| Probe | Source | Status |
|---|---|---|
| `usb.stage.detect` | `bridge detect`, `bridge detect-all` | wired |
| `host.setup.preflight` | `bridge setup-check` | wired |
| `adb.identity.live` | `py device_info.get_live_identity` | wired |

### 7.2 ADB

| Probe | Source | Status |
|---|---|---|
| `adb.build.props` | `flow-run adb_info` | wired |
| `adb.knox.state` | `flow-run knox_check`, `flow-run kg_state_check` | wired |
| `adb.mdm.state` | `flow-run mdm_diagnostics` | wired |
| `adb.carrier.lock` | `flow-run carrier_lock_status` | wired |
| `adb.root.lock.selinux` | GUI `_adb_triage` (`qt_app.py`) | wired, unstructured — extract to `py device_info.adb_triage` |
| `adb.verifiedboot.state` | `ro.boot.verifiedbootstate`, `ro.boot.flash.locked` | **absent** |
| `adb.verity.state` | `ro.boot.veritymode` | **absent** |
| `adb.selinux.mode` | `getenforce` | **absent** |
| `adb.debuggable` | `ro.debuggable` | **absent** |

### 7.3 Fastboot

| Probe | Source | Status |
|---|---|---|
| `fastboot.getvar.all` | `bridge fastboot-cmd`, `flow-run fastboot_getvar` | wired |
| `fastboot.securestate` | `flow-run fastboot_getvar` | wired |
| `fastboot.oem.commands` | — | **absent** |

### 7.4 Odin / download

| Probe | Source | Status |
|---|---|---|
| `odin.handshake` | `bridge odin-info` | wired |
| `odin.pit` | `bridge odin-pit` | wired |
| `odin.vbmeta.read` | `flow-run odin_vbmeta` (write only) | **absent** (read-only parse) |

### 7.5 MTK

| Probe | Source | Status |
|---|---|---|
| `mtk.stage.detect` | `bridge mtk-detect`, `bridge mtk-detect-extended` | wired |
| `mtk.brom.identity` | `bridge mtk-detect-extended` | wired |
| `mtk.protection.state` | `bridge mtk-bypass` JSON (`sbc/sla/daa`) | wired, **active** — opens a session |
| `mtk.sla.keys` | `bridge mtk-sla-keys` | wired |
| `mtk.payloads` | `bridge mtk-payload-check`, `bridge mtk-preloader-lookup` | wired |
| `mtk.brom.registers` | — | **absent** |
| `mtk.fuse.jtag.rpmb` | — | **absent** |
| `mtk.preloader.auth` | — | **absent** — planned as **active** |

### 7.6 Qualcomm

| Probe | Source | Status |
|---|---|---|
| `qcom.sahara.info` | `bridge qcom-detect`, `bridge qcom-info` | wired |
| `qcom.programmers` | `bridge qcom-payload-check` | wired |
| `qcom.fuse.unlock` | — | **absent** — planned as **active** |

### 7.7 SPD / UNISOC

| Probe | Source | Status |
|---|---|---|
| `spd.identity.security` | `bridge spd-detect`, `bridge spd-info` | wired |
| `spd.spl.applicability` | — | **absent**, hardware-gated — planned as **active** |

### 7.8 Rockchip

| Probe | Source | Status |
|---|---|---|
| `rk.stage.info` | `bridge rk-detect`, `bridge rk-info` | wired |
| `rk.payloads` | `bridge rk-payloads` | wired |
| `rk.parts` | `bridge rk-parts` | wired |

### 7.9 Firmware

| Probe | Source | Status |
|---|---|---|
| `fw.format.detect` | — | **absent** |
| `fw.firmware_hub.download` | `py core/firmware_hub.py` → `firmware-hub-check/details/download <brand>` | wired (Samsung, Transsion, Oplus, Xiaomi, Motorola, Apple — `firmware_sources.md`) |
| `fw.partition.read` | `bridge mtk-read-part`, `bridge qcom-backup`, `flow-run odin_efs_backup`, `bridge spd-backup` | wired |

**Active probes:** a probe that opens a session or may write is classified
`active`, is never part of `All`, and requires a per-probe confirmation through
`experimental.check_gate_strict(feature_id, per_run_acked=True)` (§13). Current
active probes:

| Probe | Why active |
|---|---|
| `mtk.protection.state` | `mtk-bypass` opens a BROM/DA session |
| `mtk.preloader.auth` (new) | may need a handshake/DA exchange |
| `qcom.fuse.unlock` (new) | Sahana/firehose session |
| `spd.spl.applicability` (new) | loader exchange |

Everything else in this catalog is read-only.

## 8. Trace subsystem

### 8.1 Capture

| Source | Tier | Notes |
|---|---|---|
| `usbmon` (Linux) | 0 | Kernel-level, sees all URBs. `debugfs` nodes are root-only; ships a udev rule under `root/` so a `plugdev` member can read them — never requires running FlashPilot as root. Text format caps payload at 32 bytes; binary API + `USBMON_AVAILABLE` preflight. |
| `LIBUSB_DEBUG=4` stderr capture | 0 fallback | Only what FlashPilot itself sends; `rusb` has no debug callback, so this is a stderr parser, not a hook |
| `uhubctl` | 1 | Deterministic power-cycle recovery |
| USB analyzer | 2 | Out of scope for v2.0.0 |
| UART / JTAG | 3 | Out of scope; merge format reserved |

`usbmon` is primary: it observes the device regardless of which process opened
it, so FlashPilot's own sessions and manual `mtkclient` runs both appear.

`usbmon` lines carry `bus:devnum`, not VID:PID. The capture layer resolves
`bus:devnum → sysfs device → vid:pid@bus:addr` and maps that to the pinned
`target_key`; a re-enumeration produces a new `devnum`, which is emitted as a
`reenum` event and triggers the target-key check (§10). Capture is filtered to
the pinned target's `bus:addr` before buffering; other devices on the bus are
discarded, not stored.

**Preflight:** `bridge.setup_check()` gains a `usbmon` field (`available`,
`debugfs_mounted`, `reason`, `fix`), surfaced in the GUI before capture starts.

### 8.2 Decoder

One decoder per protocol, deterministic, unit-tested against golden traces:

- `mtk_brom`: handshake `a0 0a 50 05`, opcodes `0xFD/0xD8/0xFE/0xFF/0xFC/0xE1/0xE7`, DA `0xD7/0xD5`
- `mtk_preloader`: preloader PIDs, crash sequence
- `qcom_sahara` / `qcom_firehose`: hello, read/write, XML
- `fastboot`: `OKAY/FAIL/DATA/INFO`
- `odin`: HID session, PIT
- `spd_bsl`: `BSL_CMD/BSL_REP`
- `rk_maskrom`: `0x471`, `0x300`, etc.

Decoder output is `TraceEvent`. Unknown opcodes are still emitted (`opcode: null`)
so nothing is silently dropped.

### 8.3 State machine / oracle

Per protocol, expected-response table + invariants:

| Signal | Meaning |
|---|---|
| timeout | no reply within protocol budget |
| `echo_mismatch` | handshake complement wrong |
| `stall` | unexpected STALL on a known-good opcode |
| `disconnect` | device left the bus |
| `reenum` | device re-appeared (possibly new PID) |
| `pid_change` | stage transition (expected or crash) |
| `short_read` | fewer bytes than the protocol requires |

An anomaly is `TraceEvent.anomaly` plus a campaign entry.

### 8.4 Storage and volume

- Ring buffer: 100k events in memory for the live view.
- Disk: JSONL, rotated at 64 MB, only while a session/campaign is recording.
- UI refresh is batched (≤ 20 Hz); the capture path never blocks on the GUI.

## 9. Technique catalog

File: `operations/device_research/techniques.json`, validated by a Rust test.

```json
{
  "id": "mtk.kamakiri2",
  "family": "mtk",
  "title": "BROM line-coding overflow (CVE-2020-11152)",
  "preconditions": { "stage": "brom", "hw_code_in_table": true, "sla": "off" },
  "success_signal": "bypass magic + 0xDA RAM read",
  "risk": "high",
  "feature": "mtk_sla_bypass",
  "kind": "cli",
  "flow_key": null,
  "cli": "mtk-exploit <target> kamakiri2",
  "job": "Remove FRP",
  "mode": "MTK BROM",
  "docs": "operations/device_research/mtk_gap_analysis.md#42",
  "status": "wired"
}
```

- `kind`: `"flow"` (has `flow_key` validated against `flows()`) or `"cli"`
  (has `cli`; its first token must be a `src/main.rs` dispatch arm).
- `job` + `mode` are the owning GUI page's flow row, so `Run flow` routes
  through the normal `_run_ops_flow(job, mode, key, label, device_key)` path
  instead of inventing a generic flow runner.
- `feature` names the `EXPERIMENTAL_FEATURES` key / `FLOW_FEATURE_IDS` id that
  gates the action. **Every `high`/`critical` entry must have one**; if the
  action is not yet behind `check_gate_strict`, the entry is
  `status: "ungated"` and the GUI must not offer `Run flow` / `Copy command`
  until it is gated (add the missing `FLOW_FEATURE_IDS` mapping; do not weaken
  the catalog).

Initial entries: `mtk.kamakiri2`, `mtk.brom_exploit`, `mtk.da_auth_bypass`,
`mtk.preloader_crash`, `mtk.sla_bypass`, `mtk.frp_gpt`, `qcom.firehose_frp`,
`qcom.sahara`, `spd.spl_patch`, `odin.vbmeta`, `fastboot.oem_unlock`, `rk.frp`.
Entries whose action does not exist (`spd.spl_patch`) carry `status: "absent"`,
`flow_key: null`, `cli: null`.

**Validator test** fails if: `kind:"flow"` and `flow_key` not in `flows()`;
`kind:"cli"` and `cli` first token not in the CLI dispatch; `docs` path
missing; `risk` not in `{low,medium,high,critical}`; `id` duplicated; a
`high`/`critical` entry lacks `feature` or names a feature not in
`EXPERIMENTAL_FEATURES`/`FLOW_FEATURE_IDS`; `status:"wired"` on an entry whose
target is absent.

**Resolution order** for the shipped file: repo root
(`operations/device_research/techniques.json`) then
`/usr/share/flashpilot/operations/device_research/techniques.json` (the deb
already ships `operations/`, see `packaging/build-deb.sh`).

## 10. Fuzz subsystem

| Component | Spec |
|---|---|
| **Mutator** | Grammar-aware per protocol, but **read-only opcodes only**: each protocol declares an `allowlist` (e.g. BROM identity/get-target-config reads) and a `denylist` of every write/erase/flash/DA-jump opcode (`0xD4`, `0xD5`, `0xD7`, `0xD9`, Firehose `<program>`, fastboot `flash`/`erase`, Odin write, BSL write). Mutation of a read opcode's length/payload/sequence is allowed; emitting a denylisted opcode is a hard abort. Raw byte mutation is restricted to the same allowlist. Deterministic seed, recorded in the campaign. |
| **Allowlist test** | Unit test iterates the mutator over the seed corpus for N iterations and asserts no emitted buffer matches any write opcode; a second test asserts a denylisted opcode in a seed is rejected. |
| **Harness** | Open → send → read with timeout → record. One iteration = one exchange; never retries. |
| **Oracle** | §8.3 signals. A disconnect/re-enum is an anomaly, not a success. |
| **Target pinning** | A campaign requires a pinned `target_key`; start is refused without one. If the enumerated key changes mid-run, stop with `stopped_by = "device_lost"`; never re-open on whatever enumerates next. |
| **Bounds** | `max_iters`, `max_seconds`, `max_anomalies`; stop on first of any. The Rust runner enforces `max_seconds` internally (hard deadline, not a UI timer) and sets a parent-death signal so closing the GUI kills the campaign too. `stopped_by` records the reason. |
| **Recovery** | Operator-approved only: re-enumerate, crash-to-BROM, or `uhubctl` power-cycle — each by name in an audit log, with an identity re-probe before and after. Max **2** recovery attempts per campaign; after that the target marked `unrecoverable` and further campaigns/active probes are disabled for that target for the rest of the session. No automatic recovery loops ever. |
| **Repro** | Anomaly stores exact bytes, timing, device state, and the seed. `audit-fuzz --replay <file>` is **gated exactly like a live campaign** (sacrificial acknowledgement + typed phrase + audit log); a campaign file containing any denylisted opcode refuses to replay. Replay requires the same pinned target identity. |
| **Safety** | Sacrificial-device acknowledgement + typed phrase + `experimental.check_gate_strict` + audit log (research log, `experimental: false`). Emergency stop wired to the global STOP, plus the runner's own deadline. |

## 11. AI analyst

Extends the existing advisor (`python/core/ai/`) with a **research mode**.

| Aspect | Spec |
|---|---|
| Input | Session JSON (probes + findings), trace window, technique catalog, `operations/` docs — always through `redact_session()` (§13.8), including decoded hex/base64 evidence. Never raw device access. |
| Output | `Hypothesis[]` with `flow_key`, evidence refs, confidence, experiment, risk, source. |
| Provider | Offline/local by default; API only with explicit opt-in. Existing `guard.redact` + `redact_session()` run before any network call. |
| Prompt contract | System prompt + structured schema; the model must cite evidence IDs; uncited claims are dropped. |
| Guardrails | `flow_key` must exist in `flows()` (or be `null`); no hypothesis executes anything; every request is written to the research audit log. |
| Evaluation | Fixed fixture set (session + expected hypotheses) run in CI with a **mock provider** (no model installed in `ci.yml`); hallucinated `flow_key` fails the test. |

The AI never judges a crash, never drives the fuzzer, and never runs a flow.

## 12. GUI

Specified in `engineer_finding_gui.md`. Entry point: a **`lab` tool chip**
("Engineer Finding") beside FUS/MTK/Qualcomm/SPD/Advisor.

## 13. Safety and legal

1. **Authorised devices only** — first-run acknowledgement + per-session
   confirmation. Recorded in the **research audit log**
   (`~/.local/share/flashpilot/research_audit.jsonl`), separate from
   `experimental.audit_log` so bench entries do not claim `experimental: true`.
2. **Read-only by default** — read-only probes never write. Probes that open a
   session or write are classified `active` (§7), excluded from `All`, and
   listed in the catalog.
3. **Active probes / campaigns gated per run** — each active probe, fuzz
   campaign, replay, and recovery action calls
   `experimental.check_gate_strict(feature_id, per_run_acked=True)`. One typed
   phrase never authorises a later probe. Reuse the existing per-run ack /
   single-use token plumbing (`per_run_acked_from_ctx`, `token_consume`); do
   not invent a parallel gate. Flow keys gain `FLOW_FEATURE_IDS` entries for
   any high-risk technique that lacks one.
4. **Bench never auto-exploits.** A technique card only opens the existing flow
   page. `Copy command` for `high`/`critical` emits the gated form (with the
   confirmation argument) and is audit-logged as `command_copied`.
5. **No new secrets** — no keys/tokens/recipes added; payload provenance rules
   unchanged.
6. **Disclosure boundary** — the capability matrix (engine/stage/supported and
   which protections are present) may be public. Device-specific unlock
   recipes, unreviewed exploit chains, and crash/re-enum anomaly artefacts stay
   local; anomalies go through the private channel in `SECURITY.md`, not a
   public issue. `device_research.yml` explicitly rejects repro bytes, anomaly
   payloads, serials, and IMEIs.
7. **Fuzzing is sacrificial-device only** — stated in the UI before start, with
   the read-only opcode allowlist, hard deadline, parent-death kill, pinned
   target, bounded recovery, and terminal `unrecoverable` state (§10).
8. **Redaction is artifact-wide** — one `redact_session()` runs before every
   outbound artifact (`.json`, `.md`, issue URL, AI prompt), decodes hex/base64
   evidence before matching, masks the session's known serial/IMEI exactly
   (`_mask_known_serial`), and extends `guard.py` to MAC/IPv6/ICCID/IMEI2.
   `Export raw` exists only as a separate second-gated action.
9. **Capture is scoped** — the usbmon udev rule ships under `root/`; never
   require root. Capture filters to the pinned target's `bus:addr` before
   buffering; other devices on the bus are discarded. Full payloads are stored
   only for that target's anomalies and only when the capture backend supports
   them (binary usbmon API or the `LIBUSB_DEBUG` fallback).

## 14. Developer work breakdown

Module layout follows the repo convention `src/<mod>/mod.rs` (`src/audit/`,
`src/qualcomm/`, `src/usb/`), one owner per file.

| ID | Workstream | Files | Depends on | Acceptance |
|---|---|---|---|---|
| **W1** | Probe engine + audit sink | `src/audit/mod.rs`, `src/audit/probe.rs`, `src/main.rs` (`audit-probe` arm), `python/core/research/audit.py` (research log), `python/core/cancel.py` scope hook | — | `audit-probe identity` / `audit-probe all` emit schema-1 `SuiteResult`; `count: 0` with no device; unit test per probe parser; cancel scope honoured; `cargo check --release` 0 warnings |
| **W2** | Session + redaction | `python/core/research/__init__.py`, `session.py`, `redaction.py`; `python/core/ai/guard.py` patterns; reuse `_mask_known_serial` (`ai/context.py`) | W1 | session round-trip under XDG data dir; `redact_session()` passes json/md/issue/prompt fixtures; hex/base64-decoded serial masked; MAC/IPv6/ICCID/IMEI2 patterns tested |
| **W3** | Technique catalog | `operations/device_research/techniques.json`, `src/audit/techniques.rs`, `python/core/research/techniques.py` | — | validator rejects unknown flow/cli, missing doc, ungated high/critical; 12 seed entries load; repo → `/usr/share/flashpilot/operations` resolution order tested |
| **W4** | Trace capture + decoders | `src/audit/trace.rs`, `src/audit/usbmon.rs`, `src/audit/decoders/*`, `root/` udev rule, `python/core/bridge.py` setup_check `usbmon` field | W1 | golden fixtures decode; sysfs `devnum → vid:pid` map; re-enum event; live capture on TECNO; offscreen 100k-event test: no event-loop tick > 100 ms, p95 < 50 ms |
| **W5** | Fuzz engine + replay | `src/audit/fuzz/mod.rs`, `mutate.rs`, `oracle.rs`, `replay.rs` | W4 | allowlist test emits no write opcode over 10k iterations; denylisted seed rejected; hard deadline + parent-death kill; pinned target required; bounded recovery → `unrecoverable`; deterministic replay; gated replay refusal |
| **W6** | AI analyst | `python/core/ai/research.py`, `tests/fixtures/ai_hypotheses.json` | W2, W3 | mock-provider tests: cited hypotheses only, unknown `flow_key` rejected, prompt redaction verified, audit entry written |
| **W7a** | GUI shell (mock contracts) | `python/gui/pages/lab.py`, `pages/__init__.py` export, `python/gui/widgets/lab.py` (vertical tab rail, virtualised trace model/view, verdict badge, master-detail pane, gate dialog), `qt_app.py` registration points, `i18n/json/*.json` | W2, W3 | page opens with no device; all eight tabs render mock JSON; empty/error states; offscreen virtualised-table test |
| **W7b** | GUI live wiring + settings | `python/core/bridge.py` wrappers (`audit_probe`/`audit_trace`/`audit_fuzz`/cancel), `qt_app.py` STOP + jobs registration, `python/gui/pages/settings.py` (usbmon preflight, API opt-in, session dir) | W4, W5, W6, W7a | STOP cancels probes/trace/fuzz through `cancel.py`; multi-job STOP picker matches existing behaviour; settings persist |
| **W8** | Feedback | `.github/ISSUE_TEMPLATE/device_research.yml`, issue-prefill helper, `SECURITY.md` pointer for anomalies | W2 | URL ≤ 8 kB; template fields per §14.2; raw bytes/serial/IMEI rejected; anomaly path routes to `SECURITY.md` |
| **W9** | Docs/CI/i18n | `research_bench.md`, `engineer_finding_gui.md`, `tests/test_research_*.py`, all 11 i18n catalogs | all | docs match shipped behaviour; targeted pytest; `cargo test`; `cargo check --release` 0 warnings; CI already runs both suites (no new job; add fixture paths only if needed) |

**Registration checklist for the chip** (`lab`): import in `qt_app.py`, mixin in
the `FlashPilotWindow` bases, `tools` tuple, `hub_builders`, and add `"lab"` to
the tool-section whitelist in `_apply_tool_relevance` (otherwise the page grays
out every engine chip while open). `theme.py` gets no new colours.

**Parallelisation:** W1 + W3 start first (no dependencies). W2 + W4 after W1.
W7a and W6 after W2 + W3 (mock contracts). W5 after W4. W7b after W4 + W5 + W6.
W8 after W2. W9 continuous.

### 14.1 Starter tickets (good first issues)

1. `audit-probe identity` → `SuiteResult` with 3 probes (no device → `count: 0`).
2. ADB verified-boot/selinux/debuggable probe parsers + unit tests.
3. `techniques.json` seed + validator test (12 entries).
4. `redact_session()` + redaction fixture tests (json/md/issue/prompt).
5. Vertical tab rail widget (elide/wrap, keyboard nav).
6. Virtualised trace table model (100k rows, offscreen test).
7. `device_research.yml` template + field validation test.
8. usbmon udev rule + `setup_check` `usbmon` preflight field.

### 14.2 `device_research.yml` required fields

`bench_version` (bridge `--version` + git rev), `session_schema`, `brand`,
`model`, `chip/SoC`, `engine`, `stage`, `vid:pid` + `bus:addr`, `probe_id`,
`suite`, `verdict`, `evidence` (redacted), `expected vs observed`,
`anomaly_label` + event `seq` (**no raw bytes**), `technique_id` + `flow_key`
(if any), `android/build/security_patch`, `campaign` block when fuzzing (`id`,
`protocol`, `strategy`, `seed`, `max_iters`, `status`, anomaly count),
`device_state_now` (works/bootloop/dead + recovery attempted),
`redacted_md_attached`, `redaction_confirmed`, `ownership_confirmed`,
`public_disclosure_consent`, `os/distro` + `usbmon available`, labels
`device-research` + engine + stage. No full serial or IMEI — last 4 only.
Crash/re-enum anomalies are rejected here and routed to `SECURITY.md`.

## 15. Testing strategy

- **Rust:** unit tests for probes, decoders, oracle, mutator allowlist,
  catalog validator, JSON schema round-trip. `cargo test` (full Rust suite
  allowed).
- **Python:** targeted files only (`tests/test_research_*.py`); never the full
  suite on this machine (CI runs it).
- **Live refusal tests:** no device → `count: 0`; active probe without phrase →
  refusal; fuzz/replay without acknowledgement → refusal; high-risk
  `Copy command` without gate → refusal.
- **Golden traces:** fixed byte fixtures per protocol at
  `tests/fixtures/traces/*.jsonl`, loaded via
  `env!("CARGO_MANIFEST_DIR")/tests/fixtures/traces` (subdirectory, no pytest
  conftest; no real serials/IMEIs).
- **Performance thresholds:** offscreen Qt test feeds 100k trace rows; passes
  when no event-loop tick exceeds 100 ms and p95 stays under 50 ms. Fuzz
  determinism is asserted by two runs with the same seed producing identical
  byte sequences (no hardware needed).
- **AI evaluation:** mock provider fixture; no model installed in `ci.yml`.
- **No hardware in CI:** live tests are manual and documented in the PR.

## 16. Milestones to v2.0.0

| Milestone | Content | Exit criteria |
|---|---|---|
| **M0** | These specs | approved |
| **M1** | W1 + W2 + W3 — CLI bench | read-only suite + session export works on TECNO |
| **M2** | W7a GUI shell on mock contracts | eight tabs render; no-device empty state |
| **M3** | W4 trace + W7b trace wiring | golden decode; live timeline at 100k events |
| **M4** | W6 AI analyst + W7b analyst wiring | cited hypotheses, offline + mock CI |
| **M5** | W5 fuzz + replay + W7b fuzz wiring | bounded, replayable, gated |
| **M6** | W8 + W9, polish, docs | v2.0.0 release gate |

## 17. Risks

| Risk | Mitigation |
|---|---|
| Fuzzing bricks devices | sacrificial-device gate, read-only opcode allowlist, bounded campaigns, operator recovery only, max 2 recoveries → `unrecoverable` |
| Orphan campaign after GUI close | Rust hard deadline + parent-death signal; `stopped_by` recorded |
| Recovery click-loop | 2-attempt cap + identity re-probe + terminal `unrecoverable` |
| AI hallucination | evidence-citation requirement, `flow_key` validation, mock fixture CI, no execution |
| Redaction leak | single `redact_session()` for all artifacts, hex/base64 decode, known-value masking, fixture tests |
| usbmon permissions/portability | udev rule under `root/` (no root run), `usbmon` preflight field, debugfs mount check, `LIBUSB_DEBUG` fallback, Linux-only documented |
| Event volume on old hardware | ring buffer + 100k-row virtualised model, 20 Hz UI batching, measured thresholds |
| Scope creep (huge system) | milestone gate; nothing ships before M1 proves the contract |
| Legal exposure | capability matrix public, device-specific recipes local, private anomaly channel, authorised-device gate |

## 18. Open decisions

1. Technique catalog: JSON + validator (recommended) vs Rust static table.
2. Trace storage: JSONL (recommended) vs binary.
3. AI default: offline local model (recommended) vs API opt-in.
4. Fuzz in v2.0.0 (recommended, gated) vs v2.1.
5. Session location: XDG data dir (recommended) vs project `sessions/` (rejected: repo pollution).
