# Engineer Finding — GUI specification

Status: **plan** (ships in v2.0.0). Companion to `research_bench.md`.
Design system: `design.md` (tokens from `python/gui/theme.py`).

This document is the complete behaviour spec for the **Engineer Finding** area
of the GUI. If it is not written here, it is not implemented.

---

## 1. Entry point and wiring

A new tool chip in the OEM/tool bar, beside `FUS · MTK · Qualcomm · SPD · Advisor`:

| Property | Value |
|---|---|
| Chip key | `lab` |
| Label | **Engineer Finding** |
| Icon | 🔬 |
| Tooltip | "Research a connected device: probes, findings, techniques, trace, fuzz" |
| Section key | `lab` |
| Relevance | Always enabled |

Registration checklist (all of these, or the chip misbehaves):

1. `python/gui/qt_app.py` — import `LabPageMixin`, add it to the
   `FlashPilotWindow` bases, add `("lab", "🔬", self.tr("Engineer Finding"))`
   to the `tools` tuple, add `("lab", lambda: self._build_lab_page())` to
   `hub_builders`.
2. `python/gui/pages/__init__.py` — export `LabPageMixin`.
3. `_apply_tool_relevance` — add `"lab"` to the tool-section whitelist (any
   section not in that tuple is treated as a brand key and grays out the
   engine chips while the page is open).
4. `python/gui/pages/lab.py` — `LabPageMixin` + `_build_lab_page()`, same
   pattern as `FirmwareHubPageMixin`.
5. Core plumbing from `research_bench.md`: `bridge.py` wrappers for
   `audit-probe`, `audit-trace`, `audit-fuzz` + cancel; `python/core/research/`.
6. i18n catalogs (en + 10 languages) in the same PR (§14).

No per-brand action entries (`devices.py` untouched). `theme.py` gets no new
colours.

---

## 2. Page skeleton

Built exactly like the existing tool pages:

```
QFrame#card (_card_qss())
└─ _ops_scroll_area()
   └─ host QWidget
      ├─ SectionTitle(self.tr("ENGINEER FINDING"))
      ├─ target bar (existing device selection, see §2.1)
      ├─ LabTabBar (horizontal wrapping pill row)
      └─ active tab content
```

Margins/spacing come from `theme.SPACE` (scale 4/8/12/16/24) — not ad-hoc
pixels. Tabs are a **horizontal wrapping pill row** matching `SamsungSubTabs`
(no new vertical sidebar).

```
┌ Engineer Finding ───────────────────────────────────────────────────────────┐
│ Only research devices you own or are authorised to service.                │
│ Target: TECNO SPARK 8 · MTK · usb:1-2       [Change device]  [Pin]          │
│ [Target] [Posture] [Findings] [Techniques] [Trace] [Fuzz] [Analyst] [Submit]│
├──────────────────────────────────────────────────────────────────────────────┤
│ <active tab content, card inside the scroll area>                          │
└──────────────────────────────────────────────────────────────────────────────┘
```

### 2.1 Target selection (reuses existing device model)

The target is the app's current device selection: `_display_key`, the left
`device_list`, and `_choose_device` / `_pick_device` for multiple phones. The
page never invents a second picker.

| State | Display |
|---|---|
| No device | "No device connected — connect a phone to begin"; actions disabled |
| One device | `model · engine · device_key` |
| Several devices | current `_display_key` + `Change device` → `_choose_device` |
| Pinned | lock chip + `Unpin` (pin stored in `QSettings`, page-local) |
| Unsupported stage | device shown + "stage not supported by any probe suite" |

Multi-device rule: the target key is always the pinned/selected
`devices.device_key()`, never "whatever enumerated first". A fuzz campaign
additionally requires the target to be pinned.

---

## 3. Tab: Target

Purpose: confirm what we are researching before any probe runs.

