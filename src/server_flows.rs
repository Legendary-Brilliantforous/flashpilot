//! Server-side Knox / MDM flows — a Moto-M-compatible command service.
//!
//! Two flows live here:
//!   * `mdm_server_detect`  — read-only detection of known MDM server
//!     families (Samsung Knox / KME, Google Android Enterprise) over ADB.
//!   * `knox_server_bypass` — EXPERIMENTAL: fetch per-part command lists
//!     from a Moto-M-compatible server (default `https://studiomaiky.com`)
//!     and run them over ADB after an explicit typed-phrase + ownership
//!     confirm. `--dry-run` fetches and prints the commands without touching
//!     ADB and without needing a device.
//!
//! The server is a THIRD-PARTY service: it decides what commands a device
//! receives. FlashPilot never bundles credentials for it — the operator
//! supplies their own HWID (and optional bearer token) via env vars, and the
//! local `knox_bypass` flow (static commands, no network) stays untouched.
//!
//! Protocol shape (see `operations/motom_tool/server_protocol.md`):
//!   GET <server><endpoint>?parte=<part>
//!   headers: HWID, TIMESTAMP, VERSION-HASH, Accept: application/json
//!            (+ optional Authorization: Bearer <token>)
//!   response: {"commands": ["...", ...]}

use crate::error::{BridgeError, ConfigError, ProtocolError, Result};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

const DEFAULT_SERVER_URL: &str = "https://studiomaiky.com";
const DEFAULT_ENDPOINT: &str = "kg";
const DEFAULT_PARTS: &str = "new_parte_1,new_parte_2,new_parte_3";
const DEFAULT_CANARY: &str = "com.google.android.youtube";
const DEFAULT_TIMEOUT_SECS: u64 = 20;

/// Which command-list endpoint the server should serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerEndpoint {
    /// Knox Guard lock commands.
    Kg,
    /// MDM lock commands (Knox Cloud / PayJoy style canary flows).
    Mdm,
    /// EULA / DNS-method commands.
    Eula,
}

impl ServerEndpoint {
    fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "kg" => Ok(Self::Kg),
            "mdm" => Ok(Self::Mdm),
            "eula" => Ok(Self::Eula),
            other => Err(BridgeError::Config(ConfigError::ValidationError(
                format!("unknown endpoint '{other}' (expected kg|mdm|eula)"),
            ))),
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Kg => "kg",
            Self::Mdm => "mdm",
            Self::Eula => "eula",
        }
    }
}

/// `endpoint_path(kind)` — the URL path for one endpoint kind.
fn endpoint_path(kind: ServerEndpoint) -> &'static str {
    match kind {
        ServerEndpoint::Kg => "/get-kg-lock-commands",
        ServerEndpoint::Mdm => "/get-mdm-lock-commands",
        ServerEndpoint::Eula => "/get-eula-commands",
    }
}

