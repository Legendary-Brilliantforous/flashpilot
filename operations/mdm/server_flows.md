# server_flows.md — Knox server bypass + MDM server detection

Two flows in `src/server_flows.rs` (registered in the `src/flows.rs`
registry, executed via `flow-run`):

| Flow | Job / Mode | Risk | Network |
|---|---|---|---|
| `mdm_server_detect` | Remove MDM / ADB | read-only | none |
| `knox_server_bypass` | Knox / Warranty / ADB | EXPERIMENTAL, destructive | third-party server |

## `mdm_server_detect` — read-only MDM server family detection

Requires an authorized ADB device. Reads (never writes):

1. **Device owners / active admins** — `dpm list-owners`,
   `cmd device_policy list-owners`, `dpm list-active-admins`,
   `cmd device_policy list-admin`.
2. **Known server-family packages**:
   - Samsung Knox / KME: `com.samsung.knox.kme`,
     `com.sec.enterprise.knox.cloudmdm.smdms`,
     `com.samsung.android.knox.containercore`
   - Google Android Enterprise: `com.google.android.apps.work.clouddpc`,
     `com.google.android.apps.work.oobconfig`,
     `com.google.android.apps.enterprise.dmagent`
3. **Knox Guard / RMM properties** — `ro.boot.kg_status`, `ro.boot.kgstate`,
   `ro.boot.rmm_state`, `ro.boot.knox`, `ro.config.knox`.

The verdict names the detected family — **Samsung Knox / KME**, **Google
Android Enterprise**, **both**, or **none**. Owner/admin component lines can
name a family even when the DPC package itself is hidden from the package
scan. Nothing on the device is changed.

## `knox_server_bypass` — EXPERIMENTAL server-commanded Knox bypass

Fetches command lists from a **third-party Moto-M-compatible service**
(default `https://studiomaiky.com`) and runs the returned commands over
authorized ADB. This is the Moto-M "Knox Cloud" / KG command pattern
(`operations/motom_tool/samsung.md`): the server decides what executes —
FlashPilot does **not** review the command list. The existing local
`knox_bypass` flow (static commands, no network) is unchanged and stays the
conservative option.

Safety gates, in order:

1. **Confirmation gate** — refuses outright unless `--i-understand` travelled
   (the GUI's typed-phrase `I UNDERSTAND` + ownership checkbox confirm) or
   the run is a dry-run.
2. **Dry run** — `--dry-run` (or the GUI dry-run flag) fetches and prints the
   command lists with canary substitution, then stops: **no ADB transport is
   touched and nothing is executed**. Works with no device attached.
3. **Authorized ADB only** — a real run waits for an authorized ADB device
   and never half-runs from another transport.
4. Every run is audit-logged by the GUI experimental gate
   (`experimental.audit_log`).

After the run, device-side effect is **not** verified — check the phone; an
eFuse trip, if any, is irreversible.

### Server protocol (Moto-M-compatible)

```
GET {server}{endpoint}?parte={part}
Headers:
  HWID:          <license/fingerprint key>     (required, operator-supplied)
  TIMESTAMP:     unix seconds
  VERSION-HASH:  sha256 of the running bridge binary
  Accept:        application/json
  Authorization: Bearer <token>                (optional)
→ {"commands": ["...", ...]}                   (string entries only)
```

Endpoints: `kg` → `/get-kg-lock-commands`, `mdm` → `/get-mdm-lock-commands`,
`eula` → `/get-eula-commands`. Every fetched command has the literal token
`pkg` replaced with the canary package (matching the Moto-M client's
replace-all behaviour) before printing/execution.

**No credentials are bundled.** The HWID/token are the operator's own; a
missing HWID fails the run before any network traffic.

### Configuration (environment)

| Variable | Default | Meaning |
|---|---|---|
| `FLASHPILOT_KNOX_SERVER_URL` | `https://studiomaiky.com` | Base URL (http/https only) |
| `FLASHPILOT_KNOX_HWID` | — (required) | License/HWID key sent as the `HWID` header |
| `FLASHPILOT_KNOX_TOKEN` | — (optional) | Bearer token for `Authorization` |
| `FLASHPILOT_KNOX_ENDPOINT` | `kg` | `kg` \| `mdm` \| `eula` |
| `FLASHPILOT_KNOX_PARTS` | `new_parte_1,new_parte_2,new_parte_3` | Comma-separated part names (`[A-Za-z0-9_.-]+`) |
| `FLASHPILOT_KNOX_CANARY` | `com.google.android.youtube` | Package substituted for the `pkg` token |
| `FLASHPILOT_KNOX_TIMEOUT` | `20` | Whole-request timeout, seconds (> 0) |

### CLI examples

```bash
# Inspect what the server would run (no device needed, nothing executed):
flashpilot-bridge flow-run knox_server_bypass --dry-run --i-understand
# (dry-run alone is enough; --i-understand is only required to execute)

# Execute (requires the confirm AND an authorized ADB device):
flashpilot-bridge flow-run knox_server_bypass --i-understand [serial]

# Read-only detection:
flashpilot-bridge flow-run mdm_server_detect [serial]
```

Unit tests: `src/server_flows.rs` (`#[cfg(test)] mod tests`) — endpoint
mapping, part validation, command parsing, canary substitution, config
parsing/validation.