| Element | Content / source |
|---|---|
| Identity card | model, brand, chip/engine, Android version, build — from `device_info.get_live_identity` |
| Security patch | shown only after the `adb.build.props` probe (identity API does not return it) |
| Transport card | current stage, PID, interfaces, `setup-check` result (incl. `usbmon` field) |
| Session card | session id, started, findings count, trace on/off |
| Actions | `Start session`, `Resume session`, `Discard` |
| Warning | amber card: "Only research devices you own or are authorised to service." |

`Start session` records the authorised-device acknowledgement in the research
audit log. Without a session, other tabs are read-only previews.
`Start session` is disabled with no device.

**Acceptance:** no device → empty state + disabled `Start session`; one device
→ identity matches `detect`; security patch absent until the ADB probe runs.

---

## 4. Tab: Posture

```
POSTURE                                     [Run suite ▾]  [Stop]
┌──────────────────────────────────────────────────────────────────┐
│ Stage        brom                             ok                 │
│ hw_code      0x1209                           ok                 │
│ BROM version 0x05                             ok                 │
│ SLA          on                               weak  → mtk.sla_bypass
│ SBC          on                               weak  → mtk.kamakiri2?
│ DA auth      required                         weak  → mtk.da_auth_bypass
│ Preloader    not reachable                    unknown
└──────────────────────────────────────────────────────────────────┘
Last run 12:04:33 · 9 probes · 2 weak · 1 unknown
```

| Element | Behaviour |
|---|---|
| Suite selector | `Identity`, `ADB`, `Fastboot`, `Odin`, `MTK`, `Qualcomm`, `SPD`, `Rockchip`, `Firmware`, `All` |
| `All` | read-only probes only — **excludes active probes** |
| Row | probe name · value · verdict badge (text + dot) · technique link |
| Verdicts | `ok` (green), `weak` (amber), `blocked` (red), `unknown` (muted), `not-applicable` (muted), `error` (red, with `error` text) |
| `Run suite` | runs selected suite; disabled while running |
| `Stop` | cancels via `cancel.py` scope; partial results kept |
| Active probes | shown only when the suite explicitly includes them, with a dashed amber border + "active" chip; each requires its **own** per-run gate (§9) |
| Row click | expands evidence (`evidence` + raw `value` JSON) |
| Technique link | switches to Techniques tab with the entry selected |

Verdict mapping (single source: `research_bench.md` §6.1/§6.3):

```
ProbeResult.verdict : ok | weak | blocked | unknown | not-applicable | error
Finding.verdict     : applicable | blocked | unknown | not-applicable
```

Rules:
- Probes run sequentially; a failing probe never aborts the suite.
- Every row shows raw evidence, not only a verdict.
- `unknown` is a first-class result, never hidden.
- No read-only suite writes to the device.

**Acceptance:** on a TECNO in ADB, `ADB` returns identity + ADB rows; `All`
never lists an active probe and never blocks on a gate; no device → run
refused with the empty-state message and no session mutation.

---

## 5. Tab: Findings

```
FINDINGS                                    [New finding]  [Export]
┌──────────────────────────────────────────────────────────────────┐
│ f-001  applicable  mtk.brom.identity → mtk.kamakiri2             │
│        hw_code 0x1209 in table                                   │
│ f-002  blocked     mtk.protection.state → (no technique)         │
│        SLA on, no key for hw code                                │
└──────────────────────────────────────────────────────────────────┘
```

| Element | Behaviour |
|---|---|
| List | newest first; verdict badge; probe → technique chain |
| Detail pane | evidence, notes editor, created time, target |
| `New finding` | manual note finding; `probe` is `null` in the schema (allowed by contract) |
| Edit | notes only; evidence immutable |
| Persistence | notes debounce 500 ms + write on blur/tab switch |
| Filter | verdict, engine, technique |
| `Export` | jumps to Submit tab |

**Acceptance:** manual finding saves with `probe: null`; probe-derived evidence
is read-only; notes survive reload.

---

## 6. Tab: Techniques