/// A part name must survive a URL query unescaped: `?parte=<part>`.
fn part_is_valid(part: &str) -> bool {
    !part.is_empty()
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Resolved server configuration. `from_env` reads the FLASHPILOT_KNOX_*
/// variables; `from_map` is the testable core.
#[derive(Debug, Clone)]
pub struct KnoxServerConfig {
    /// Base URL, no trailing slash.
    pub server_url: String,
    /// License/fingerprint key sent raw as the `HWID` header (required).
    pub hwid: String,
    /// Optional bearer token (`Authorization: Bearer <token>`).
    pub token: String,
    /// Which command endpoint to use.
    pub endpoint: ServerEndpoint,
    /// Part names fetched in order (`?parte=<part>`).
    pub parts: Vec<String>,
    /// Package substituted for the literal `pkg` token in server commands.
    pub canary: String,
    /// Whole-request timeout.
    pub timeout: Duration,
}

impl KnoxServerConfig {
    /// Read the FLASHPILOT_KNOX_* environment variables.
    pub fn from_env() -> Result<Self> {
        Self::from_map(|name| std::env::var(name).ok())
    }

    /// Testable core: same parsing/validation over any string lookup.
    pub fn from_map<F>(get: F) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let fetch = |name: &str| get(name).map(|v| v.trim().to_string());

        let hwid = fetch("FLASHPILOT_KNOX_HWID").unwrap_or_default();
        if hwid.is_empty() {
            return Err(BridgeError::Config(ConfigError::MissingRequired(
                "FLASHPILOT_KNOX_HWID is required (the server's HWID/license key; \
                 never bundled with FlashPilot)"
                    .to_string(),
            )));
        }

        let server_url = fetch("FLASHPILOT_KNOX_SERVER_URL")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_SERVER_URL.to_string());
        let server_url = server_url.trim_end_matches('/').to_string();
        if !(server_url.starts_with("https://") || server_url.starts_with("http://")) {
            return Err(BridgeError::Config(ConfigError::ValidationError(
                format!(
                    "FLASHPILOT_KNOX_SERVER_URL must be http(s), got '{server_url}'"
                ),
            )));
        }

        let endpoint = ServerEndpoint::parse(
            &fetch("FLASHPILOT_KNOX_ENDPOINT")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| DEFAULT_ENDPOINT.to_string()),
        )?;

        let raw_parts = fetch("FLASHPILOT_KNOX_PARTS")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_PARTS.to_string());
        let parts: Vec<String> = raw_parts
            .split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            return Err(BridgeError::Config(ConfigError::ValidationError(
                "FLASHPILOT_KNOX_PARTS must name at least one part".to_string(),
            )));
        }
        if let Some(bad) = parts.iter().find(|p| !part_is_valid(p)) {
            return Err(BridgeError::Config(ConfigError::ValidationError(
                format!("invalid part name '{bad}' (allowed: [A-Za-z0-9_.-]+)"),
            )));
        }

        let timeout_secs = fetch("FLASHPILOT_KNOX_TIMEOUT")
            .filter(|v| !v.is_empty())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_TIMEOUT_SECS);
        if timeout_secs == 0 {
            return Err(BridgeError::Config(ConfigError::ValidationError(
                "FLASHPILOT_KNOX_TIMEOUT must be > 0 seconds".to_string(),
            )));
        }

        Ok(Self {
            server_url,
            hwid,
            token: fetch("FLASHPILOT_KNOX_TOKEN").unwrap_or_default(),
            endpoint,
            parts,
            canary: fetch("FLASHPILOT_KNOX_CANARY")
                .unwrap_or_else(|| DEFAULT_CANARY.to_string()),
            timeout: Duration::from_secs(timeout_secs),
        })
    }

    /// Full URL for one part (parts are validated URL-safe, no escaping).
    fn part_url(&self, part: &str) -> String {
        format!(
            "{}{}?parte={part}",
            self.server_url,
            endpoint_path(self.endpoint)
        )
    }
}

// ---------------------------------------------------------------------------
// Server protocol
// ---------------------------------------------------------------------------

/// Parse `{"commands": ["...", ...]}` — string entries only. A non-string
/// entry (or a non-array `commands`) is a protocol error, not silently
/// skipped: a half-understood command list must never reach a device.
pub fn parse_commands(value: &serde_json::Value) -> Result<Vec<String>> {
    let commands = value.get("commands").ok_or_else(|| {
        BridgeError::Protocol(ProtocolError::UnexpectedResponse(
            "server response missing 'commands' array".to_string(),
        ))
    })?;
    let arr = commands.as_array().ok_or_else(|| {
        BridgeError::Protocol(ProtocolError::UnexpectedResponse(
            "server 'commands' is not an array".to_string(),
        ))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            BridgeError::Protocol(ProtocolError::UnexpectedResponse(format!(
                "server command entry is not a string: {item}"
            )))
        })?;
        out.push(s.to_string());
    }
    Ok(out)
}