```
TECHNIQUES
┌──────────────────────────────────────────────────────────────────┐
│ mtk.kamakiri2        high    preconditions: met      [Run flow]  │
│   BROM line-coding overflow (CVE-2020-11152)                     │
│   → mtk-exploit kamakiri2        docs: mtk_gap_analysis.md#42    │
├──────────────────────────────────────────────────────────────────┤
│ mtk.da_auth_bypass   high    preconditions: met      [Run flow]  │
│ qcom.firehose_frp    high    preconditions: unknown  [Run flow]  │
└──────────────────────────────────────────────────────────────────┘
```

| Element | Behaviour |
|---|---|
| Entry | id, risk badge, precondition state (`met`/`unmet`/`unknown`) |
| Details | title, success signal, action (`flow_key` or `cli`), job/mode, docs link |
| `Run flow` | disabled unless `status: "wired"` and gated; routes to the owning page's flow row via `_run_ops_flow(job, mode, key, label, device_key)` — never executes inline |
| `Copy command` | copies the gated CLI form (with the confirmation argument for `high`/`critical`); audit-logged as `command_copied` |
| `not registered` badge | shown when `flow_key` is missing from `flows()` or `status` is `absent`/`ungated` |
| Filter | family, risk, precondition state |

Rules:
- The catalog is read-only in the GUI; edits happen in `techniques.json`.
- If a technique's action is not yet gated (`ungated`), `Run flow` and `Copy
  command` are disabled and the card says why. (Several seed entries start in
  this state until `FLOW_FEATURE_IDS` mapping lands in W1/W3.)
- `Run flow` never bypasses the flow's own confirmation/audit path.

**Acceptance:** every `wired` entry either routes through `_run_ops_flow` or
shows `not registered`; clicking `Run flow` does not send device bytes from the
lab page.

---

## 7. Tab: Trace

Live protocol timeline.

```
TRACE            ● recording   4.21 s   12,441 events    [⏸] [⏮] [Clear]
Filter [all ▾]  [MTK BROM ▾]   [☑ anomalies only]              [Export]

 t+0.000  OUT  ep1  bulk   8B  a0 0a 50 05          ok    1.2 ms
 t+0.012  IN   ep1  bulk   1B  5f                 ok    0.8 ms
 t+4.210  IN   ep1  bulk   0B  —                  timeout 1000 ms  ⚠
 t+4.215  DEV  —    —      —   0e8d:2000           re-enum          ⚠ CRASH?
```

| Element | Behaviour |
|---|---|
| Status | recording / paused / stopped; elapsed; event count |
| Controls | pause, jump to start, clear from view (session trace kept) |
| Filters | direction, type, stage, anomalies only |
| Row | time, direction, endpoint, type, length, head bytes, status, latency |
| Anomaly row | amber/red left edge + label; click opens detail |
| Detail | decoded fields, expected vs observed, payload if the backend captured it |
| Export | JSONL slice or full trace (redacted) |
| Preflight | if `usbmon` unavailable, banner with `setup_check` reason + fix, capture disabled |

Rules:
- Virtualised table (`QAbstractTableModel` + `QTableView`) fed by ring-buffer
  batches at ≤ 20 Hz; unknown opcodes are shown, not dropped.
- Anomaly rows are not auto-scrolled away while paused.
- Trace capture is off until the session enables it.
- Capture is filtered to the pinned target before buffering.

**Acceptance:** offscreen test with 100k events shows no event-loop tick >
100 ms (p95 < 50 ms); pause stops auto-scroll but keeps capture; anomaly click
shows expected vs observed; `usbmon` unavailable → capture disabled with fix
text.

---

## 8. Tab: Fuzz

```
FUZZ
Protocol [MTK BROM ▾]   Strategy [grammar ▾]   Seed [1234567] [random]
Iterations [10000]      Max time [10 min]      Max anomalies [10]
Oracle  ☑ disconnect ☑ re-enum ☑ PID change ☑ timeout ☑ echo mismatch
        ☑ stall ☑ short read
[Start campaign]        ⚠ sacrificial device only        [Emergency stop]
Progress ▮▮▮▮▮▮░░░░ 62%   4 anomalies   [Open repro]
```

| Element | Behaviour |
|---|---|
| Target | must be **pinned**; start refused otherwise |
| Protocol | BROM, preloader, Sahara, Firehose, fastboot, Odin, BSL, MaskROM |
| Strategy | grammar, raw, replay (read-only opcode allowlist enforced in Rust) |
| Bounds | iterations, time, anomalies — all required |
| `Start campaign` | disabled until sacrificial acknowledgement + typed phrase + `check_gate_strict` pass |
| Progress | iterations, elapsed, anomalies, current opcode, hard deadline countdown |
| Anomaly list | click → repro detail (bytes, seed, trace slice) |
| `Open repro` | shows repro; `Replay` re-runs through the same gate as a campaign |
| `Emergency stop` | same path as global STOP (`on_stop` + `cancel.py`); stops immediately, keeps data |
| Recovery | `Re-enumerate`, `Crash to BROM`, `Power-cycle (uhubctl)` — each its own confirm + identity re-probe before and after |

Rules:
- Max 2 recovery attempts per campaign, then target state `unrecoverable`
  (all campaigns/active probes disabled for that target this session).
- Never auto-retry, never auto-recover.
- Campaign stops itself on the hard deadline and if the target key changes
  (`stopped_by = "device_lost"`).
- A campaign without a session is refused.
- The sacrificial-device warning stays visible for the whole campaign.

**Acceptance:** start without acknowledgement/typed phrase → refusal, nothing
sent, audit entry `gate_strict_blocked`; stop → status `stopped`, repro kept;
third recovery attempt disabled with `unrecoverable` text; unpinned target →
start disabled.

---

## 9. Confirmations and gates

Reuse `experimental.check_gate_strict(feature_id, per_run_acked=True)` and the
existing `_confirm_experimental_overlay(require_phrase=...)` (case-sensitive
phrase field, never pre-filled, never remembered). Do not add a parallel gate.

| Action | Gate |
|---|---|
| Start session | authorised-device acknowledgement (checkbox) → research audit log |
| Active probe (each one) | typed phrase `I UNDERSTAND` + `check_gate_strict` + research audit log |
| Start fuzz campaign | sacrificial-device acknowledgement + typed phrase + `check_gate_strict` + audit |
| Replay repro | same as start campaign; refused if file contains a denylisted opcode |
| Recovery action | its own confirm + audit entry (`recovery_attempted`) |
| Run flow / Copy command | flow gate + `command_copied` audit entry for high/critical |

Every block writes `gate_strict_blocked` (or the flow's own blocked event) to
the **research audit log** (`~/.local/share/flashpilot/research_audit.jsonl`,
`experimental: false`), separate from `experimental.audit_log`. One typed phrase
authorises only the single probe/campaign it was entered for.

---

## 10. Tab: Analyst

```
ANALYST (offline)
Context: [current session ▾]   [Ask]   [Attach trace window]
Question: ........................................................
Hypotheses
 h-001  high    kamakiri2 preconditions met; RAM RW likely
        evidence: f-001, trace:12441    experiment: mtk-exploit <target> kamakiri2
        flow: mtk_brom_exploit (gated)  source: mtk_gap_analysis.md#42
        [Copy command]  [Open docs]  [Save as finding]