/// Substitute the literal `pkg` token with the canary package (the Moto-M
/// client behaviour). An empty canary leaves commands untouched.
pub fn apply_canary(cmd: &str, canary: &str) -> String {
    if canary.is_empty() {
        cmd.to_string()
    } else {
        cmd.replace("pkg", canary)
    }
}

/// SHA-256 hex of the running bridge binary — the `VERSION-HASH` header
/// (Moto-M sends sha256 of its own exe; same shape, anti-tamper tie).
fn version_hash() -> String {
    use sha2::{Digest, Sha256};
    if let Ok(path) = std::env::current_exe() {
        if let Ok(bytes) = std::fs::read(&path) {
            let hex: String = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            return hex;
        }
    }
    "unavailable".to_string()
}

/// Unix-seconds timestamp string for the `TIMESTAMP` header.
fn timestamp_now() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

/// Fetch one part's command list. The token is only ever sent as a header —
/// never printed, never embedded in an error message.
fn fetch_commands(cfg: &KnoxServerConfig, part: &str) -> Result<Vec<String>> {
    let url = cfg.part_url(part);
    let agent = ureq::AgentBuilder::new()
        .timeout(cfg.timeout)
        .user_agent("FlashPilot-KnoxServer/1.0")
        .build();
    let mut req = agent
        .get(&url)
        .set("HWID", &cfg.hwid)
        .set("TIMESTAMP", &timestamp_now())
        .set("VERSION-HASH", &version_hash())
        .set("Accept", "application/json");
    if !cfg.token.is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", cfg.token));
    }
    let resp = req.call().map_err(|e| {
        BridgeError::Io(format!("server request failed for {part}: {e}"))
    })?;
    let value: serde_json::Value = resp.into_json().map_err(|e| {
        BridgeError::Protocol(ProtocolError::UnexpectedResponse(format!(
            "server response for {part} is not JSON: {e}"
        )))
    })?;
    parse_commands(&value)
}

// ---------------------------------------------------------------------------
// Flows
// ---------------------------------------------------------------------------

/// `knox_server_bypass` — EXPERIMENTAL server-commanded Knox bypass.
///
/// * refuses outright unless the typed-phrase confirm travelled
///   (`i_understand`) or the run is a dry-run;
/// * `--dry-run` fetches + prints the command lists and stops — no ADB
///   transport is touched and nothing is executed (works deviceless);
/// * otherwise requires an authorized ADB device and runs each (canary-
///   substituted) command through the shared `adb_step` helper.
pub fn flow_knox_server_bypass(
    serial_want: &str,
    i_understand: bool,
    dry_run: bool,
    out: &mut Vec<String>,
) -> Result<()> {
    out.push("KNOX BYPASS (SERVER) — Moto-M-compatible command service".to_string());
    if !i_understand && !dry_run {
        out.push("  REFUSED: this flow is EXPERIMENTAL and destructive — it runs".to_string());
        out.push("  server-supplied commands on the device. Re-run with --i-understand".to_string());
        out.push("  (the GUI typed-phrase confirm passes it) or inspect the command".to_string());
        out.push("  list first with --dry-run, which needs no device.".to_string());
        return Err(BridgeError::Io(
            "knox_server_bypass refused: no explicit EXPERIMENTAL confirmation".to_string(),
        ));
    }
    let cfg = KnoxServerConfig::from_env()?;
    out.push(format!(
        "  server:   {} (third-party Moto-M-compatible service — not affiliated \
         with FlashPilot; credentials are yours, never bundled)",
        cfg.server_url
    ));
    out.push(format!(
        "  endpoint: {} -> {}",
        cfg.endpoint.as_str(),
        endpoint_path(cfg.endpoint)
    ));
    out.push(format!("  parts:    {}", cfg.parts.join(", ")));
    out.push(format!("  canary:   {}", cfg.canary));
    out.push(
        if dry_run {
            "  mode:     DRY-RUN (fetch + print only — no ADB, nothing executed)"
        } else {
            "  mode:     RUN (commands will execute over authorized ADB)"
        }
        .to_string(),
    );
    out.push(format!(
        "  auth:     {}",
        if cfg.token.is_empty() {
            "no bearer token (HWID only)"
        } else {
            "bearer token configured"
        }
    ));

    // Fetch once, print once, then execute exactly what was printed. A second
    // fetch could hand back a different command list between preview and run.
    let mut fetched: Vec<(String, Vec<String>)> = Vec::new();
    for part in &cfg.parts {
        let cmds = fetch_commands(&cfg, part)?;
        out.push(format!("  part {part}: {} command(s)", cmds.len()));
        for (i, raw) in cmds.iter().enumerate() {
            let cmd = apply_canary(raw, &cfg.canary);
            out.push(format!("    {}. {cmd}", i + 1));
        }
        fetched.push((part.clone(), cmds));
    }

    if dry_run {
        out.push("  DRY-RUN complete — nothing was executed, no device contacted.".to_string());
        return Ok(());
    }

    let serial = crate::flows::wait_authorized_adb(serial_want, Duration::from_secs(30), out)
        .ok_or_else(|| {
            BridgeError::DeviceState(crate::error::DeviceStateError::WrongMode {
                expected: "device (adb authorized)".to_string(),
                actual: "no adb device".to_string(),
            })
        })?;
    out.push(format!("  running commands on {serial} ..."));
    let mut succeeded = 0usize;
    let mut total = 0usize;
    for (part, cmds) in &fetched {
        out.push(format!("  part {part}:"));
        for raw in cmds {
            let cmd = apply_canary(raw, &cfg.canary);
            total += 1;
            if crate::flows::adb_step(&serial, &cmd, Duration::from_secs(30), out) {
                succeeded += 1;
            }
        }
    }
    if succeeded == 0 && total > 0 {
        out.push("  FAILED: no server command succeeded.".to_string());
        return Err(BridgeError::Io(format!(
            "knox_server_bypass: all {total} server commands failed on {serial}"
        )));
    }
    out.push(format!(
        "  done: {succeeded}/{total} commands accepted (device-side effect is NOT \
         verified — check the phone; Knox eFuse trip, if any, is irreversible)."
    ));
    Ok(())
}

/// Package fingerprints for the known MDM server families (read-only scan).
/// Knox / KME first, Google Android Enterprise second.
const KNOX_KME_PACKAGES: &[&str] = &[
    "com.samsung.knox.kme",
    "com.sec.enterprise.knox.cloudmdm.smdms",
    "com.samsung.android.knox.containercore",
];

const ANDROID_ENTERPRISE_PACKAGES: &[&str] = &[
    "com.google.android.apps.work.clouddpc",
    "com.google.android.apps.work.oobconfig",
    "com.google.android.apps.enterprise.dmagent",
];

/// Owner/admin component lines that name a family without a package scan
/// (e.g. `com.samsung.knox.kme/...` as device owner).
fn component_names_family(comp: &str, knox: &mut bool, ae: &mut bool) {
    let l = comp.to_ascii_lowercase();
    if l.contains("knox") || l.contains(".kme") || l.contains("smdms") {
        *knox = true;
    }
    if l.contains("clouddpc") || l.contains("oobconfig") || l.contains("dmagent") {
        *ae = true;
    }
}