```

| Element | Behaviour |
|---|---|
| Provider badge | `offline` / `api` (api needs settings opt-in + per-session consent) |
| Context | current session, selected findings, trace window (`redact_session()` applied) |
| Ask | sends redacted context; spinner; cancel via job scope |
| Hypothesis card | statement, confidence, evidence refs (clickable), experiment, `flow_key` badge, source |
| Actions | `Copy command`, `Open docs`, `Save as finding`; never `Run` |
| Unknown flow | hypothesis with a `flow_key` not in `flows()` is dropped before display |
| Empty | "No hypotheses — run a probe suite first" |

Rules:
- No hypothesis can execute anything.
- Evidence refs must resolve inside the session; unresolved refs are hidden.
- Network use is visible (badge + one-time consent per session).
- AI output is not written into findings until the engineer clicks `Save as
  finding`.

**Acceptance:** mock-provider test returns a cited hypothesis; unknown
`flow_key` dropped; no session → `Ask` disabled; offline badge matches the
configured provider.

---

## 11. Tab: Submit

```
SUBMIT
Report preview
  Device: TECNO SPARK 8 (MTK)     Stage: brom
  Findings: 2 (1 applicable, 1 blocked)
  Serial: ****1234   IMEI: ****   Paths: /home/****
[Export .json]  [Export .md]  [Copy for issue]  [Open GitHub issue]
[Export raw (gated)]
```

| Element | Behaviour |
|---|---|
| Redaction preview | exactly what will leave the machine |
| `Export .json` / `.md` | redacted artifacts written locally |
| `Copy for issue` | redacted Markdown → clipboard (outbound consent required) |
| `Open GitHub issue` | browser with prefilled `device_research.yml` URL (outbound consent required) |
| `Export raw` | second-gated, local-only, keeps full evidence |
| Consent | checkbox required for **outbound** actions (copy/issue); local saves are always redacted without extra consent |

Redaction: one `redact_session()` runs before every artifact (`.json`, `.md`,
issue URL, clipboard, AI prompt): `guard.redact` patterns extended to
MAC/IPv6/ICCID/IMEI2, exact masking of the session's known serial/IMEI
(`_mask_known_serial`), and hex/base64 evidence decoded before matching.
Raw protocol bytes are truncated in the issue body; the anomaly channel is
`SECURITY.md`, not a public issue.

**Acceptance:** exported `.json`/`.md` contain no serial/IMEI (fixture test
asserts on both, plus hex-encoded serial); issue URL ≤ 8 kB; missing consent on
copy/issue → toast + no action; `Export raw` requires the gate.

---

## 12. States and errors

| State | UI |
|---|---|
| No device | empty state per tab; actions disabled with reason tooltip |
| Unsupported stage | posture shows "stage not supported"; trace shows raw USB only |
| Device open denied | red card from `setup_check()`: `permission-denied` (udev/plugdev fix) or `busy` (ModemManager/cdc_acm fix) |
| Capture denied | red card from `setup_check().usbmon`: debugfs mount / udev rule fix |
| Probe failed | row verdict `error` + `error` text; suite continues |
| Suite running | progress + stop; rows fill incrementally |
| Trace overflow | banner "ring buffer full — oldest events dropped" |
| Campaign stopped | summary + anomaly count + repro list + `stopped_by` |
| Target `unrecoverable` | banner; campaigns/active probes disabled for that target |
| AI unavailable | badge `unavailable` + retry; no silent failure |
| Outbound without consent | toast + no copy/URL |

---

## 13. Performance, keyboard, motion

- Event batching ≤ 20 Hz; trace table virtualised (`QTableView`), 100k rows.
- Ring buffer 100k events; trace file rotated at 64 MB.
- Long actions run off the UI thread and register with the existing `jobs` /
  `on_stop` path so the titlebar STOP / `Ctrl+Escape` cancels them. With several
  active jobs, STOP keeps the existing picker behaviour.
- Page-scoped shortcuts only (no new global bindings): `Ctrl+Shift+R` run suite,
  `Ctrl+Shift+P` pause trace, `Esc` closes the open detail pane. `Ctrl+R` is
  already `refresh_device` — do not reuse it.
- Motion follows the existing `animations` setting (`pages/settings.py`), not
  OS reduced-motion.
- Colour is never the only signal: verdict badges carry text labels.
- Monospace only for bytes/commands; body text uses the design font.

---

## 14. i18n

The repo's catalogs are keyed by the **English source phrase**, via
`self.tr("English text")` and `scripts/i18n_extract.py`. Dotted `lab.*` ids do
not exist for `self.tr`; `tr_key()` keys are a separate `keys` section only.
`en.json` is an identity map and all 11 catalogs must have identical key sets
— enforced by `tests/test_i18n.py`.

Therefore:
- Every visible string is an English-literal `self.tr(...)` call.
- All 11 `i18n/json/*.json` catalogs are updated in the **same PR** (English
  first is not optional).
- Strings with placeholders use `.format(...)`.

Minimum string inventory:
- Title/subtitle/warning, 8 tab labels, tooltips
- Target: "No device connected — connect a phone to begin", "Change device",
  "Pin", "Unpin", "Only research devices you own or are authorised to service."
- Posture: suite names, "Run suite", "Stop", "Last run {time} · {n} probes",
  verdict words, "active", "not reachable", "stage not supported"
- Findings: "New finding", "Export", "No findings yet", "Notes"
- Techniques: "Run flow", "Copy command", "not registered", "preconditions:
  met/unmet/unknown", "gated", risk words
- Trace: "recording"/"paused"/"stopped", filters, "anomalies only", overflow
  banner, "expected"/"observed"
- Fuzz: "Start campaign", "Emergency stop", "sacrificial device only", all
  bound/oracle labels, "Open repro", "Replay", recovery buttons,
  "unrecoverable"
- Analyst: "Ask", "offline"/"api"/"unavailable", "Save as finding", empty text
- Submit: export/copy/issue labels, consent checkbox, "Export raw (gated)"
- Gates: "I UNDERSTAND", acknowledgement text, refusal toasts
- Error states from §12

---

## 15. Acceptance criteria (release gate)

1. Chip appears beside FUS with label "Engineer Finding"; page opens with no
   device and every action is disabled with a reason.
2. Chip wiring includes the relevance whitelist: opening the page does **not**
   gray out engine chips.
3. A read-only suite runs on a live ADB/MTK device; every row shows evidence;
   `All` excludes active probes.
4. Active probe / campaign / replay / recovery each call
   `check_gate_strict` exactly once per run; blocked attempts appear in
   `research_audit.jsonl`.
5. Session round-trip in `~/.local/share/flashpilot/sessions/`; manual finding
   saves with `probe: null`; notes persist.
6. `redact_session()` test: `.json`, `.md`, issue URL, and prompt fixtures
   contain no serial/IMEI, including a hex-encoded serial fixture; issue URL
   ≤ 8 kB.
7. Techniques: every `wired` entry resolves to `flow_key`/CLI dispatch; `Run
   flow` routes via `_run_ops_flow(job, mode, key, ...)` or shows `not
   registered`; `Copy command` for high/critical is gated + audit-logged.
8. Trace: 100k-event offscreen test passes thresholds (§13); pause/filter work;
   anomaly detail shows expected vs observed; `usbmon` unavailable disables
   capture with fix text.
9. Fuzz: start refused without acknowledgement + typed phrase; read-only
   allowlist unit test passes; campaign stops at each bound; replay gated;
   2-recovery cap → `unrecoverable`; unpinned target refused.
10. Analyst: mock-provider test returns only cited hypotheses; unknown
    `flow_key` dropped; offline badge matches configured provider; prompt uses
    `redact_session()`.
11. STOP / `Ctrl+Escape` cancels suite, trace, and campaign through
    `cancel.py`; multi-job STOP picker behaves as today.
12. No new hardcoded hex colours (`grep` check in tests); spacing uses
    `theme.SPACE`; all 11 i18n catalogs pass `tests/test_i18n.py`.

---

## 16. Out of scope for v2.0.0

- Windows/macOS capture backends.
- USB analyzer / JTAG integration (format reserved).
- Multi-device simultaneous research.
- Public web dashboard of findings.
- Automatic exploit execution of any kind.