/// `mdm_server_detect` — read-only detection of known MDM server families.
///
/// Reads device owners/admins, scans for the known Knox/KME and Android
/// Enterprise packages, reads the Knox Guard/RMM properties, then prints a
/// verdict naming the detected family (Samsung Knox / KME, Google Android
/// Enterprise, both, or none). Never writes to the device.
pub fn flow_mdm_server_detect(serial_want: &str, out: &mut Vec<String>) -> Result<()> {
    out.push("MDM SERVER DETECT (read-only)".to_string());
    let serial =
        crate::flows::wait_authorized_adb(serial_want, Duration::from_secs(30), out)
            .ok_or_else(|| {
                BridgeError::DeviceState(crate::error::DeviceStateError::WrongMode {
                    expected: "device (adb authorized)".to_string(),
                    actual: "no adb device".to_string(),
                })
            })?;

    // 1. Device owners / active admins (both CLI shapes).
    out.push("  device owners / active admins:".to_string());
    let mut owners = String::new();
    for cmd in [
        "dpm list-owners",
        "cmd device_policy list-owners",
        "dpm list-active-admins",
        "cmd device_policy list-admin",
    ] {
        if let Ok(text) = crate::adb::shell_cli(&serial, 15_000, &[cmd.to_string()]) {
            let t = text.trim();
            if !t.is_empty() && !t.to_lowercase().contains("error") {
                owners.push_str(t);
                owners.push('\n');
                for line in t.lines().take(10) {
                    out.push(format!("    {line}"));
                }
            }
        }
    }

    // 2. Known server-family packages.
    let mut knox_pkgs: Vec<&str> = Vec::new();
    let mut ae_pkgs: Vec<&str> = Vec::new();
    out.push("  known MDM server packages:".to_string());
    for (family, packages) in [
        ("Knox / KME", KNOX_KME_PACKAGES),
        ("Android Enterprise", ANDROID_ENTERPRISE_PACKAGES),
    ] {
        for pkg in packages {
            let installed = matches!(
                crate::adb::shell_cli(
                    &serial,
                    15_000,
                    &[format!("pm list packages {pkg}")]
                ),
                Ok(text) if text.lines().any(|l| l.trim().starts_with("package:"))
            );
            if installed {
                out.push(format!("    [{family}] {pkg} present"));
                if family == "Knox / KME" {
                    knox_pkgs.push(pkg);
                } else {
                    ae_pkgs.push(pkg);
                }
            }
        }
    }
    if knox_pkgs.is_empty() && ae_pkgs.is_empty() {
        out.push("    none of the known packages are installed".to_string());
    }

    // 3. Knox Guard / RMM properties.
    out.push("  Knox properties:".to_string());
    for key in [
        "ro.boot.kg_status",
        "ro.boot.kgstate",
        "ro.boot.rmm_state",
        "ro.boot.knox",
        "ro.config.knox",
    ] {
        if let Ok(v) = crate::adb::shell_cli(&serial, 8_000, &[format!("getprop {key}")]) {
            let t = v.trim();
            if !t.is_empty() {
                out.push(format!("    {key} = {t}"));
            }
        }
    }

    // 4. Verdict — owners/admin component lines can name a family even when
    // the DPC package itself is hidden from the package scan.
    let mut knox = !knox_pkgs.is_empty();
    let mut ae = !ae_pkgs.is_empty();
    for line in owners.lines() {
        component_names_family(line, &mut knox, &mut ae);
    }
    out.push(String::new());
    out.push(
        format!(
            "  VERDICT: {}",
            match (knox, ae) {
                (true, true) => "BOTH detected — Samsung Knox / KME AND Google \
                                 Android Enterprise indicators present"
                    .to_string(),
                (true, false) => "Samsung Knox / KME server detected".to_string(),
                (false, true) => "Google Android Enterprise detected".to_string(),
                (false, false) => {
                    "no known MDM server family detected".to_string()
                }
            }
        ),
    );
    if knox || ae {
        out.push(
            "  Read-only run — nothing was changed. See operations/mdm/server_flows.md"
                .to_string(),
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env_map<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key: &str| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_string())
        }
    }

    fn base_cfg() -> Vec<(&'static str, &'static str)> {
        vec![("FLASHPILOT_KNOX_HWID", "test-hwid-123")]
    }

    // --- endpoint mapping ---------------------------------------------------

    #[test]
    fn endpoint_paths_match_the_documented_routes() {
        assert_eq!(endpoint_path(ServerEndpoint::Kg), "/get-kg-lock-commands");
        assert_eq!(endpoint_path(ServerEndpoint::Mdm), "/get-mdm-lock-commands");
        assert_eq!(endpoint_path(ServerEndpoint::Eula), "/get-eula-commands");
    }

    #[test]
    fn endpoint_parse_accepts_known_and_rejects_unknown() {
        assert_eq!(ServerEndpoint::parse("kg").unwrap(), ServerEndpoint::Kg);
        assert_eq!(ServerEndpoint::parse(" mdm ").unwrap(), ServerEndpoint::Mdm);
        assert_eq!(ServerEndpoint::parse("EULA").unwrap(), ServerEndpoint::Eula);
        assert!(ServerEndpoint::parse("").is_err());
        assert!(ServerEndpoint::parse("corp").is_err());
    }

    // --- part parsing / validation -------------------------------------------

    #[test]
    fn parts_split_trim_and_validate() {
        let cfg = KnoxServerConfig::from_map(env_map(&[
            ("FLASHPILOT_KNOX_HWID", "hw"),
            ("FLASHPILOT_KNOX_PARTS", " list , parte_1 , parte_2 "),
        ]))
        .unwrap();
        assert_eq!(cfg.parts, vec!["list", "parte_1", "parte_2"]);
        assert!(cfg.parts.iter().all(|p| part_is_valid(p)));
    }

    #[test]
    fn part_names_must_be_url_safe() {
        assert!(part_is_valid("new_parte_1"));
        assert!(part_is_valid("parte.2-dns"));
        assert!(!part_is_valid(""));
        assert!(!part_is_valid("parte 1"));
        assert!(!part_is_valid("parte&x=1"));
        assert!(!part_is_valid("parte/1"));
    }

    #[test]
    fn empty_parts_list_is_rejected() {
        let err = KnoxServerConfig::from_map(env_map(&[
            ("FLASHPILOT_KNOX_HWID", "hw"),
            ("FLASHPILOT_KNOX_PARTS", " , , "),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("at least one part"), "{err}");
    }

    #[test]
    fn invalid_part_character_is_rejected() {
        let err = KnoxServerConfig::from_map(env_map(&[
            ("FLASHPILOT_KNOX_HWID", "hw"),
            ("FLASHPILOT_KNOX_PARTS", "parte_1,parte 2"),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("invalid part name"), "{err}");
    }

    // --- command parsing -------------------------------------------------------

    #[test]
    fn parse_commands_accepts_string_arrays() {
        let v = json!({"commands": ["pm enable pkg", "settings put global x 1"]});
        assert_eq!(
            parse_commands(&v).unwrap(),
            vec!["pm enable pkg", "settings put global x 1"]
        );
    }

    #[test]
    fn parse_commands_accepts_empty_list() {
        assert!(parse_commands(&json!({"commands": []})).unwrap().is_empty());
    }

    #[test]
    fn parse_commands_rejects_missing_or_mistyped_shapes() {
        assert!(parse_commands(&json!({})).is_err());
        assert!(parse_commands(&json!({"commands": "pm enable pkg"})).is_err());
        assert!(parse_commands(&json!({"commands": [1, 2]})).is_err());
        assert!(parse_commands(&json!({"commands": ["ok", null]})).is_err());
    }

    // --- canary substitution -----------------------------------------------------

    #[test]
    fn apply_canary_replaces_the_pkg_token() {
        assert_eq!(
            apply_canary("pm uninstall -k --user 0 pkg", "com.example.app"),
            "pm uninstall -k --user 0 com.example.app"
        );
        // Every occurrence, matching the Moto-M client's replace-all.
        assert_eq!(
            apply_canary("dumpsys package pkg | grep pkg", "a.b"),
            "dumpsys package a.b | grep a.b"
        );
    }

    #[test]
    fn apply_canary_with_empty_canary_is_identity() {
        let cmd = "pm uninstall -k --user 0 pkg";
        assert_eq!(apply_canary(cmd, ""), cmd);
    }

    // --- config from a map ---------------------------------------------------------

    #[test]
    fn config_defaults_apply_without_extra_env() {
        let cfg = KnoxServerConfig::from_map(env_map(&base_cfg())).unwrap();
        assert_eq!(cfg.server_url, "https://studiomaiky.com");
        assert_eq!(cfg.endpoint, ServerEndpoint::Kg);
        assert_eq!(
            cfg.parts,
            vec!["new_parte_1", "new_parte_2", "new_parte_3"]
        );
        assert_eq!(cfg.canary, "com.google.android.youtube");
        assert_eq!(cfg.timeout, Duration::from_secs(20));
        assert!(cfg.token.is_empty());
    }

    #[test]
    fn config_requires_hwid() {
        let err = KnoxServerConfig::from_map(env_map(&[])).unwrap_err();
        assert!(err.to_string().contains("FLASHPILOT_KNOX_HWID"), "{err}");
    }

    #[test]
    fn config_rejects_non_http_url_and_bad_endpoint_and_zero_timeout() {
        let get = env_map(&[
            ("FLASHPILOT_KNOX_HWID", "hw"),
            ("FLASHPILOT_KNOX_SERVER_URL", "ftp://example.com"),
        ]);
        assert!(KnoxServerConfig::from_map(get).is_err());

        let get = env_map(&[
            ("FLASHPILOT_KNOX_HWID", "hw"),
            ("FLASHPILOT_KNOX_ENDPOINT", "corp"),
        ]);
        assert!(KnoxServerConfig::from_map(get).is_err());

        let get = env_map(&[
            ("FLASHPILOT_KNOX_HWID", "hw"),
            ("FLASHPILOT_KNOX_TIMEOUT", "0"),
        ]);
        assert!(KnoxServerConfig::from_map(get).is_err());
    }

    #[test]
    fn config_overrides_and_url_trailing_slash_strip() {
        let cfg = KnoxServerConfig::from_map(env_map(&[
            ("FLASHPILOT_KNOX_HWID", "hw"),
            ("FLASHPILOT_KNOX_SERVER_URL", "http://localhost:8080/"),
            ("FLASHPILOT_KNOX_ENDPOINT", "eula"),
            ("FLASHPILOT_KNOX_TOKEN", "secret-token"),
            ("FLASHPILOT_KNOX_CANARY", "com.example.canary"),
            ("FLASHPILOT_KNOX_TIMEOUT", "5"),
        ]))
        .unwrap();
        assert_eq!(cfg.server_url, "http://localhost:8080");
        assert_eq!(cfg.endpoint, ServerEndpoint::Eula);
        assert_eq!(cfg.timeout, Duration::from_secs(5));
        assert_eq!(cfg.token, "secret-token");
        assert_eq!(
            cfg.part_url("parte_1"),
            "http://localhost:8080/get-eula-commands?parte=parte_1"
        );
    }

    #[test]
    fn server_bypass_refuses_without_explicit_confirmation() {
        let mut out = Vec::new();
        let err =
            flow_knox_server_bypass("auto", false, false, &mut out).unwrap_err();
        assert!(err.to_string().contains("refused"), "{err}");
        assert!(out.iter().any(|l| l.contains("REFUSED")), "{out:?}");
    }

    #[test]
    fn owner_lines_classify_known_server_families() {
        let (mut knox, mut ae) = (false, false);
        component_names_family(
            "com.samsung.knox.kme/com.samsung.knox.kme.KmeAdmin",
            &mut knox,
            &mut ae,
        );
        assert!(knox);
        assert!(!ae);

        let (mut knox, mut ae) = (false, false);
        component_names_family(
            "com.google.android.apps.work.clouddpc/com.google.android.apps.work.clouddpc.DeviceAdmin",
            &mut knox,
            &mut ae,
        );
        assert!(!knox);
        assert!(ae);

        let (mut knox, mut ae) = (false, false);
        component_names_family(
            "com.example.vendor/com.example.vendor.Admin",
            &mut knox,
            &mut ae,
        );
        assert!(!knox);
        assert!(!ae);
    }
}
