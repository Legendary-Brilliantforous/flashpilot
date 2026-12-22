use crate::error::{BridgeError, Result};
use samloader_fus::{FusClient, PartSink, TransferConfig, TransferStart, transfer_resumable};
use std::path::{Path, PathBuf};
use std::io;
use std::io::{Read, Seek, Write};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

// ============================================================================
// Firmware Hub — multi-brand official firmware lookup + download.
//
// Samsung is implemented through samloader-fus (FUS) above. The providers
// below cover Transsion (Google check-in OTA), Oplus (BBK Query_Update),
// Xiaomi (c.mi.com community API + MIUI fullrom endpoint), Motorola (Lenovo
// LMSA) and Apple (ipsw.me index of Apple CDN links). Every provider is a
// clean-room reimplementation of the public wire protocol — see
// operations/device_research/firmware_sources.md for the researched spec.
//
// All lookups are read-only; downloads stream to `<out>.part` and are
// atomically renamed only after size/checksum verification passes.
// ============================================================================

/// Connect timeout for every hub HTTP request (seconds).
const HUB_CONNECT_TIMEOUT_SECS: u64 = 15;
/// Socket-read (inactivity) timeout for hub requests — for downloads this is
/// per-read, not per-transfer, so multi-GB files are fine (seconds).
const HUB_READ_TIMEOUT_SECS: u64 = 60;
/// Retry attempts for transient failures, with 1s/2s backoff.
const HUB_RETRIES: usize = 3;
/// HTTP statuses worth retrying (transient upstream errors).
const RETRYABLE_STATUS: &[u16] = &[408, 429, 500, 502, 503, 504];
/// Small padding over the known size when pre-checking disk space.
const DISK_MARGIN_BYTES: u64 = 16 * 1024 * 1024;
/// Minimum free space required before starting a download of unknown size.
const DISK_MIN_FREE_BYTES: u64 = 64 * 1024 * 1024;
/// Untrusted check-in response field caps (mirrors the researched protocol).
const MAX_OTA_URL_LENGTH: usize = 8192;
const MAX_UPDATE_TITLE_LENGTH: usize = 512;
const MAX_UPDATE_SIZE_LENGTH: usize = 64;
const MAX_UPDATE_DESCRIPTION_LENGTH: usize = 65536;
const MAX_FINGERPRINT_LENGTH: usize = 1024;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// How much of the zip tail is scanned for the End-Of-Central-Directory
/// record (max comment 65535 + fixed 22-byte record).
const ZIP_EOCD_WINDOW: u64 = 65557;
/// Streaming chunk size for downloads.
const DOWNLOAD_CHUNK: usize = 64 * 1024;
/// Progress line cadence.
const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1500);
const PROGRESS_STEP_BYTES: u64 = 8 * 1024 * 1024;

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// The ureq agent used by all hub providers: honest timeouts (15s connect,
/// 60s read inactivity), HTTP/1.1 throughout (needed by the oplus CDN).
fn hub_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(HUB_CONNECT_TIMEOUT_SECS))
        .timeout_read(std::time::Duration::from_secs(HUB_READ_TIMEOUT_SECS))
        .user_agent("FlashPilot-FirmwareHub/0.1")
        .build()
}

/// Same as `hub_agent` but with redirects disabled — used wherever the
/// protocol requires policy-checked manual redirect following (downloads,
/// 302-resolving HEAD probes). ureq 2 offers no per-request override.
fn hub_agent_no_redirects() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(HUB_CONNECT_TIMEOUT_SECS))
        .timeout_read(std::time::Duration::from_secs(HUB_READ_TIMEOUT_SECS))
        .redirects(0)
        .user_agent("FlashPilot-FirmwareHub/0.1")
        .build()
}

fn is_retryable_status(code: u16) -> bool {
    RETRYABLE_STATUS.contains(&code)
}

/// Map a terminal ureq failure into a BridgeError with an honest message.
/// The error body is read only briefly (bounded) and stripped of control
/// characters so a hostile server cannot forge log lines.
fn hub_error_from(err: ureq::Error) -> BridgeError {
    match err {
        ureq::Error::Status(code, resp) => {
            let detail = read_error_snippet(resp);
            BridgeError::Internal(format!("HTTP {code} from {detail}"))
        }
        ureq::Error::Transport(t) => {
            let kind = t.kind();
            match kind {
                ureq::ErrorKind::Dns => BridgeError::Internal(format!(
                    "DNS resolution failed for {}: {t}",
                    t.url().map(|u| u.as_str()).unwrap_or("")
                )),
                ureq::ErrorKind::ConnectionFailed => BridgeError::Internal(format!(
                    "connection failed for {}: {t}",
                    t.url().map(|u| u.as_str()).unwrap_or("")
                )),
                ureq::ErrorKind::Io => BridgeError::Io(format!("network read failed: {t}")),
                _ => BridgeError::Internal(format!("network error: {t}")),
            }
        }
    }
}

fn read_error_snippet(resp: ureq::Response) -> String {
    let mut text = match resp.into_string() {
        Ok(t) => t,
        Err(e) => return format!("unreadable error body ({e})"),
    };
    text.truncate(400);
    sanitize_text(&text)
}

/// C0/C1 control characters (tab/newline/CR are legitimate formatting).
fn is_control_char(c: char) -> bool {
    let v = c as u32;
    (v < 0x20 && !matches!(c, '\t' | '\n' | '\r')) || v == 0x7f || (0x80..0xa0).contains(&v)
}

/// Strip C0/C1 control characters (except tab/newline/CR) from untrusted text
/// before it reaches logs or JSON output.
fn sanitize_text(s: &str) -> String {
    s.chars().filter(|c| !is_control_char(*c)).collect()
}

fn has_control_chars(s: &str) -> bool {
    s.chars().any(is_control_char)
}

/// Read a response body with a hard cap so a hostile server cannot make us
/// allocate without bound. Returns the raw bytes (no decompression).
fn read_body_limited(reader: impl io::Read, cap: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; DOWNLOAD_CHUNK];
    let mut reader = reader;
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        if buf.len() + n > cap {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("response exceeds {cap} bytes"),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn response_body_capped(resp: ureq::Response, cap: usize) -> Result<Vec<u8>> {
    let len = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<usize>().ok());
    if let Some(len) = len {
        if len > cap {
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::UnexpectedResponse(format!(
                    "response of {len} bytes exceeds the {cap}-byte safety cap"
                )),
            ));
        }
    }
    read_body_limited(resp.into_reader(), cap).map_err(|e| BridgeError::Io(e.to_string()))
}

fn body_to_json(bytes: &[u8]) -> Result<serde_json::Value> {
    // Some endpoints gzip even when not explicitly advertised — sniff the magic.
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        let mut dec = flate2::read::MultiGzDecoder::new(bytes);
        dec.read_to_end(&mut out)
            .map_err(|e| BridgeError::Io(format!("gzip decompression failed: {e}")))?;
        out
    } else {
        bytes.to_vec()
    };
    serde_json::from_slice(&bytes).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "invalid JSON response: {e}"
        )))
    })
}

/// One retryable HTTP call. Retries transient statuses (408/429/5xx) and
/// transport errors with 1s/2s backoff; permanent statuses surface as
/// honest errors with a sanitized body snippet.
fn hub_call<F>(what: &str, mut f: F) -> Result<ureq::Response>
where
    F: FnMut() -> std::result::Result<ureq::Response, ureq::Error>,
{
    let mut delay = std::time::Duration::from_secs(1);
    for attempt in 0..HUB_RETRIES {
        match f() {
            Ok(resp) => return Ok(resp),
            Err(ureq::Error::Status(code, resp)) => {
                // 416 is a resume negotiation outcome, not a provider failure.
                // Let download callers handle it (restart cleanly) while keeping
                // normal provider calls honest about permanent statuses.
                if code == 416 {
                    return Ok(resp);
                }
                if is_retryable_status(code) && attempt + 1 < HUB_RETRIES {
                    eprintln!(
                        "[firmware-hub] {what}: HTTP {code}, retrying in {}s ({}/{})",
                        delay.as_secs(),
                        attempt + 1,
                        HUB_RETRIES - 1
                    );
                    std::thread::sleep(delay);
                    delay *= 2;
                    continue;
                }
                return Err(hub_error_from(ureq::Error::Status(code, resp)));
            }
            Err(e) => {
                if attempt + 1 < HUB_RETRIES {
                    eprintln!(
                        "[firmware-hub] {what}: network error ({e}), retrying in {}s ({}/{})",
                        delay.as_secs(),
                        attempt + 1,
                        HUB_RETRIES - 1
                    );
                    std::thread::sleep(delay);
                    delay *= 2;
                    continue;
                }
                return Err(hub_error_from(e));
            }
        }
    }
    unreachable!("retry loop always returns")
}

/// Which redirect targets a download may hop to.
#[derive(Clone, Copy)]
enum RedirectPolicy {
    /// HTTPS only, any host (S3/Apple/Xiaomi CDNs).
    HttpsOnly,
    /// Google OTA: initial URL must be android.googleapis.com under
    /// /packages/ota[/api]/; redirects may hop to *.gvt1.com under /packages/.
    GoogleOta,
}

/// Minimal URL sanity parse: (scheme_lower, host_lower, path).
fn split_url(url: &str) -> Option<(String, String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    // Reject userinfo — a hostile "https://android.googleapis.com@evil/…" URL.
    if authority.contains('@') {
        return None;
    }
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some((scheme, host, path.to_string()))
}

/// Transsion check-in URLs must be HTTPS on exactly android.googleapis.com
/// under /packages/ota/ or /packages/ota-api/ (bounded length, no controls).
fn is_allowed_ota_url(url: &str) -> bool {
    if url.len() > MAX_OTA_URL_LENGTH || has_control_chars(url) {
        return false;
    }
    match split_url(url) {
        Some((scheme, host, path)) => {
            scheme == "https"
                && host == "android.googleapis.com"
                && (path.starts_with("/packages/ota/") || path.starts_with("/packages/ota-api/"))
        }
        None => false,
    }
}

/// Redirect hops for Google OTA objects may land on .gvt1.com delivery
/// subdomains, but only under /packages/.
fn is_allowed_ota_redirect(url: &str) -> bool {
    if url.len() > MAX_OTA_URL_LENGTH || has_control_chars(url) {
        return false;
    }
    match split_url(url) {
        Some((scheme, host, path)) => {
            scheme == "https"
                && (host == "android.googleapis.com" || host.ends_with(".gvt1.com"))
                && path.starts_with("/packages/")
        }
        None => false,
    }
}

fn policy_allows(policy: RedirectPolicy, url: &str) -> Result<()> {
    let ok = match policy {
        RedirectPolicy::HttpsOnly => split_url(url).map(|(s, _, _)| s == "https").unwrap_or(false),
        RedirectPolicy::GoogleOta => is_allowed_ota_redirect(url),
    };
    if ok {
        Ok(())
    } else {
        Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(format!(
                "refusing to follow redirect to untrusted URL: {}",
                sanitize_text(&url.chars().take(120).collect::<String>())
            )),
        ))
    }
}

/// Resolve a relative Location header against the current URL.
fn resolve_location(base: &str, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.is_empty() {
        return None;
    }
    if loc.contains("://") {
        return Some(loc.to_string());
    }
    let (scheme, rest) = base.split_once("://")?;
    let authority = rest.split('/').next()?;
    if let Some(path) = loc.strip_prefix('/') {
        Some(format!("{scheme}://{authority}{path}"))
    } else {
        Some(format!("{scheme}://{authority}/{loc}"))
    }
}

// ---------------------------------------------------------------------------
// Shared download engine: <out>.part staging, optional Range resume, per-chunk
// flush, PROGRESS lines on stderr, size + checksum verification, atomic rename.
// ---------------------------------------------------------------------------

#[derive(Default)]
struct HubChecksums {
    md5: Option<String>,
    sha1: Option<String>,
    sha256: Option<String>,
}

impl HubChecksums {
    fn any(&self) -> bool {
        self.md5.is_some() || self.sha1.is_some() || self.sha256.is_some()
    }
}

struct HubDownload {
    url: String,
    headers: Vec<(String, String)>,
    policy: RedirectPolicy,
    expected_size: Option<u64>,
    checksums: HubChecksums,
    zip_eocd: bool,
    out_path: PathBuf,
    resume: bool,
}

/// Space actually free on the filesystem that holds `path` (available to
/// unprivileged users). Non-unix builds skip the check permissively.
#[cfg(unix)]
fn disk_free_bytes(path: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    let target = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(path);
    let c = CString::new(target.as_os_str().to_string_lossy().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat.f_bavail as u64 * stat.f_frsize as u64)
}

#[cfg(not(unix))]
fn disk_free_bytes(_path: &Path) -> io::Result<u64> {
    Ok(u64::MAX)
}

/// Disk precheck: refuse to start when the target filesystem obviously cannot
/// hold the download (known size + margin, or a floor when size is unknown).
fn precheck_disk_space(out_path: &Path, expected_size: Option<u64>) -> Result<()> {
    let required = match expected_size {
        Some(size) => size.saturating_add(DISK_MARGIN_BYTES),
        None => DISK_MIN_FREE_BYTES,
    };
    let free = disk_free_bytes(out_path).map_err(|e| {
        BridgeError::Io(format!("disk precheck failed for {}: {e}", out_path.display()))
    })?;
    if free < required {
        return Err(BridgeError::Io(format!(
            "insufficient disk space: {} bytes free, {} required for {}",
            free,
            required,
            out_path.display()
        )));
    }
    Ok(())
}

/// True when `data` is the tail of a zip containing a structurally consistent
/// End-Of-Central-Directory record (PK\x05\x06 + comment length that exactly
/// fills the remaining tail).
fn zip_tail_has_valid_eocd(data: &[u8]) -> bool {
    const SIG: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    if data.len() < 22 {
        return false;
    }
    // EOCD may be followed by a comment; scan back for the last record whose
    // declared comment length lands exactly at the end of the file.
    let window = &data[data.len().saturating_sub(ZIP_EOCD_WINDOW as usize)..];
    let Some(mut i) = window.len().checked_sub(22) else {
        return false;
    };
    loop {
        if window[i..i + 4] == SIG {
            let comment_len =
                u16::from_le_bytes([window[i + 20], window[i + 21]]) as usize;
            if i + 22 + comment_len == window.len() {
                return true;
            }
        }
        if i == 0 {
            return false;
        }
        i -= 1;
    }
}

fn file_tail_has_valid_eocd(path: &Path) -> Result<bool> {
    let mut f = std::fs::File::open(path)
        .map_err(|e| BridgeError::Io(format!("cannot reopen {}: {e}", path.display())))?;
    let len = f.metadata().map_err(|e| BridgeError::Io(e.to_string()))?.len();
    if len < 22 {
        return Ok(false);
    }
    let start = len.saturating_sub(ZIP_EOCD_WINDOW);
    f.seek(io::SeekFrom::Start(start))
        .map_err(|e| BridgeError::Io(e.to_string()))?;
    let mut data = Vec::new();
    f.read_to_end(&mut data)
        .map_err(|e| BridgeError::Io(e.to_string()))?;
    Ok(zip_tail_has_valid_eocd(&data))
}

/// Verify the completed download: exact size, any advertised checksums, and
/// (optionally) zip EOCD sanity. Returns a human summary of what verified.
fn verify_download(
    part: &Path,
    written: u64,
    job: &HubDownload,
    computed: &ComputedDigests,
) -> Result<String> {
    let mut notes = Vec::new();
    if let Some(total) = job.expected_size {
        if written != total {
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::ChecksumMismatch,
            ));
        }
        notes.push("size ok".to_string());
    }
    if let Some(_name) = computed.first_mismatch(&job.checksums) {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::ChecksumMismatch,
        ));
    } else if job.checksums.any() {
        notes.push("checksums ok".to_string());
    }
    if job.zip_eocd {
        if !file_tail_has_valid_eocd(part)? {
            return Err(BridgeError::Firmware(
                crate::error::FirmwareError::ArchiveError(
                    "downloaded package has no valid zip End-Of-Central-Directory record"
                        .to_string(),
                ),
            ));
        }
        notes.push("zip EOCD ok".to_string());
    }
    if notes.is_empty() {
        notes.push("size ok".to_string());
    }
    Ok(notes.join(", "))
}

/// On verification failure the .part is corrupt — delete it so a later
/// resume cannot build success on poisoned data. Cancellation (SIGTERM) by
/// contrast leaves the valid prefix untouched.
fn remove_corrupt_part(part: &Path, reason: &str) {
    let _ = std::fs::remove_file(part);
    eprintln!("[firmware-hub] discarded partial download ({reason})");
}

struct ComputedDigests {
    md5: Option<String>,
    sha1: Option<String>,
    sha256: Option<String>,
}

impl ComputedDigests {
    /// First advertised digest that does NOT match the computed one.
    fn first_mismatch(&self, expected: &HubChecksums) -> Option<&'static str> {
        let eq = |a: &Option<String>, b: &Option<String>| {
            a.as_deref()
                .zip(b.as_deref())
                .map(|(a, b)| a.eq_ignore_ascii_case(b))
                .unwrap_or(true)
        };
        if !eq(&self.md5, &expected.md5) {
            return Some("md5");
        }
        if !eq(&self.sha1, &expected.sha1) {
            return Some("sha1");
        }
        if !eq(&self.sha256, &expected.sha256) {
            return Some("sha256");
        }
        None
    }
}

/// Stream `resp` into `part_path`, hashing and reporting progress; returns
/// (bytes_written, digests). Writes are flushed per chunk so a SIGTERM
/// cancellation leaves a consistent partial file behind.
#[cfg(test)]
fn resume_negotiation(status: u16, content_range: &str, start_offset: u64) -> (bool, u64) {
    if status == 416 {
        (false, 0)
    } else if status == 200 {
        (false, 0)
    } else if status == 206 {
        let agrees = content_range
            .strip_prefix("bytes ")
            .and_then(|rest| rest.split('-').next())
            .and_then(|s| s.parse::<u64>().ok())
            .map(|s| s == start_offset)
            .unwrap_or(false);
        if agrees { (true, start_offset) } else { (false, 0) }
    } else {
        (false, 0)
    }
}

fn stream_response_to_file(
    resp: ureq::Response,
    part_path: &Path,
    start_offset: u64,
    append: bool,
    expected_total: Option<u64>,
) -> Result<(u64, ComputedDigests)> {
    use md5::Digest;
    use std::io::Read;
    use std::io::Write;

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .append(append)
        .open(part_path)
        .map_err(|e| BridgeError::Io(format!("cannot open {}: {e}", part_path.display())))?;

    let mut md5 = md5::Md5::new();
    let mut sha1 = sha1::Sha1::new();
    let mut sha256 = sha2::Sha256::new();

    // When resuming, fold the already-downloaded prefix into the digests so
    // final checksum verification covers the whole file, not just this run.
    let mut prefix_bytes = 0u64;
    if append && start_offset > 0 {
        let mut prefix = std::fs::File::open(part_path)
            .map_err(|e| BridgeError::Io(format!("cannot reopen partial {}: {e}", part_path.display())))?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = prefix.read(&mut buf).map_err(|e| BridgeError::Io(e.to_string()))?;
            if n == 0 {
                break;
            }
            md5.update(&buf[..n]);
            sha1.update(&buf[..n]);
            sha256.update(&buf[..n]);
            prefix_bytes += n as u64;
        }
        if prefix_bytes != start_offset {
            return Err(BridgeError::Io(format!(
                "partial file {} changed underneath us ({} != {})",
                part_path.display(),
                prefix_bytes,
                start_offset
            )));
        }
    }

    let total_label = expected_total.map(|t| t.to_string()).unwrap_or_else(|| "?".into());
    let mut response_bytes = 0u64;
    let mut reader = resp.into_reader();
    let mut chunk = vec![0u8; DOWNLOAD_CHUNK];
    let mut last = std::time::Instant::now() - PROGRESS_INTERVAL;
    let mut last_mark = prefix_bytes;
    eprintln!("PROGRESS {prefix_bytes}/{total_label}");
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| BridgeError::Io(format!("download interrupted: {e}")))?;
        if n == 0 {
            break;
        }
        md5.update(&chunk[..n]);
        sha1.update(&chunk[..n]);
        sha256.update(&chunk[..n]);
        file.write_all(&chunk[..n])
            .map_err(|e| BridgeError::Io(format!("write failed: {e}")))?;
        file.flush()
            .map_err(|e| BridgeError::Io(format!("flush failed: {e}")))?;
        response_bytes += n as u64;
        let total_bytes = prefix_bytes + response_bytes;
        let now = std::time::Instant::now();
        if now.duration_since(last) >= PROGRESS_INTERVAL
            || total_bytes - last_mark >= PROGRESS_STEP_BYTES
        {
            eprintln!("PROGRESS {total_bytes}/{total_label}");
            last = now;
            last_mark = total_bytes;
        }
    }
    let written = prefix_bytes + response_bytes;
    eprintln!("PROGRESS {written}/{total_label}");
    file.sync_all()
        .map_err(|e| BridgeError::Io(format!("fsync failed: {e}")))?;

    Ok((
        if append { response_bytes } else { written },
        ComputedDigests {
            md5: Some(to_hex(&md5.finalize())),
            sha1: Some(to_hex(&sha1.finalize())),
            sha256: Some(to_hex(&sha256.finalize())),
        },
    ))
}

/// Full download pipeline: disk precheck → .part staging (with Range resume
/// when the server cooperates) → verification → atomic rename.
fn run_hub_download(job: &HubDownload) -> Result<String> {
    let agent = hub_agent_no_redirects();
    let part_path = PathBuf::from(format!("{}.part", job.out_path.display()));
    precheck_disk_space(&job.out_path, job.expected_size)?;
    if let Some(parent) = job.out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| BridgeError::Io(format!("cannot create {}: {e}", parent.display())))?;
        }
    }

    let mut start_offset = 0u64;
    if job.resume {
        if let Ok(meta) = std::fs::metadata(&part_path) {
            let len = meta.len();
            if let Some(expected) = job.expected_size {
                if len > expected {
                    let _ = std::fs::remove_file(&part_path);
                } else if len == expected && expected > 0 {
                    // Already complete — verify and finalize without transfer.
                    eprintln!("[firmware-hub] resuming: {} already complete, verifying", part_path.display());
                    let computed = hash_file(&part_path)?;
                    let note = verify_download(&part_path, len, job, &computed)?;
                    std::fs::rename(&part_path, &job.out_path)
                        .map_err(|e| BridgeError::Io(format!("rename failed: {e}")))?;
                    return Ok(download_summary(job, len, Some(note), &computed));
                } else {
                    start_offset = len;
                }
            } else if len > 0 {
                start_offset = len;
            }
        }
    }

    // Manual redirect following so every hop is policy-checked.
    let mut url = job.url.clone();
    let mut hops = 0usize;
    let resp = loop {
        policy_allows(job.policy, &url)?;
        let mut req = agent.get(&url);
        if start_offset > 0 {
            req = req.set("Range", &format!("bytes={start_offset}-"));
        }
        for (k, v) in &job.headers {
            req = req.set(k, v);
        }
        let resp = hub_call(&format!("GET {}", sanitize_text(&url)), || req.clone().call())?;
        let status = resp.status();
        if (300..400).contains(&status) {
            let loc = resp.header("Location").map(|s| s.to_string());
            drop(resp);
            hops += 1;
            if hops > 5 {
                return Err(BridgeError::Protocol(
                    crate::error::ProtocolError::UnexpectedResponse(
                        "more than 5 redirect hops".to_string(),
                    ),
                ));
            }
            url = match resolve_location(&url, loc.as_deref().unwrap_or("")) {
                Some(u) => u,
                None => {
                    return Err(BridgeError::Protocol(
                        crate::error::ProtocolError::UnexpectedResponse(
                            "redirect without Location header".to_string(),
                        ),
                    ));
                }
            };
            continue;
        }
        break resp;
    };

    let status = resp.status();
    if status == 416 && start_offset > 0 {
        eprintln!(
            "[firmware-hub] HTTP 416 at resume offset {start_offset}; restarting from 0"
        );
        let _ = std::fs::remove_file(&part_path);
        let mut restart = agent.get(&url);
        for (k, v) in &job.headers {
            restart = restart.set(k, v);
        }
        let resp = hub_call(&format!("GET {} (resume restart)", sanitize_text(&url)), || {
            restart.clone().call()
        })?;
        let resp_status = resp.status();
        if !(200..300).contains(&resp_status) {
            return Err(hub_error_from(ureq::Error::Status(resp_status, resp)));
        }
        if resp_status != 200 {
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::UnexpectedResponse(format!(
                    "resume restart unexpectedly returned HTTP {resp_status}; expected 200"
                )),
            ));
        }
        // Re-enter the negotiation with a zero offset and a fresh 200 response.
        let resp = resp;
        let total = resp
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok());
        let expected = match (job.expected_size, total) {
            (Some(a), Some(b)) => {
                if a != b {
                    eprintln!(
                        "[firmware-hub] warning: advertised size {a} != Content-Length {b}; trusting Content-Length"
                    );
                }
                Some(b)
            }
            (Some(a), None) => Some(a),
            (None, b) => b,
        };
        if let Some(t) = expected {
            if t == 0 {
                return Err(BridgeError::Protocol(
                    crate::error::ProtocolError::UnexpectedResponse(
                        "server reported an empty download (Content-Length 0)".to_string(),
                    ),
                ));
            }
        }
        eprintln!(
            "[firmware-hub] downloading {} → {} ({}{})",
            sanitize_text(&url),
            job.out_path.display(),
            expected.map(|t| format!("{t} bytes")).unwrap_or_else(|| "unknown size".into()),
            ""
        );
        let (written, computed) = stream_response_to_file(resp, &part_path, 0, false, expected)?;
        if let Some(t) = expected {
            if written != t {
                remove_corrupt_part(&part_path, "size mismatch");
                return Err(BridgeError::Protocol(
                    crate::error::ProtocolError::UnexpectedResponse(format!(
                        "transfer ended early: {written}/{t} bytes"
                    )),
                ));
            }
        }
        let note = match verify_download(&part_path, written, job, &computed) {
            Ok(n) => n,
            Err(e) => { remove_corrupt_part(&part_path, &e.to_string()); return Err(e); }
        };
        std::fs::rename(&part_path, &job.out_path)
            .map_err(|e| BridgeError::Io(format!("rename {} → {}: {e}", part_path.display(), job.out_path.display())))?;
        eprintln!("[firmware-hub] done: {} ({note})", job.out_path.display());
        return Ok(download_summary(job, written, Some(note), &computed));
    }
    if !(200..300).contains(&status) {
        let err = hub_error_from(ureq::Error::Status(status, resp));
        return Err(err);
    }

    // Resume negotiation: 206 must agree with our offset; a plain 200 means
    // the server ignored Range — restart cleanly.
    let mut append = start_offset > 0;
    let mut total = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok());
    if append {
        if status == 206 {
            let crange = resp.header("Content-Range").unwrap_or("").to_string();
            // "bytes {start}-{end}/{total}"
            let ok = crange
                .strip_prefix("bytes ")
                .and_then(|rest| rest.split('-').next())
                .and_then(|s| s.parse::<u64>().ok())
                .map(|s| s == start_offset)
                .unwrap_or(false);
            if !ok {
                eprintln!(
                    "[firmware-hub] Content-Range '{crange}' disagrees with resume offset {start_offset}; restarting from 0"
                );
                append = false;
                start_offset = 0;
                total = None;
            } else if let Some(t) = crange.rsplit('/').next().and_then(|s| s.parse::<u64>().ok()) {
                total = Some(t);
            }
        } else if status == 416 {
            // Offset beyond the end: the part may be stale — restart.
            append = false;
            start_offset = 0;
            total = None;
        } else {
            // 200: server ignored Range.
            append = false;
            start_offset = 0;
        }
    }
    if !append {
        std::fs::remove_file(&part_path).ok();
    }

    let expected = match (job.expected_size, total) {
        (Some(a), Some(b)) => {
            if a != b {
                eprintln!(
                    "[firmware-hub] warning: advertised size {a} != Content-Length {b}; trusting Content-Length"
                );
            }
            Some(b)
        }
        (Some(a), None) => Some(a),
        (None, b) => b,
    };
    if let Some(t) = expected {
        if t == 0 {
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::UnexpectedResponse(
                    "server reported an empty download (Content-Length 0)".to_string(),
                ),
            ));
        }
    }

    eprintln!(
        "[firmware-hub] downloading {} → {} ({}{})",
        sanitize_text(&url),
        job.out_path.display(),
        expected.map(|t| format!("{t} bytes")).unwrap_or_else(|| "unknown size".into()),
        if append { format!(", resuming at {start_offset}") } else { String::new() },
    );

    let (written, computed) = stream_response_to_file(resp, &part_path, start_offset, append, expected)?;

    let total_written = if append { start_offset + written } else { written };
    if let Some(t) = expected {
        if total_written != t {
            remove_corrupt_part(&part_path, "size mismatch");
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::UnexpectedResponse(format!(
                    "transfer ended early: {total_written}/{t} bytes"
                )),
            ));
        }
    }
    let note = match verify_download(&part_path, total_written, job, &computed) {
        Ok(n) => n,
        Err(e) => {
            remove_corrupt_part(&part_path, &e.to_string());
            return Err(e);
        }
    };
    std::fs::rename(&part_path, &job.out_path)
        .map_err(|e| BridgeError::Io(format!("rename {} → {}: {e}", part_path.display(), job.out_path.display())))?;
    eprintln!("[firmware-hub] done: {} ({note})", job.out_path.display());
    Ok(download_summary(job, total_written, Some(note), &computed))
}

fn hash_file(path: &Path) -> Result<ComputedDigests> {
    use md5::Digest;
    use std::io::Read;
    let mut f = std::fs::File::open(path)
        .map_err(|e| BridgeError::Io(format!("cannot open {}: {e}", path.display())))?;
    let mut md5 = md5::Md5::new();
    let mut sha1 = sha1::Sha1::new();
    let mut sha256 = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| BridgeError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        md5.update(&buf[..n]);
        sha1.update(&buf[..n]);
        sha256.update(&buf[..n]);
    }
    Ok(ComputedDigests {
        md5: Some(to_hex(&md5.finalize())),
        sha1: Some(to_hex(&sha1.finalize())),
        sha256: Some(to_hex(&sha256.finalize())),
    })
}

fn download_summary(
    job: &HubDownload,
    written: u64,
    note: Option<String>,
    computed: &ComputedDigests,
) -> String {
    let json = serde_json::json!({
        "path": job.out_path.display().to_string(),
        "size_bytes": written,
        "verified": note,
        "checksums": {
            "md5": computed.md5,
            "sha1": computed.sha1,
            "sha256": computed.sha256,
        },
    });
    serde_json::to_string(&json).unwrap_or_else(|_| job.out_path.display().to_string())
}

// ---------------------------------------------------------------------------
// Cross-provider JSON contract + CLI arg plumbing
// ---------------------------------------------------------------------------

/// Every provider check/details result renders through this shape:
/// {"brand","model","region","version","build","size_bytes","filename","url",
///  "signed","found","checksums":{"md5","sha1","sha256"},"extra":{}}
struct HubResult {
    brand: &'static str,
    model: String,
    region: String,
    version: Option<String>,
    build: Option<String>,
    size_bytes: u64,
    filename: Option<String>,
    url: Option<String>,
    signed: Option<bool>,
    found: bool,
    checksums: HubChecksums,
    extra: serde_json::Map<String, serde_json::Value>,
}

impl HubResult {
    fn render(&self) -> Result<String> {
        let json = serde_json::json!({
            "brand": self.brand,
            "model": self.model,
            "region": self.region,
            "version": self.version,
            "build": self.build,
            "size_bytes": self.size_bytes,
            "filename": self.filename,
            "url": self.url,
            "signed": self.signed,
            "found": self.found,
            "checksums": {
                "md5": self.checksums.md5,
                "sha1": self.checksums.sha1,
                "sha256": self.checksums.sha256,
            },
            "extra": self.extra,
        });
        Ok(serde_json::to_string(&json)?)
    }
}

/// Flattened CLI args: positionals plus `--flag value` / `--flag=value` pairs.
struct HubArgs {
    positionals: Vec<String>,
    flags: std::collections::HashMap<String, String>,
}

impl HubArgs {
    fn parse(args: &[String]) -> HubArgs {
        let mut positionals = Vec::new();
        let mut flags = std::collections::HashMap::new();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if let Some(rest) = a.strip_prefix("--") {
                if let Some((k, v)) = rest.split_once('=') {
                    flags.insert(k.to_ascii_lowercase(), v.to_string());
                } else if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                    flags.insert(rest.to_ascii_lowercase(), args[i + 1].clone());
                    i += 1;
                } else {
                    flags.insert(rest.to_ascii_lowercase(), String::new());
                }
            } else {
                positionals.push(a.clone());
            }
            i += 1;
        }
        HubArgs { positionals, flags }
    }

    fn flag(&self, name: &str) -> Option<&str> {
        self.flags.get(name).map(|s| s.as_str()).filter(|s| !s.is_empty())
    }

    /// Flag value, falling back to the Nth positional (0-based).
    fn flag_or_positional(&self, name: &str, index: usize) -> Option<String> {
        self.flag(name)
            .map(|s| s.to_string())
            .or_else(|| self.positionals.get(index).cloned())
    }

    fn require(&self, name: &str) -> Result<String> {
        self.flag(name).map(|s| s.to_string()).ok_or_else(|| {
            BridgeError::InvalidArgument(format!("missing required option --{name} <value>"))
        })
    }
}

// ---------------------------------------------------------------------------
// Provider: Transsion (Tecno / Infinix / itel) — Google device check-in OTA
// ---------------------------------------------------------------------------

/// Canonical Android build tags (documented protocol knowledge).
const TRANSSION_BUILD_TAGS: &[(&str, &str)] = &[
    ("13", "TP1A.220624.014"),
    ("14", "UP1A.231005.007"),
    ("15", "AP3A.240905.015.A2"),
    ("16", "BP2A.250605.031.A3"),
];

/// Some regional variants build under a modified product base (e.g. the
/// Infinix X6857 IN region builds as X6857B). Sourced from the reference
/// prober's device configs; `--product-base` selects the base, the table
/// applies the regional rewrite.
const TRANSSION_REGION_BASE_OVERRIDES: &[(&str, &str, &str)] = &[("X6857", "IN", "X6857B")];

/// Human-readable region names for the details card.
const TRANSSION_REGION_NAMES: &[(&str, &str)] = &[
    ("GL", "Global - GL Market"),
    ("OP", "Global - OP Market"),
    ("OP-M1", "Global - OP-M1 Market"),
    ("RU", "Russia - RU Market"),
    ("IN", "India - IN Market"),
    ("EU", "Europe - EU Market"),
    ("TR", "Turkey - TR Market"),
    ("OPPJ", "Global - OPPJ Market"),
    ("COCL", "Columbia - COCL Market"),
];

const TRANSSION_CHECKIN_URL: &str = "https://android.googleapis.com/checkin";

/// Per-check-in device identity (randomized, pinned per attempt).
struct TranssionIdentity {
    imei: String,
    digest: String,
    mac: String,
    serial: String,
}

struct TranssionIdentityInputs {
    oem: String,
    product_base: String,
    region: String,
    android_version: String,
    build_tag: String,
    incremental: String,
}

impl TranssionIdentity {
    fn random() -> TranssionIdentity {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        let digits = |rng: &mut rand::rngs::ThreadRng, n: usize, first_nonzero: bool| -> String {
            let mut s = String::with_capacity(n);
            for i in 0..n {
                if i == 0 && first_nonzero {
                    s.push((b'1' + rng.gen_range(0..9)) as char);
                } else {
                    s.push((b'0' + rng.gen_range(0..10)) as char);
                }
            }
            s
        };
        let hex = |rng: &mut rand::rngs::ThreadRng, n: usize| -> String {
            (0..n).map(|_| format!("{:x}", rng.gen_range(0..16))).collect()
        };
        TranssionIdentity {
            imei: digits(&mut rng, 15, true),
            digest: format!("1-{}", hex(&mut rng, 40)),
            mac: hex(&mut rng, 12),
            serial: hex(&mut rng, 8),
        }
    }
}

/// Resolve the canonical build tag for an Android version, or honor an
/// explicit `--build-tag` override.
fn transsion_resolve_build_tag(android_version: &str, explicit: Option<&str>) -> Result<String> {
    if let Some(tag) = explicit {
        if tag.is_empty() || tag.contains('/') || tag.contains(':') {
            return Err(BridgeError::InvalidArgument(
                "invalid --build-tag (empty or contains '/' or ':')".to_string(),
            ));
        }
        return Ok(tag.to_string());
    }
    TRANSSION_BUILD_TAGS
        .iter()
        .find(|(v, _)| *v == android_version)
        .map(|(_, tag)| tag.to_string())
        .ok_or_else(|| {
            BridgeError::InvalidArgument(format!(
                "no canonical build tag known for Android {android_version:?}; pass --build-tag explicitly"
            ))
        })
}

/// Per-region product-base rewrite (X6857 + IN → X6857B).
fn transsion_region_base_override<'a>(product_base: &'a str, region: &str) -> &'a str {
    TRANSSION_REGION_BASE_OVERRIDES
        .iter()
        .find(|(base, reg, _)| *base == product_base && *reg == region)
        .map(|(_, _, new)| *new)
        .unwrap_or(product_base)
}

/// Device prefix rule: every OEM prefixes the device name with itself, except
/// exactly "Itel" which builds as lowercase "itel".
fn transsion_device_prefix(oem: &str) -> &str {
    if oem == "Itel" {
        "itel"
    } else {
        oem
    }
}

/// Build the Android fingerprint string sent as the check-in build id.
fn transsion_fingerprint(inputs: &TranssionIdentityInputs) -> Result<String> {
    let base = transsion_region_base_override(&inputs.product_base, &inputs.region);
    let product = format!("{base}-{}", inputs.region);
    let device = format!("{}-{}", transsion_device_prefix(&inputs.oem), base);
    let fp = format!(
        "{}/{}/{}:{}/{}/{}:user/release-keys",
        inputs.oem, product, device, inputs.android_version, inputs.build_tag, inputs.incremental
    );
    if fp.len() > MAX_FINGERPRINT_LENGTH {
        return Err(BridgeError::InvalidArgument(
            "constructed fingerprint exceeds the protocol cap".to_string(),
        ));
    }
    Ok(fp)
}

// --- hand-rolled protobuf encoding (AndroidCheckinRequest) -----------------

fn pb_put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn pb_put_key(out: &mut Vec<u8>, field: u32, wire_type: u32) {
    pb_put_varint(out, ((field as u64) << 3) | wire_type as u64);
}

fn pb_put_varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
    pb_put_key(out, field, 0);
    pb_put_varint(out, v);
}

fn pb_put_bytes_field(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    pb_put_key(out, field, 2);
    pb_put_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn pb_put_string_field(out: &mut Vec<u8>, field: u32, s: &str) {
    pb_put_bytes_field(out, field, s.as_bytes());
}

/// Encode the gzipped AndroidCheckinRequest body exactly as the protocol
/// expects (field numbers per the researched spec).
fn transsion_build_checkin(identity: &TranssionIdentity, fingerprint: &str, device: &str) -> Vec<u8> {
    // AndroidBuildProto: 1 id (fingerprint), 7 timestamp, 9 device.
    let mut build = Vec::new();
    pb_put_string_field(&mut build, 1, fingerprint);
    pb_put_varint_field(&mut build, 7, 0);
    pb_put_string_field(&mut build, 9, device);

    // AndroidCheckinProto: 1 build, 8 roaming, 9 userNumber, 14 deviceType,
    // 18 voiceCapable (explicit false).
    let mut checkin = Vec::new();
    pb_put_bytes_field(&mut checkin, 1, &build);
    pb_put_string_field(&mut checkin, 8, "WIFI::");
    pb_put_varint_field(&mut checkin, 9, 0);
    pb_put_varint_field(&mut checkin, 14, 2);
    pb_put_varint_field(&mut checkin, 18, 0);

    // AndroidCheckinRequest.
    let mut req = Vec::new();
    pb_put_string_field(&mut req, 1, &identity.imei);
    pb_put_varint_field(&mut req, 2, 0);
    pb_put_string_field(&mut req, 3, &identity.digest);
    pb_put_bytes_field(&mut req, 4, &checkin);
    pb_put_string_field(&mut req, 6, "en-US");
    pb_put_string_field(&mut req, 9, &identity.mac); // repeated macAddr, one entry
    pb_put_string_field(&mut req, 12, "America/New_York");
    pb_put_varint_field(&mut req, 14, 3); // version
    pb_put_string_field(&mut req, 16, &identity.serial);
    pb_put_string_field(&mut req, 19, "wifi"); // repeated macAddrType
    pb_put_varint_field(&mut req, 20, 0); // fragment
    pb_put_varint_field(&mut req, 22, 0); // userSerialNumber
    pb_put_varint_field(&mut req, 29, 1); // fetchSystemUpdates

    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&req)
        .expect("gzip encode of an in-memory buffer cannot fail");
    gz.finish().expect("gzip encode of an in-memory buffer cannot fail")
}

/// A decoded check-in response setting: field 5 = repeated GservicesSetting
/// {1: name bytes, 2: value bytes}.
fn transsion_parse_settings(body: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut settings = Vec::new();
    for (field, wire, value) in pb_walk(body) {
        if field == 5 && wire == 2 {
            let mut name = Vec::new();
            let mut val = Vec::new();
            for (f2, w2, v2) in pb_walk(&value) {
                match (f2, w2) {
                    (1, 2) => name = v2,
                    (2, 2) => val = v2,
                    _ => {}
                }
            }
            settings.push((name, val));
        }
    }
    Ok(settings)
}

/// Decode one protobuf message into (field, wire_type, payload) triples.
/// Varint payloads carry the raw varint value; length-delimited payloads are
/// the raw bytes; groups are unsupported (none used by these messages).
fn pb_walk(data: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let (key, next) = match pb_read_varint(data, i) {
            Some(v) => v,
            None => break,
        };
        i = next;
        let field = (key >> 3) as u32;
        let wire = (key & 7) as u32;
        match wire {
            0 => {
                if let Some((v, next)) = pb_read_varint(data, i) {
                    let mut buf = Vec::new();
                    pb_put_varint(&mut buf, v);
                    out.push((field, wire, buf));
                    i = next;
                } else {
                    break;
                }
            }
            1 => {
                if i + 8 <= data.len() {
                    out.push((field, wire, data[i..i + 8].to_vec()));
                    i += 8;
                } else {
                    break;
                }
            }
            2 => {
                if let Some((len, next)) = pb_read_varint(data, i) {
                    let len = len as usize;
                    if next + len <= data.len() {
                        out.push((field, wire, data[next..next + len].to_vec()));
                        i = next + len;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            5 => {
                if i + 4 <= data.len() {
                    out.push((field, wire, data[i..i + 4].to_vec()));
                    i += 4;
                } else {
                    break;
                }
            }
            _ => break, // group wire types: not used here
        }
    }
    out
}

fn pb_read_varint(data: &[u8], start: usize) -> Option<(u64, usize)> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    let mut i = start;
    loop {
        if i >= data.len() || shift >= 64 {
            return None;
        }
        let byte = data[i];
        i += 1;
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Some((value, i));
        }
        shift += 7;
    }
}

/// Conflicting repeated settings must fail closed; identical duplicates are
/// harmless. Returns Err on conflict.
fn transsion_take_setting<'a>(
    name: &str,
    current: &'a mut Option<String>,
    incoming: String,
) -> Result<()> {
    if let Some(prev) = current {
        if *prev != incoming {
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::UnexpectedResponse(format!(
                    "conflicting update {name} values in check-in response"
                )),
            ));
        }
        return Ok(());
    }
    *current = Some(incoming);
    Ok(())
}

struct TranssionUpdate {
    url: Option<String>,
    title: Option<String>,
    description: Option<String>,
    size: Option<u64>,
}

fn transsion_decode_gzip(body: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut dec = flate2::read::MultiGzDecoder::new(body);
    dec.read_to_end(&mut out)
        .map_err(|e| BridgeError::Io(format!("gzip decompression of check-in response failed: {e}")))?;
    Ok(out)
}

/// POST the check-in and parse AndroidCheckinResponse settings into an
/// update record. Absence of update_url is a successful "no update".
fn transsion_check(
    model: &str,
    android_version: &str,
    build_tag: &str,
    inputs: &TranssionIdentityInputs,
    identity: &TranssionIdentity,
) -> Result<TranssionUpdate> {
    let fingerprint = transsion_fingerprint(inputs)?;
    // AndroidBuildProto.device is "{prefix}-{base}" — same as the fingerprint
    // device segment.
    let device = format!(
        "{}-{}",
        transsion_device_prefix(&inputs.oem),
        transsion_region_base_override(&inputs.product_base, &inputs.region)
    );
    let gzipped = transsion_build_checkin(identity, &fingerprint, &device);

    let agent = hub_agent();
    let ua = format!(
        "Dalvik/2.1.0 (Linux; U; Android {android_version}; {model} Build/{build_tag})"
    );
    let resp = hub_call("transsion check-in", || {
        agent
            .post(TRANSSION_CHECKIN_URL)
            .set("content-type", "application/x-protobuffer")
            .set("content-encoding", "gzip")
            .set("accept-encoding", "gzip, deflate")
            .set("user-agent", &ua)
            .send_bytes(&gzipped)
    })?;
    let status = resp.status();
    if !(200..300).contains(&status) {
        return Err(hub_error_from(ureq::Error::Status(status, resp)));
    }
    let body = response_body_capped(resp, MAX_RESPONSE_BYTES)?;
    let raw = if body.starts_with(&[0x1f, 0x8b]) {
        transsion_decode_gzip(&body)?
    } else {
        body
    };
    let settings = transsion_parse_settings(&raw)?;

    let mut url: Option<String> = None;
    let mut title: Option<String> = None;
    let mut description: Option<String> = None;
    let mut size_str: Option<String> = None;
    for (name_bytes, value_bytes) in settings {
        let value = String::from_utf8_lossy(&value_bytes).to_string();
        if name_bytes == b"update_url"
            || value_bytes.windows(OTA_PREFIX.len()).any(|w| w == OTA_PREFIX)
        {
            let candidate = value.trim().to_string();
            if !candidate.is_empty() {
                if !is_allowed_ota_url(&candidate) {
                    eprintln!(
                        "[firmware-hub] ignoring update URL outside the trusted OTA origin: {:?}",
                        sanitize_text(&candidate.chars().take(120).collect::<String>())
                    );
                } else {
                    transsion_take_setting("url", &mut url, candidate)?;
                }
            }
            continue;
        }
        match name_bytes.as_slice() {
            b"update_title" => {
                let t = value.trim().to_string();
                if t.is_empty()
                    || t.len() > MAX_UPDATE_TITLE_LENGTH
                    || has_control_chars(&t)
                {
                    eprintln!("[firmware-hub] ignoring malformed update title.");
                } else {
                    transsion_take_setting("title", &mut title, t)?;
                }
            }
            b"update_description" => {
                let d = value.trim().to_string();
                if d.is_empty() || d.len() > MAX_UPDATE_DESCRIPTION_LENGTH {
                    eprintln!("[firmware-hub] ignoring malformed or oversized update description.");
                } else {
                    let cleaned: String = d
                        .chars()
                        .filter(|c| {
                            let v = *c as u32;
                            !(v < 0x20 && !matches!(c, '\t' | '\n' | '\r'))
                                && v != 0x7f
                                && !(0x80..0xa0).contains(&v)
                        })
                        .collect();
                    transsion_take_setting("description", &mut description, cleaned)?;
                }
            }
            b"update_size" => {
                let s = value.trim().to_string();
                if s.is_empty() || s.len() > MAX_UPDATE_SIZE_LENGTH || has_control_chars(&s) {
                    eprintln!("[firmware-hub] ignoring malformed or oversized update size.");
                } else {
                    transsion_take_setting("size", &mut size_str, s)?;
                }
            }
            _ => {}
        }
    }
    let size = size_str.and_then(|s| s.parse::<u64>().ok());
    Ok(TranssionUpdate { url, title, description, size })
}

const OTA_PREFIX: &[u8] = b"https://android.googleapis.com/packages/ota";

// ---------------------------------------------------------------------------
// Provider: Oplus (OPPO / Realme / OnePlus) — BBK Query_Update + downloadCheck
// ---------------------------------------------------------------------------

/// Query_Update / update/v1 endpoints per RealmeUI generation and region
/// (row = rui, column = region gl|cn|in|eu).
fn oplus_endpoint(rui: u8, region: &str) -> Result<&'static str> {
    let ok = matches!(rui, 1..=3);
    if !ok {
        return Err(BridgeError::InvalidArgument(
            "--rui must be 1, 2 or 3".to_string(),
        ));
    }
    match (rui, region.to_ascii_lowercase().as_str()) {
        (1, "gl") => Ok("https://ifota.realmemobile.com/post/Query_Update"),
        (1, "cn") => Ok("https://iota.coloros.com/post/Query_Update"),
        (1, "in") => Ok("https://ifota-in.realmemobile.com/post/Query_Update"),
        (1, "eu") => Ok("https://ifota-eu.realmemobile.com/post/Query_Update"),
        (2, "gl") => Ok("https://component-ota-f.coloros.com/update/v1"),
        (2, "cn") => Ok("https://component-ota.coloros.com/update/v1"),
        (2, "in") => Ok("https://component-ota-in.coloros.com/update/v1"),
        (2, "eu") => Ok("https://component-ota-eu.coloros.com/update/v1"),
        (3, "gl") => Ok("https://component-ota-f.coloros.com/update/v2"),
        (3, "cn") => Ok("https://component-ota.coloros.com/update/v2"),
        (3, "in") => Ok("https://component-ota-in.coloros.com/update/v2"),
        (3, "eu") => Ok("https://component-ota-eu.coloros.com/update/v2"),
        _ => Err(BridgeError::InvalidArgument(
            "--region must be one of gl|cn|in|eu".to_string(),
        )),
    }
}

/// Public protocol key table (documented in the GPL reference).
const OPLUS_KEYS: [&str; 10] = [
    "oppo1997", "baed2017", "java7865", "231uiedn", "09e32ji6", "0oiu3jdy", "0pej387l",
    "2dkliuyt", "20odiuye", "87j3id7w",
];

/// Derive the 16-byte AES key from a 15-char pseudo key:
/// real = KEYS[int(K[0])] + K[4:12].
fn oplus_real_key(pseudo: &str) -> Result<[u8; 16]> {
    let bytes = pseudo.as_bytes();
    if bytes.len() != 15 || !bytes[0].is_ascii_digit() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(
                "invalid oplus pseudo key (need '<digit><14 chars>')".to_string(),
            ),
        ));
    }
    let idx = (bytes[0] - b'0') as usize;
    let tail = &pseudo[4..12];
    let mut key = [0u8; 16];
    key[..8].copy_from_slice(OPLUS_KEYS[idx].as_bytes());
    key[8..].copy_from_slice(tail.as_bytes());
    Ok(key)
}

/// Build the pseudo key embedded (in clear) at the end of every payload.
/// rui 1 uses letters+digits for the 14-char tail; rui ≥ 2 uses digits only.
fn oplus_pseudo_key(rui: u8) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let alphabet: &[u8] = if rui <= 1 {
        b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
    } else {
        b"0123456789"
    };
    let mut s = String::with_capacity(15);
    s.push((b'0' + rng.gen_range(0..10)) as char);
    for _ in 0..14 {
        let c = alphabet[rng.gen_range(0..alphabet.len())];
        s.push(c as char);
    }
    s
}

fn oplus_encrypt(rui: u8, plaintext: &str, pseudo: &str) -> Result<String> {
    let key = oplus_real_key(pseudo)?;
    let mut cipher_text = if rui <= 1 {
        // AES-128-ECB with PKCS#7 padding.
        use aes::cipher::{BlockModeEncrypt, KeyInit};
        use aes::cipher::block_padding::Pkcs7;
        let enc = ecb::Encryptor::<aes::Aes128>::new((&key).into());
        enc.encrypt_padded_vec::<Pkcs7>(plaintext.as_bytes())
    } else {
        // AES-128-CTR with the 128-bit big-endian counter seeded by
        // MD5(real key).
        use aes::cipher::{KeyIvInit, StreamCipher};
        let iv = oplus_ctr_iv(&key);
        let mut cipher = ctr::Ctr128BE::<aes::Aes128>::new((&key).into(), (&iv).into());
        let mut buf = plaintext.as_bytes().to_vec();
        cipher.apply_keystream(&mut buf);
        buf
    };
    use base64::Engine;
    let mut out = base64::engine::general_purpose::STANDARD.encode(&cipher_text);
    out.push_str(pseudo);
    cipher_text.zeroize();
    Ok(out)
}

fn oplus_decrypt(rui: u8, envelope: &str) -> Result<String> {
    if envelope.len() <= 15 {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(
                "oplus reply too short to carry a payload".to_string(),
            ),
        ));
    }
    let (b64_part, pseudo) = envelope.split_at(envelope.len() - 15);
    let key = oplus_real_key(pseudo)?;
    use base64::Engine;
    let cipher_text = base64::engine::general_purpose::STANDARD
        .decode(b64_part)
        .map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                "oplus reply is not valid base64: {e}"
            )))
        })?;
    if rui <= 1 {
        use aes::cipher::{BlockModeDecrypt, KeyInit};
        use aes::cipher::block_padding::Pkcs7;
        let dec = ecb::Decryptor::<aes::Aes128>::new((&key).into());
        let plain = dec
            .decrypt_padded_vec::<Pkcs7>(&cipher_text)
            .map_err(|_| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(
                    "oplus reply failed PKCS#7 unpadding (wrong key or corrupt body)".to_string(),
                ))
            })?;
        String::from_utf8(plain).map_err(|_| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(
                "oplus reply is not valid UTF-8 after decryption".to_string(),
            ))
        })
    } else {
        use aes::cipher::{KeyIvInit, StreamCipher};
        let iv = oplus_ctr_iv(&key);
        let mut cipher = ctr::Ctr128BE::<aes::Aes128>::new((&key).into(), (&iv).into());
        let mut buf = cipher_text;
        cipher.apply_keystream(&mut buf);
        String::from_utf8(buf).map_err(|_| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(
                "oplus reply is not valid UTF-8 after decryption".to_string(),
            ))
        })
    }
}

/// CTR nonce/initial counter = MD5(real key), read as a 128-bit big-endian int.
fn oplus_ctr_iv(key: &[u8; 16]) -> [u8; 16] {
    use md5::Digest;
    let mut h = md5::Md5::new();
    h.update(key);
    let digest: [u8; 16] = h.finalize().into();
    digest
}

trait ZeroizeVec {
    fn zeroize(&mut self);
}

impl ZeroizeVec for Vec<u8> {
    fn zeroize(&mut self) {
        for b in self.iter_mut() {
            *b = 0;
        }
    }
}

struct OplusUpdate {
    version: Option<String>,
    download_check_url: Option<String>,
}

/// Extract version + downloadCheck URL from the decrypted reply, tolerating
/// the field-name drift observed across BBK frontends.
fn oplus_parse_reply(reply: &serde_json::Value) -> Result<OplusUpdate> {
    let mut version = None;
    for key in ["version", "romVersion", "otaVersion", "softwareVersion"] {
        if let Some(v) = reply.get(key).and_then(|x| x.as_str()) {
            if !v.trim().is_empty() {
                version = Some(v.trim().to_string());
                break;
            }
        }
    }
    let mut url = None;
    for key in ["downloadCheck", "downloadCheckUrl", "downloadUrl", "url"] {
        if let Some(v) = reply.get(key).and_then(|x| x.as_str()) {
            let v = v.trim();
            if v.starts_with("http") {
                url = Some(v.to_string());
                break;
            }
        }
    }
    if url.is_none() {
        // Last resort: any string field that looks like a downloadCheck link.
        let candidate = reply.as_object().map(|o| {
            o.values().find_map(|v| {
                let s = v.as_str()?;
                (s.starts_with("https://") && s.contains("downloadCheck"))
                    .then(|| s.to_string())
            })
        }).flatten();
        url = candidate;
    }
    Ok(OplusUpdate {
        version,
        download_check_url: url,
    })
}

/// Build + encrypt the Query_Update body exactly as the protocol expects.
fn oplus_lookup(args: &HubArgs) -> Result<OplusUpdate> {
    let model = args.require("model")?;
    let ota_version = args.require("ota-version")?;
    let rui: u8 = args
        .require("rui")?
        .parse()
        .map_err(|_| BridgeError::InvalidArgument("--rui must be 1, 2 or 3".to_string()))?;
    let region = args
        .flag("region")
        .unwrap_or("gl")
        .to_ascii_lowercase();
    let endpoint = oplus_endpoint(rui, &region)?;

    let is_cn = region == "cn";
    let track_region = match region.as_str() {
        "cn" => "CN",
        "in" => "IN",
        _ => "GL",
    };
    let rom_prefix: String = ota_version.chars().take(15).collect();
    let carrier = if is_cn { "10010111" } else { "00011011" };
    let body = serde_json::json!({
        "language": if is_cn { "zh-CN" } else { "en-EN" },
        "romVersion": rom_prefix,
        "otaVersion": ota_version,
        "colorOSVersion": match rui { 1 => "7", 2 => "11", _ => "12" },
        "androidVersion": match rui { 1 => "10.0", 2 => "11.0", _ => "12.0" },
        "model": model,
        "productName": model,
        "operator": "unknown",
        "uRegion": track_region,
        "trackRegion": track_region,
        "imei": "000000000000000",
        "mode": "0",
        "registrationId": "unknown",
        "ota_register_trigger_id": "unknown",
        "deviceId": "unknown",
        "version": "2",
        "type": "1",
        "otaPrefix": rom_prefix,
        "isRealme": if model.to_ascii_uppercase().starts_with("RMX") { "1" } else { "0" },
        "time": "0",
        "canCheckSelf": "0",
    });
    let body_str = serde_json::to_string(&body)?;
    let pseudo = oplus_pseudo_key(rui);
    let params = oplus_encrypt(rui, &body_str, &pseudo)?;

    let payload = serde_json::json!({ "params": params });
    // rui 1 frontends predate the JSON envelope: the body is the envelope
    // serialized as text (content-type still JSON).
    let payload_bytes = if rui == 1 {
        payload.to_string().into_bytes()
    } else {
        serde_json::to_vec(&payload)?
    };

    let agent = hub_agent();
    let headers: [(&str, &str); 13] = [
        ("language", if is_cn { "zh-CN" } else { "en-EN" }),
        ("romVersion", &rom_prefix),
        ("otaVersion", &ota_version),
        ("androidVersion", match rui { 1 => "10.0", 2 => "11.0", _ => "12.0" }),
        ("colorOSVersion", match rui { 1 => "7", 2 => "11", _ => "12" }),
        ("model", &model),
        ("infVersion", "1"),
        ("operator", "unknown"),
        ("nvCarrier", carrier),
        ("uRegion", track_region),
        ("trackRegion", track_region),
        ("imei", "000000000000000"),
        ("mode", "0"),
    ];
    let resp = hub_call("oplus lookup", || {
        let mut req = agent
            .post(endpoint)
            .set("Accept", "application/json")
            .set("Content-Type", "application/json")
            .set("User-Agent", "NULL");
        for (k, v) in headers.iter() {
            req = req.set(k, v);
        }
        req.send_bytes(&payload_bytes)
    })?;
    let status = resp.status();
    if !(200..300).contains(&status) {
        return Err(hub_error_from(ureq::Error::Status(status, resp)));
    }
    let bytes = response_body_capped(resp, MAX_RESPONSE_BYTES)?;
    let reply: serde_json::Value = body_to_json(&bytes)?;

    if let Some(err) = reply.get("errMsg").filter(|v| !v.is_null()) {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(format!(
                "oplus server rejected the query: {}",
                sanitize_text(&err.to_string())
            )),
        ));
    }
    let resp_key = if rui == 1 { "resps" } else { "body" };
    let encrypted = reply
        .get(resp_key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                "oplus reply has no '{resp_key}' payload"
            )))
        })?;
    let plain = oplus_decrypt(rui, encrypted)?;
    let parsed: serde_json::Value = serde_json::from_str(&plain).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "decrypted oplus reply is not JSON: {e}"
        )))
    })?;
    oplus_parse_reply(&parsed)
}

fn oplus_supplied_url_is_download_check(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("downloadcheck") || lower.contains("download_check")
}

/// Resolve a downloadCheck URL into the real CDN object: HEAD with the
/// system-updater identity header, expect 302, never follow it here.
fn oplus_resolve_direct(download_check: &str) -> Result<String> {
    let agent = hub_agent_no_redirects();
    let resp = hub_call("oplus downloadCheck resolve", || {
        agent
            .head(download_check)
            .set("User-Agent", "Dalvik/2.1.0 (Linux; Android 16)")
            .set("userId", "oplus-ota|16002018")
            .set("Accept", "*/*")
            .set("Accept-Encoding", "identity")
            .call()
    })?;
    let status = resp.status();
    if !(300..400).contains(&status) {
        let err = hub_error_from(ureq::Error::Status(status, resp));
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(format!(
                "downloadCheck did not redirect (expected 302): {}",
                err
            )),
        ));
    }
    let loc = resp.header("Location").map(|s| s.to_string()).ok_or_else(|| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(
            "302 from downloadCheck carries no Location header".to_string(),
        ))
    })?;
    Ok(loc)
}

/// Fetch the MD5 the CDN advertises for the resolved object.
fn oplus_head_cdn(direct_url: &str) -> Result<(Option<String>, Option<u64>)> {
    let agent = hub_agent_no_redirects();
    let resp = hub_call("oplus CDN probe", || {
        agent
            .head(direct_url)
            .set("User-Agent", "Dalvik/2.1.0 (Linux; Android 16)")
            .set("Accept", "*/*")
            .set("Accept-Encoding", "identity")
            .call()
    })?;
    let md5 = resp
        .header("x-amz-meta-filemd5")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let size = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok());
    Ok((md5, size))
}

// ---------------------------------------------------------------------------
// Provider: Xiaomi / Redmi / Poco — c.mi.com community API + MIUI fullroms
// ---------------------------------------------------------------------------

const XIAOMI_API_BASE: &str = "https://sgp-api.buy.mi.com";
const XIAOMI_HEADERS: [(&str, &str); 4] = [
    ("Accept", "application/json, text/plain, */*"),
    ("Origin", "https://new.c.mi.com"),
    ("Referer", "https://new.c.mi.com/"),
    ("Accept-Language", "en-US,en;q=0.9"),
];

/// Codename region-suffix mapping (ordered longest-first, mirroring the
/// tracker's `get_region_code_from_codename`).
const XIAOMI_SUFFIX_REGIONS: &[(&str, &str)] = &[
    ("_eea_global", "eea"),
    ("_in_global", "in"),
    ("_in_rf_global", "in"),
    ("_id_global", "id"),
    ("_ru_global", "ru"),
    ("_tr_global", "tr"),
    ("_tw_global", "tw"),
    ("_jp_global", "jp"),
    ("_kr_global", "kr"),
    ("_global", "global"),
    ("-eea_global", "eea"),
    ("-in_global", "in"),
    ("-ru_global", "ru"),
    ("-tr_global", "tr"),
    ("-tw_global", "tw"),
    ("-id_global", "id"),
    ("-global", "global"),
    ("_eea", "eea"),
    ("_in", "in"),
    ("_id", "id"),
    ("_ru", "ru"),
    ("_tr", "tr"),
    ("_tw", "tw"),
    ("_jp", "jp"),
    ("_kr", "kr"),
    ("_global", "global"),
    ("-eea", "eea"),
    ("-in", "in"),
    ("-id", "id"),
    ("-ru", "ru"),
    ("-tr", "tr"),
    ("-tw", "tw"),
    ("-jp", "jp"),
    ("-kr", "kr"),
    ("-global", "global"),
];

/// Resolve a codename (optionally region-suffixed, e.g. `sweet_global`) to
/// its base codename and region. Un-suffixed codenames are China builds.
fn xiaomi_codename_region(codename: &str) -> (String, String) {
    let lower = codename.to_ascii_lowercase();
    for (suffix, region) in XIAOMI_SUFFIX_REGIONS {
        if let Some(base) = lower.strip_suffix(suffix) {
            if !base.is_empty() {
                return (base.to_string(), region.to_string());
            }
        }
    }
    (lower, "cn".to_string())
}

/// Device_list keys are "{phone_name}_{REGION}"; the region letter is the
/// filter the website exposes (Global/EEA/RU/TW/...).
fn normalize_xiaomi_branch(branch: &str) -> String {
    if branch.trim().eq_ignore_ascii_case("developer") {
        "developer".to_string()
    } else {
        "stable".to_string()
    }
}

fn normalize_xiaomi_phone_selection(phone_id: Option<&str>, phone_name: Option<&str>) -> (Option<String>, Option<String>) {
    let id = phone_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let name = phone_name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    (id, name)
}

fn xiaomi_key_region(key: &str) -> String {
    let region = key.rsplit('_').next().unwrap_or("").to_ascii_lowercase();
    match region.as_str() {
        "global" => "global".to_string(),
        "eea" => "eea".to_string(),
        "cn" => "cn".to_string(),
        "in" => "in".to_string(),
        "ru" => "ru".to_string(),
        "tr" => "tr".to_string(),
        "tw" => "tw".to_string(),
        "id" => "id".to_string(),
        "jp" => "jp".to_string(),
        "kr" => "kr".to_string(),
        other => other.to_string(),
    }
}

/// Human sizes from the API ("11G", "3.2G", "512M", "1234") to bytes.
fn xiaomi_human_size_to_bytes(s: &str) -> Option<u64> {
    let s = s.trim().trim_end_matches("B").trim().replace(' ', "");
    if s.is_empty() {
        return None;
    }
    let (num, mult) = match s.chars().last()? {
        'K' | 'k' => (&s[..s.len() - 1], 1024u64),
        'M' | 'm' => (&s[..s.len() - 1], 1024u64 * 1024),
        'G' | 'g' => (&s[..s.len() - 1], 1024u64 * 1024 * 1024),
        'T' | 't' => (&s[..s.len() - 1], 1024u64 * 1024 * 1024 * 1024),
        _ => (s.as_str(), 1),
    };
    num.trim().parse::<f64>().ok().map(|v| (v * mult as f64) as u64)
}

#[derive(Clone)]
struct XiaomiRom {
    version: String,
    url: String,
    filename: String,
    size: Option<u64>,
    branch: &'static str,
    region: String,
    codename: String,
    rom_type: &'static str,
}

/// Pull the codename out of a MIUI package filename. Two naming schemes are
/// live: `miui_{NAME}_{version}_{...}.zip` (recovery) where NAME embeds the
/// region word, and `{codename}_{region}-ota_full-...zip` /
/// `..._images_V..._...tgz` (fastboot).
fn xiaomi_codename_from_filename(filename: &str) -> String {
    let lower = filename.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("miui_") {
        let name = rest.split('_').next().unwrap_or(rest);
        // Strip the trailing region word(s): e.g. "sweetglobal" → "sweet".
        let mut base = name.to_string();
        for word in [
            "eeaglobal", "inglobal", "inglobalrf", "idglobal", "ruglobal", "trglobal",
            "twglobal", "jpglobal", "krglobal", "global", "eea", "india", "in", "id",
            "ru", "tr", "tw", "jp", "kr",
        ] {
            if let Some(stripped) = base.strip_suffix(word) {
                if !stripped.is_empty() {
                    base = stripped.to_string();
                    break;
                }
            }
        }
        return base;
    }
    // "madrid_eea_global-ota_full-..." / "madrid_global-images_V14...tgz"
    for marker in ["-ota", "-full", "_ota", "-fastboot", "-images", "_images"] {
        if let Some(head) = lower.split(marker).next() {
            if head.contains('_') && head.len() < lower.len() {
                let (base, region) = xiaomi_codename_region(head.trim_end_matches('-'));
                if region != "cn" || head.contains('_') {
                    return base;
                }
            }
        }
    }
    lower
        .split(['_', '-'])
        .next()
        .unwrap_or("")
        .to_string()
}

/// Best-effort version extraction from a package filename
/// (e.g. `..._V14.0.3.0.TKUCNXM_...zip` or `..._OS1.0.6.0...zip`).
fn xiaomi_version_from_filename(filename: &str) -> Option<String> {
    for token in filename.split(['_', '-']) {
        if (token.starts_with('V') && token.len() > 1 && token[1..].chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false))
            || token.starts_with("OS")
            || token.starts_with("MIUI")
        {
            let cleaned = token.trim_end_matches(".zip").trim_end_matches(".tgz");
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn xiaomi_rom_type_from_filename(filename: &str) -> &'static str {
    if filename.contains("ota-") || filename.contains("incremental-") {
        "Incremental"
    } else {
        "Full"
    }
}

fn xiaomi_get(agent: &ureq::Agent, url: &str) -> Result<serde_json::Value> {
    let resp = hub_call(&format!("GET {url}"), || {
        let mut req = agent.get(url);
        for (k, v) in XIAOMI_HEADERS.iter() {
            req = req.set(k, v);
        }
        req.call()
    })?;
    let status = resp.status();
    if !(200..300).contains(&status) {
        return Err(hub_error_from(ureq::Error::Status(status, resp)));
    }
    let bytes = response_body_capped(resp, MAX_RESPONSE_BYTES)?;
    let envelope: serde_json::Value = body_to_json(&bytes)?;
    // Envelope: {"code":0,"msg":"success","data":...}
    let code = envelope.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code != 0 {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(format!(
                "xiaomi API error (code {code}): {}",
                sanitize_text(
                    &envelope
                        .get("msg")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                )
            )),
        ));
    }
    Ok(envelope.get("data").cloned().unwrap_or(serde_json::Value::Null))
}

/// Parse a getdevicelist payload into rom records for one phone.
fn xiaomi_parse_device_list(data: &serde_json::Value) -> Vec<XiaomiRom> {
    let mut roms = Vec::new();
    let list = data
        .get("device_data")
        .and_then(|d| d.get("device_list"))
        .and_then(|v| v.as_object());
    let Some(list) = list else {
        return roms;
    };
    for (key, info) in list {
        let region = xiaomi_key_region(key);
        for (branch_key, branch) in [("stable_rom", "stable"), ("developer_rom", "developer")] {
            let Some(details) = info.get(branch_key) else {
                continue;
            };
            let Some(url) = details.get("rom_url").and_then(|v| v.as_str()) else {
                continue;
            };
            let url = url.split('?').next().unwrap_or(url).to_string();
            let filename = url.rsplit('/').next().unwrap_or("").to_string();
            let version = details
                .get("version")
                .and_then(|v| v.as_str())
                .map(|v| v.trim().trim_end_matches('（').trim_end_matches('）').trim().to_string())
                .filter(|v| !v.is_empty())
                .or_else(|| xiaomi_version_from_filename(&filename))
                .unwrap_or_default();
            let size = details
                .get("size")
                .and_then(|v| v.as_str())
                .and_then(xiaomi_human_size_to_bytes);
            let codename = xiaomi_codename_from_filename(&filename);
            let rom_type = xiaomi_rom_type_from_filename(&filename);
            roms.push(XiaomiRom {
                version,
                url,
                filename,
                size,
                branch,
                region: region.clone(),
                codename,
                rom_type,
            });
        }
    }
    roms
}

/// Resolve the recovery ROM for a codename/region. The community phone list
/// carries marketing names only, so codename resolution walks the per-phone
/// device lists (bounded, first match wins, progress on stderr). `--phone-id`
/// and `--phone-name` short-circuit the walk.
fn xiaomi_recovery_lookup(
    codename_arg: &str,
    region_arg: &str,
    phone_id: Option<&str>,
    phone_name: Option<&str>,
    branch: &str,
) -> Result<(XiaomiRom, String)> {
    let agent = hub_agent();
    let (base_codename, codename_region) = xiaomi_codename_region(codename_arg);
    let wanted_region = if region_arg.is_empty() {
        codename_region
    } else {
        region_arg.to_ascii_lowercase()
    };

    // Fast path: an explicit --phone-id needs no list search at all.
    if let Some(id) = phone_id {
        let id = id.trim();
        if id.is_empty() {
            return Err(BridgeError::InvalidArgument("--phone-id must not be empty".to_string()));
        }
        let data = xiaomi_get(
            &agent,
            &format!("{XIAOMI_API_BASE}/bbs/api/global/phone/getdevicelist?phone_id={id}"),
        )?;
        let roms = xiaomi_parse_device_list(&data);
        let branch = normalize_xiaomi_branch(branch);
        return roms
            .iter()
            .find(|r| r.codename == base_codename
                && r.branch == branch
                && (wanted_region == "any" || r.region == wanted_region))
            .or_else(|| roms.iter().find(|r| r.codename == base_codename
                && (wanted_region == "any" || r.region == wanted_region)))
            .cloned()
            .map(|rom| (rom, String::new()))
            .ok_or_else(|| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                    "phone_id {id} has no ROM for codename '{base_codename}'"
                )))
            });
    }
    let branch = if branch.eq_ignore_ascii_case("developer") {
        "developer"
    } else {
        "stable"
    };

    let data = xiaomi_get(
        &agent,
        &format!("{XIAOMI_API_BASE}/bbs/api/global/phone/getphonelist"),
    )?;
    let phones = data
        .get("phone_data")
        .and_then(|p| p.get("phone_list"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if phones.is_empty() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(
                "xiaomi phone list is empty".to_string(),
            ),
        ));
    }

    let candidates: Vec<(String, String)> = phones
        .iter()
        .filter_map(|p| {
            let id = p.get("id").and_then(|v| v.as_str().map(|s| s.to_string()))?;
            let name = p
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            Some((id, name))
        })
        .filter(|(_, name)| {
            phone_name
                .map(|hint| name.to_ascii_lowercase().contains(&hint.to_ascii_lowercase()))
                .unwrap_or(true)
        })
        .collect();

    let total = candidates.len();
    for (index, (id, name)) in candidates.iter().enumerate() {
        if index % 10 == 0 {
            eprintln!(
                "[firmware-hub] xiaomi: resolving codename '{base_codename}' (device {}/{})...",
                index + 1,
                total
            );
        }
        let data = match xiaomi_get(
            &agent,
            &format!("{XIAOMI_API_BASE}/bbs/api/global/phone/getdevicelist?phone_id={id}"),
        ) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let roms = xiaomi_parse_device_list(&data);
        // Prefer the requested branch; fall back to whatever this phone has.
        let matched = roms
            .iter()
            .filter(|r| {
                r.codename == base_codename
                    && (wanted_region == "any" || r.region == wanted_region)
            })
            .find(|r| r.branch == branch)
            .or_else(|| {
                roms.iter().find(|r| {
                    r.codename == base_codename
                        && (wanted_region == "any" || r.region == wanted_region)
                })
            })
            .cloned();
        if let Some(rom) = matched {
            return Ok((rom, name.clone()));
        }
    }
    Err(BridgeError::Protocol(
        crate::error::ProtocolError::UnexpectedResponse(format!(
            "no recovery ROM found for codename '{base_codename}' (region '{wanted_region}') on the official tracker"
        )),
    ))
}

/// Direct fastboot resolve: HEAD fullromdownload.php and take the Location
/// (query stripped). `http://www.miui.com/` means "not available".
fn xiaomi_fastboot_lookup(codename: &str, region: &str) -> Result<XiaomiRom> {
    let agent = hub_agent_no_redirects();
    let (base, mapped_region) = xiaomi_codename_region(codename);
    let region = if region.is_empty() { mapped_region } else { region.to_ascii_lowercase() };
    if region == "cn" {
        return Err(BridgeError::NotSupported(
            "xiaomi CN fastboot tracking is a documented gap (global client only)".to_string(),
        ));
    }
    let url = format!(
        "https://update.intl.miui.com/updates/v1/fullromdownload.php?d={base}&b=F&r={region}&n="
    );
    let resp = hub_call("xiaomi fastboot resolve", || {
        let mut req = agent.head(&url);
        for (k, v) in XIAOMI_HEADERS.iter() {
            req = req.set(k, v);
        }
        req = req.set("Referer", &format!("{XIAOMI_API_BASE}/miuidownload/detail?guide=2"));
        req.call()
    })?;
    let status = resp.status();
    if !(300..400).contains(&status) {
        return Err(hub_error_from(ureq::Error::Status(status, resp)));
    }
    let loc = resp
        .header("Location")
        .map(|s| s.split('?').next().unwrap_or(s).to_string())
        .unwrap_or_default();
    if loc.is_empty() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(
                "fastboot resolve returned no Location header".to_string(),
            ),
        ));
    }
    if loc == "http://www.miui.com/" {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(format!(
                "no fastboot ROM published for codename '{base}' (region '{region}')"
            )),
        ));
    }
    let filename = loc.rsplit('/').next().unwrap_or("").to_string();
    let version = xiaomi_version_from_filename(&filename).unwrap_or_default();
    Ok(XiaomiRom {
        version,
        url: loc,
        filename,
        size: None,
        branch: "stable",
        region,
        codename: base,
        rom_type: "Full",
    })
}

/// Probe the real size of a resolved ROM URL with a 1-byte Range request.
fn xiaomi_probe_size(url: &str) -> Option<u64> {
    let agent = hub_agent_no_redirects();
    let resp = hub_call("xiaomi size probe", || {
        agent
            .get(url)
            .set("Range", "bytes=0-0")
            .set("User-Agent", "FlashPilot-FirmwareHub/0.1")
            .call()
    })
    .ok()?;
    if resp.status() == 206 {
        let crange = resp.header("Content-Range")?;
        crange.rsplit('/').next()?.parse::<u64>().ok()
    } else {
        resp.header("Content-Length")?.parse::<u64>().ok()
    }
}

// ---------------------------------------------------------------------------
// Provider: Motorola — Lenovo LMSA (lsa.lenovo.com / Software Fix protocol)
// ---------------------------------------------------------------------------

const MOTO_BASE: &str = "https://lsa.lenovo.com/Interface";
const MOTO_CLIENT_VERSION: &str = "7.6.2.10";
const MOTO_WINDOWS_INFO: &str = "Microsoft Windows 10 Pro, 64-bit";
const MOTO_TOKEN_ENV: &str = "FLASHPILOT_MOTO_TOKEN";

/// Stable-per-process random UUIDs for the Guid/clientUUID headers.
fn moto_uuid(seed: u8) -> String {
    use rand::Rng;
    // Deterministic per (process, seed) session identity is not required —
    // the desktop client uses random GUIDs — but they must be stable within
    // one bridge run, hence the OnceLock-per-seed.
    static GUIDS: std::sync::OnceLock<[String; 2]> = std::sync::OnceLock::new();
    let guids = GUIDS.get_or_init(|| {
        let mut rng = rand::thread_rng();
        let mut gen = || {
            let mut v = [0u8; 16];
            rng.fill(&mut v);
            v[6] = (v[6] & 0x0f) | 0x40; // version 4
            v[8] = (v[8] & 0x3f) | 0x80; // RFC 4122 variant
            let hex: Vec<String> = v.iter().map(|b| format!("{b:02x}")).collect();
            format!(
                "{}-{}-{}-{}-{}",
                hex[0..4].concat(),
                hex[4..6].concat(),
                hex[6..8].concat(),
                hex[8..10].concat(),
                hex[10..16].concat()
            )
        };
        [gen(), gen()]
    });
    guids[seed as usize].clone()
}

struct MotoSession {
    agent: ureq::Agent,
    token: String,
    cookies: std::sync::Mutex<Vec<(String, String)>>,
}

impl MotoSession {
    fn new(token: String) -> MotoSession {
        MotoSession {
            agent: hub_agent(),
            token,
            cookies: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn absorb_cookies(&self, resp: &ureq::Response) {
        let mut jar = self.cookies.lock().unwrap();
        for raw in resp.all("Set-Cookie") {
            if let Some((name, rest)) = raw.split_once('=') {
                let value = rest.split(';').next().unwrap_or("").trim().to_string();
                if name.trim().is_empty() || value.is_empty() {
                    continue;
                }
                let name = name.trim().to_string();
                match jar.iter_mut().find(|(n, _)| *n == name) {
                    Some(entry) => entry.1 = value,
                    None => jar.push((name, value)),
                }
            }
        }
    }

    fn cookie_header(&self) -> String {
        self.cookies
            .lock()
            .unwrap()
            .iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// POST one LMSA endpoint. `endpoint_path` is the path after /Interface
    /// (its last segment feeds the device fingerprint header).
    fn post(&self, endpoint_path: &str, dparams: &serde_json::Value, rsa_key: &MotoRsaKey) -> Result<serde_json::Value> {
        let url = format!("{MOTO_BASE}{endpoint_path}");
        let envelope = serde_json::json!({
            "client": {"version": MOTO_CLIENT_VERSION},
            "language": "en-US",
            "windowsInfo": MOTO_WINDOWS_INFO,
            "dparams": dparams,
        });
        let body = serde_json::to_vec(&envelope)?;
        let fingerprint = moto_device_fingerprint_header(rsa_key, &self.token, endpoint_path, now_millis())?;
        let windows_info_b64 = {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(MOTO_WINDOWS_INFO)
        };
        let resp = hub_call(&format!("LMSA POST {endpoint_path}"), || {
            let mut req = self
                .agent
                .post(&url)
                .set("Content-Type", "application/json")
                .set("Request-Tag", "lmsa")
                .set("Guid", &moto_uuid(0))
                .set("clientUUID", &moto_uuid(1))
                .set("clientVersion", MOTO_CLIENT_VERSION)
                .set("language", "en-US")
                .set("windowsInfo", &windows_info_b64)
                .set("Authorization", &self.token)
                .set("X-Device-Fingerprint", &fingerprint);
            let cookies = self.cookie_header();
            if !cookies.is_empty() {
                req = req.set("Cookie", &cookies);
            }
            req.send_bytes(&body)
        })?;
        let status = resp.status();
        self.absorb_cookies(&resp);
        if !(200..300).contains(&status) {
            // 410/411/412 = device-fingerprint header problems; surface a
            // targeted hint instead of a bare HTTP code.
            let err = hub_error_from(ureq::Error::Status(status, resp));
            if matches!(status, 410..=412) {
                return Err(BridgeError::Protocol(
                    crate::error::ProtocolError::UnexpectedResponse(format!(
                        "LMSA rejected the device fingerprint header ({status}) — clock skew or stale daily key; retry shortly: {err}"
                    )),
                ));
            }
            return Err(err);
        }
        let bytes = response_body_capped(resp, MAX_RESPONSE_BYTES)?;
        let parsed: serde_json::Value = body_to_json(&bytes)?;
        // A Spring-style 404 body means the token was accepted but the path
        // is wrong; surface it honestly.
        if parsed.get("timestamp").is_some() && parsed.get("status").is_some() && parsed.get("content").is_none() {
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::UnexpectedResponse(
                    "LMSA answered with a framework error page (token accepted, path wrong)".to_string(),
                ),
            ));
        }
        Ok(parsed)
    }
}

struct MotoRsaKey {
    public: rsa::RsaPublicKey,
}

/// Fetch the daily RSA public key (POST /common/rsa.jhtml → data.desc is a
/// base64 SPKI DER). One fresh key per bridge invocation is enough — the
/// server rotates it daily and invalidates with 410-412 on mismatch.
fn moto_fetch_rsa_key(token: &str) -> Result<MotoRsaKey> {
    use rsa::pkcs8::DecodePublicKey;
    let agent = hub_agent();
    let envelope = serde_json::json!({
        "client": {"version": MOTO_CLIENT_VERSION},
        "language": "en-US",
        "windowsInfo": MOTO_WINDOWS_INFO,
        "dparams": {},
    });
    let body = serde_json::to_vec(&envelope)?;
    let windows_info_b64 = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(MOTO_WINDOWS_INFO)
    };
    let resp = hub_call("LMSA rsa.jhtml", || {
        let req = agent
            .post(&format!("{MOTO_BASE}/common/rsa.jhtml"))
            .set("Content-Type", "application/json")
            .set("Request-Tag", "lmsa")
            .set("Guid", &moto_uuid(0))
            .set("clientUUID", &moto_uuid(1))
            .set("clientVersion", MOTO_CLIENT_VERSION)
            .set("language", "en-US")
            .set("windowsInfo", &windows_info_b64)
            .set("Authorization", token);
        req.send_bytes(&body)
    })?;
    let status = resp.status();
    if !(200..300).contains(&status) {
        return Err(hub_error_from(ureq::Error::Status(status, resp)));
    }
    let bytes = response_body_capped(resp, MAX_RESPONSE_BYTES)?;
    let parsed: serde_json::Value = body_to_json(&bytes)?;
    let code = parsed.get("code").and_then(|v| v.as_str()).unwrap_or("");
    if code != "0000" {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(format!(
                "rsa.jhtml returned code {code}"
            )),
        ));
    }
    let desc = parsed
        .get("data")
        .and_then(|d| d.get("desc"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(
                "rsa.jhtml response carries no data.desc key".to_string(),
            ))
        })?;
    use base64::Engine;
    let der = base64::engine::general_purpose::STANDARD
        .decode(desc.trim())
        .map_err(|e| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                "rsa.jhtml key is not valid base64: {e}"
            )))
        })?;
    let public = rsa::RsaPublicKey::from_public_key_der(&der).map_err(|e| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
            "rsa.jhtml key is not a valid SPKI public key: {e}"
        )))
    })?;
    Ok(MotoRsaKey { public })
}

/// X-Device-Fingerprint = base64(RSA-PKCS1v15("{epoch_ms}|{token}|{endpoint-last-segment}")).
/// The token is never printed — it only feeds the encrypted blob.
fn moto_device_fingerprint_header(
    key: &MotoRsaKey,
    token: &str,
    endpoint_path: &str,
    epoch_ms: u128,
) -> Result<String> {
    let plain = moto_fingerprint_plain(epoch_ms, token, endpoint_path);
    use rsa::Pkcs1v15Encrypt;
    let mut rng = rsa::rand_core::OsRng;
    let ct = key
        .public
        .encrypt(&mut rng, Pkcs1v15Encrypt, plain.as_bytes())
        .map_err(|e| {
            BridgeError::Internal(format!("RSA encryption of the device fingerprint failed: {e}"))
        })?;
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.encode(ct))
}

/// The exact plaintext going into the fingerprint blob (exposed for tests).
fn moto_fingerprint_plain(epoch_ms: u128, token: &str, endpoint_path: &str) -> String {
    let last_segment = endpoint_path.rsplit('/').next().unwrap_or(endpoint_path);
    format!("{epoch_ms}|{token}|{last_segment}")
}

#[derive(Clone)]
struct MotoItem {
    model_name: String,
    market_name: String,
    carrier: String,
    platform: String,
    fingerprint: String,
    fastboot: bool,
    rom_name: String,
    rom_uri: String,
    publish_date: String,
    tool_uri: String,
}

impl MotoItem {
    fn from_json(v: &serde_json::Value) -> MotoItem {
        let s = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string()
        };
        let rom = v.get("romResource").cloned().unwrap_or(serde_json::Value::Null);
        let tool = v.get("toolResource").cloned().unwrap_or(serde_json::Value::Null);
        MotoItem {
            model_name: s("modelName"),
            market_name: s("marketName"),
            carrier: s("carrier"),
            platform: s("platform"),
            fingerprint: s("fingerPrint"),
            fastboot: v.get("fastboot").and_then(|x| x.as_bool()).unwrap_or(false),
            rom_name: rom.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            rom_uri: rom.get("uri").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            publish_date: rom
                .get("publishDate")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            tool_uri: tool.get("uri").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        }
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "model_name": self.model_name,
            "market_name": self.market_name,
            "carrier": self.carrier,
            "platform": self.platform,
            "fingerPrint": self.fingerprint,
            "fastboot": self.fastboot,
            "romResource": {"name": self.rom_name, "uri": self.rom_uri, "publishDate": self.publish_date},
            "toolResource": {"uri": self.tool_uri},
        })
    }
}

/// Run one LMSA resource query by identifier kind. `code` → 0000 with
/// content[], anything else maps to an honest error.
fn moto_query(
    session: &MotoSession,
    rsa_key: &MotoRsaKey,
    model: &str,
    imei: Option<&str>,
    serial: Option<&str>,
    carrier: Option<&str>,
) -> Result<Vec<MotoItem>> {
    let (endpoint, dparams) = match (imei, serial) {
        (Some(imei), _) => (
            "/rescueDevice/getNewResourceByImei.jhtml",
            serde_json::json!({
                "imei": imei,
                "modelName": model,
                "roCarrier": carrier.unwrap_or("retla"),
            }),
        ),
        (None, Some(serialno)) => (
            "/rescueDevice/getNewResourceBySN.jhtml",
            serde_json::json!({ "serialno": serialno }),
        ),
        (None, None) => (
            "/rescueDevice/getRomMatchParams.jhtml",
            serde_json::json!({ "modelName": model }),
        ),
    };
    let parsed = session.post(endpoint, &dparams, rsa_key)?;
    let code = parsed.get("code").and_then(|v| v.as_str()).unwrap_or("").to_string();
    match code.as_str() {
        "0000" => {}
        "1000" => {
            return Err(BridgeError::InvalidArgument(format!(
                "LMSA request error (code 1000): unknown model/IMEI '{}' — {}",
                sanitize_text(model),
                sanitize_text(parsed.get("desc").and_then(|v| v.as_str()).unwrap_or("no detail"))
            )));
        }
        "403" => {
            return Err(BridgeError::Auth(crate::error::AuthError::InvalidCredentials));
        }
        other => {
            return Err(BridgeError::Protocol(
                crate::error::ProtocolError::UnexpectedResponse(format!(
                    "LMSA returned code {other}: {}",
                    sanitize_text(parsed.get("desc").and_then(|v| v.as_str()).unwrap_or("no detail"))
                )),
            ));
        }
    }
    let content = parsed
        .get("content")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(content.iter().map(MotoItem::from_json).collect())
}

/// Resolve the token: env FLASHPILOT_MOTO_TOKEN wins over --token (and is
/// never printed anywhere).
fn moto_token(args: &HubArgs) -> Result<String> {
    if let Ok(env_token) = std::env::var(MOTO_TOKEN_ENV) {
        let t = env_token.trim().to_string();
        if !t.is_empty() {
            return Ok(t);
        }
    }
    let t = args
        .flag("token")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BridgeError::InvalidArgument(format!(
                "missing Motorola/Lenovo session token: pass --token <jwt|32hex> or set {MOTO_TOKEN_ENV}"
            ))
        })?;
    Ok(t)
}

/// Sanity-check a token shape without ever echoing it.
fn moto_validate_identity(model: &str, imei: Option<&str>, serial: Option<&str>) -> Result<()> {
    if model.trim().is_empty() || has_control_chars(model) {
        return Err(BridgeError::InvalidArgument("--model must be a non-empty Motorola model name".to_string()));
    }
    if imei.is_some() && serial.is_some() {
        return Err(BridgeError::InvalidArgument("pass only one Motorola identifier: --imei or --serial".to_string()));
    }
    if let Some(imei) = imei {
        if imei.len() < 14 || imei.len() > 15 || !imei.chars().all(|c| c.is_ascii_digit()) {
            return Err(BridgeError::InvalidArgument("--imei must be 14-15 digits".to_string()));
        }
    }
    if let Some(serial) = serial {
        let serial = serial.trim();
        if serial.is_empty()
            || serial.len() > 64
            || serial.chars().any(|c| c.is_control() || c == '/' || c == '\\')
        {
            return Err(BridgeError::InvalidArgument("--serial must be 1-64 characters and contain no path/control characters".to_string()));
        }
    }
    if imei.is_none() && serial.is_none() {
        return Err(BridgeError::InvalidArgument("motorola lookup needs --imei <14-15 digits> or --serial <string>".to_string()));
    }
    Ok(())
}

fn moto_fingerprint_status(error: &BridgeError) -> bool {
    let msg = error.to_string();
    msg.contains("410") || msg.contains("411") || msg.contains("412")
}

fn moto_query_with_bounded_key_refresh(
    session: &MotoSession,
    initial_key: &MotoRsaKey,
    token: &str,
    model: &str,
    imei: Option<&str>,
    serial: Option<&str>,
    carrier: Option<&str>,
) -> Result<Vec<MotoItem>> {
    let rsa_key = initial_key;
    match moto_query(session, rsa_key, model, imei, serial, carrier) {
        Ok(items) => Ok(items),
        Err(e) if moto_fingerprint_status(&e) => {
            let fresh = moto_fetch_rsa_key(token)?;
            moto_query(session, &fresh, model, imei, serial, carrier)
        }
        Err(e) => Err(e),
    }
}

fn moto_token_kind(token: &str) -> &'static str {
    if token.len() == 32 && token.chars().all(|c| c.is_ascii_hexdigit()) {
        "32-hex"
    } else if token.split('.').count() == 3 {
        "JWT"
    } else {
        "unrecognized"
    }
}

// ---------------------------------------------------------------------------
// Provider: Apple — ipsw.me API v4 (index of official Apple CDN links)
// ---------------------------------------------------------------------------

const APPLE_API_BASE: &str = "https://api.ipsw.me";

#[derive(Clone)]
struct AppleFirmware {
    version: String,
    buildid: String,
    md5sum: String,
    sha1sum: String,
    sha256sum: String,
    filesize: u64,
    url: String,
    releasedate: String,
    signed: bool,
}

struct AppleDevice {
    name: String,
    identifier: String,
    boards: Vec<String>,
    firmwares: Vec<AppleFirmware>,
}

fn apple_parse_device(v: &serde_json::Value) -> Result<AppleDevice> {
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let identifier = v
        .get("identifier")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let boards = v
        .get("boards")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|b| b.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut firmwares = Vec::new();
    if let Some(list) = v.get("firmwares").and_then(|x| x.as_array()) {
        for f in list {
            firmwares.push(AppleFirmware {
                version: match f.get("version") {
                    Some(serde_json::Value::String(sv)) => sv.clone(),
                    Some(serde_json::Value::Number(nv)) => nv.to_string(),
                    _ => String::new(),
                },
                buildid: f
                    .get("buildid")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                md5sum: f
                    .get("md5sum")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                sha1sum: f
                    .get("sha1sum")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                sha256sum: f
                    .get("sha256sum")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                filesize: f.get("filesize").and_then(|x| x.as_u64()).unwrap_or(0),
                url: f.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                releasedate: f
                    .get("releasedate")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                signed: f.get("signed").and_then(|x| x.as_bool()).unwrap_or(false),
            });
        }
    }
    // Some ipsw.me responses serialize `version` as a number.
    for (fw, raw) in firmwares.iter_mut().zip(
        v.get("firmwares")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default(),
    ) {
        if fw.version.is_empty() {
            fw.version = match raw.get("version") {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
        }
    }
    firmwares.retain(|f| !f.url.is_empty());
    Ok(AppleDevice { name, identifier, boards, firmwares })
}

fn apple_fetch_device(identifier: &str) -> Result<AppleDevice> {
    if identifier.is_empty()
        || !identifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ',')
    {
        return Err(BridgeError::InvalidArgument(
            "invalid Apple identifier (expected e.g. iPhone15,2)".to_string(),
        ));
    }
    let agent = hub_agent();
    let url = format!("{APPLE_API_BASE}/v4/device/{identifier}");
    let resp = hub_call(&format!("GET {url}"), || agent.get(&url).call())?;
    let status = resp.status();
    if !(200..300).contains(&status) {
        return Err(hub_error_from(ureq::Error::Status(status, resp)));
    }
    let bytes = response_body_capped(resp, MAX_RESPONSE_BYTES)?;
    let json: serde_json::Value = body_to_json(&bytes)?;
    apple_parse_device(&json)
}

/// Numeric-aware version ordering ("9.9" < "10.0" < "10.0.1").
fn apple_version_key(version: &str) -> Vec<u64> {
    version
        .split('.')
        .map(|p| p.trim().parse::<u64>().unwrap_or(0))
        .collect()
}

/// Pick a firmware: explicit --version / --build filters, otherwise the
/// latest (highest version, then build id). `signed_only` filters first.
fn apple_select_firmware(
    device: &AppleDevice,
    version: Option<&str>,
    build: Option<&str>,
    signed_only: bool,
    unsigned_only: bool,
) -> Result<AppleFirmware> {
    if signed_only && unsigned_only {
        return Err(BridgeError::InvalidArgument(
            "choose only one Apple signing filter: --signed-only or --unsigned-only".to_string(),
        ));
    }
    let pool: Vec<&AppleFirmware> = device
        .firmwares
        .iter()
        .filter(|f| {
            if signed_only { f.signed }
            else if unsigned_only { !f.signed }
            else { true }
        })
        .collect();
    if let Some(build) = build {
        return pool
            .iter()
            .find(|f| f.buildid.eq_ignore_ascii_case(build))
            .cloned()
            .cloned()
            .ok_or_else(|| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                    "build {build} not found for {}{}",
                    device.identifier,
                    if signed_only { " among signed firmwares" } else { "" }
                )))
            });
    }
    if let Some(version) = version {
        return pool
            .iter()
            .filter(|f| f.version == version)
            .max_by(|a, b| apple_version_key(&b.version).cmp(&apple_version_key(&a.version)).then(a.buildid.cmp(&b.buildid)))
            .cloned()
            .cloned()
            .ok_or_else(|| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                    "version {version} not found for {}{}",
                    device.identifier,
                    if signed_only { " among signed firmwares" } else { "" }
                )))
            });
    }
    pool.iter()
        .max_by(|a, b| {
            apple_version_key(&b.version)
                .cmp(&apple_version_key(&a.version))
                .then(b.buildid.cmp(&a.buildid))
        })
        .cloned()
        .cloned()
        .ok_or_else(|| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                "no firmware published for {}{}",
                device.identifier,
                if signed_only { " (signed-only filter)" } else { "" }
            )))
        })
}

// ---------------------------------------------------------------------------
// Samsung delegation + public hub entry points
// ---------------------------------------------------------------------------

pub const HUB_BRANDS: [&str; 6] = ["samsung", "transsion", "oplus", "xiaomi", "motorola", "apple"];

pub fn is_hub_brand(s: &str) -> bool {
    HUB_BRANDS.iter().any(|b| b.eq_ignore_ascii_case(s))
}

fn canonical_brand(s: &str) -> &'static str {
    HUB_BRANDS
        .iter()
        .find(|b| b.eq_ignore_ascii_case(s))
        .expect("is_hub_brand checked the brand first")
}

/// `firmware-hub-check <brand> [args...]` — one JSON object on stdout.
pub fn hub_check(brand: &str, args: &[String]) -> Result<String> {
    let brand = canonical_brand(brand);
    let parsed = HubArgs::parse(args);
    match brand {
        "samsung" => samsung_check(&parsed),
        "transsion" => transsion_result(&parsed, false),
        "oplus" => oplus_result(&parsed, false),
        "xiaomi" => xiaomi_result(&parsed, false),
        "motorola" => moto_result(&parsed, false),
        "apple" => apple_result(&parsed, false),
        _ => Err(BridgeError::NotSupported(format!(
            "firmware hub has no provider for brand {brand:?}"
        ))),
    }
}

/// `firmware-hub-details <brand> [args...]` — richer JSON on stdout.
pub fn hub_details(brand: &str, args: &[String]) -> Result<String> {
    let brand = canonical_brand(brand);
    let parsed = HubArgs::parse(args);
    match brand {
        "samsung" => samsung_details(&parsed),
        "transsion" => transsion_result(&parsed, true),
        "oplus" => oplus_result(&parsed, true),
        "xiaomi" => xiaomi_result(&parsed, true),
        "motorola" => moto_result(&parsed, true),
        "apple" => apple_result(&parsed, true),
        _ => Err(BridgeError::NotSupported(format!(
            "firmware hub has no provider for brand {brand:?}"
        ))),
    }
}

/// `firmware-hub-download <brand> <out_path> [args...]` — stream to
/// <out>.part, verify, atomic-rename to <out>. JSON summary on stdout.
pub fn hub_download(brand: &str, out_path: &str, args: &[String]) -> Result<String> {
    let brand = canonical_brand(brand);
    let parsed = HubArgs::parse(args);
    match brand {
        "samsung" => samsung_download(&parsed, out_path),
        "transsion" => transsion_download(&parsed, out_path),
        "oplus" => oplus_download(&parsed, out_path),
        "xiaomi" => xiaomi_download(&parsed, out_path),
        "motorola" => moto_download(&parsed, out_path),
        "apple" => apple_download(&parsed, out_path),
        _ => Err(BridgeError::NotSupported(format!(
            "firmware hub has no provider for brand {brand:?}"
        ))),
    }
}

// --- samsung ---------------------------------------------------------------

fn samsung_latest_version(model: &str, region: &str) -> Result<String> {
    // Reuse the existing async FUS client through a one-shot runtime.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| BridgeError::Internal(format!("failed to start async runtime: {e}")))?;
    rt.block_on(async {
        let client = FusClient::new().map_err(|e| BridgeError::Internal(e.to_string()))?;
        let info = client
            .fetch_history(model, region)
            .await
            .map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string()))
            })?;
        Ok::<String, BridgeError>(info.latest)
    })
}

fn samsung_check(parsed: &HubArgs) -> Result<String> {
    let model = parsed
        .flag_or_positional("model", 0)
        .ok_or_else(|| BridgeError::InvalidArgument("missing --model <model>".to_string()))?;
    let region = parsed
        .flag_or_positional("region", 1)
        .ok_or_else(|| BridgeError::InvalidArgument("missing --region <region>".to_string()))?;
    let latest = samsung_latest_version(&model, &region)?;
    let mut extra = serde_json::Map::new();
    extra.insert("latest".into(), serde_json::Value::String(latest.clone()));
    let found = !latest.is_empty();
    let result = HubResult {
        brand: "samsung",
        model,
        region,
        version: if found { Some(latest) } else { None },
        build: None,
        size_bytes: 0,
        filename: None,
        url: None,
        signed: None,
        found,
        checksums: HubChecksums::default(),
        extra,
    };
    result.render()
}

fn samsung_details(parsed: &HubArgs) -> Result<String> {
    let model = parsed
        .flag_or_positional("model", 0)
        .ok_or_else(|| BridgeError::InvalidArgument("missing --model <model>".to_string()))?;
    let region = parsed
        .flag_or_positional("region", 1)
        .ok_or_else(|| BridgeError::InvalidArgument("missing --region <region>".to_string()))?;
    let version = parsed
        .require("version")
        .or_else(|_| samsung_latest_version(&model, &region))?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| BridgeError::Internal(format!("failed to start async runtime: {e}")))?;
    let (filename, decrypted, size) = rt.block_on(async {
        let client = FusClient::new().map_err(|e| BridgeError::Internal(e.to_string()))?;
        let info = client
            .fetch_binary_info(&model, &region, &version)
            .await
            .map_err(|e| {
                BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string()))
            })?;
        Ok::<(String, String, u64), BridgeError>((
            info.filename().to_string(),
            info.decrypted_filename().to_string(),
            info.encrypted_size(),
        ))
    })?;
    let mut extra = serde_json::Map::new();
    extra.insert("decrypted_filename".into(), serde_json::Value::String(decrypted));
    let result = HubResult {
        brand: "samsung",
        model,
        region,
        version: Some(version),
        build: None,
        size_bytes: size,
        filename: Some(filename),
        url: None,
        signed: None,
        found: true,
        checksums: HubChecksums::default(),
        extra,
    };
    result.render()
}

fn samsung_download(parsed: &HubArgs, out_path: &str) -> Result<String> {
    let model = parsed
        .flag_or_positional("model", 0)
        .ok_or_else(|| BridgeError::InvalidArgument("missing --model <model>".to_string()))?;
    let region = parsed
        .flag_or_positional("region", 1)
        .ok_or_else(|| BridgeError::InvalidArgument("missing --region <region>".to_string()))?;
    let version = parsed
        .require("version")
        .or_else(|_| samsung_latest_version(&model, &region))?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| BridgeError::Internal(format!("failed to start async runtime: {e}")))?;
    let path = rt.block_on(download(&model, &region, &version, out_path))?;
    let json = serde_json::json!({
        "brand": "samsung",
        "path": path,
        "version": version,
    });
    Ok(serde_json::to_string(&json)?)
}

// --- transsion ---------------------------------------------------------------

fn transsion_inputs(parsed: &HubArgs) -> Result<(String, TranssionIdentityInputs)> {
    let model = parsed.require("model")?;
    let oem = parsed.require("oem")?;
    let product_base = parsed.require("product-base")?;
    let android_version = parsed.require("android")?;
    let region = parsed.require("region")?;
    let incremental = parsed.require("incremental")?;
    let build_tag = transsion_resolve_build_tag(&android_version, parsed.flag("build-tag"))?;

    // Structural validation mirroring the protocol's identity vocabulary.
    for (name, value) in [
        ("--oem", oem.as_str()),
        ("--product-base", product_base.as_str()),
        ("--android", android_version.as_str()),
        ("--incremental", incremental.as_str()),
    ] {
        if value.contains('/') || value.contains(':') || has_control_chars(value) {
            return Err(BridgeError::InvalidArgument(format!(
                "{name} must not contain '/', ':' or control characters"
            )));
        }
    }
    let region_ok = !region.is_empty()
        && region.chars().next().map(|c| c.is_ascii_uppercase() || c.is_ascii_digit()).unwrap_or(false)
        && region
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-');
    if !region_ok {
        return Err(BridgeError::InvalidArgument(
            "--region must be an uppercase market code (e.g. OP, EU, OP-M1)".to_string(),
        ));
    }

    Ok((
        model,
        TranssionIdentityInputs {
            oem,
            product_base,
            region,
            android_version,
            build_tag,
            incremental,
        },
    ))
}

fn transsion_result(parsed: &HubArgs, details: bool) -> Result<String> {
    let (model, inputs) = transsion_inputs(parsed)?;
    let identity = TranssionIdentity::random();
    let update = transsion_check(&model, &inputs.android_version, &inputs.build_tag, &inputs, &identity)?;
    let fingerprint = transsion_fingerprint(&inputs)?;
    let found = update.url.is_some();
    let filename = update
        .url
        .as_ref()
        .and_then(|u| u.rsplit('/').next())
        .map(|s| s.to_string());
    let mut extra = serde_json::Map::new();
    extra.insert("title".into(), update.title.clone().into());
    extra.insert("description".into(), update.description.clone().into());
    extra.insert("fingerprint".into(), serde_json::Value::String(fingerprint));
    if details {
        let region_name = TRANSSION_REGION_NAMES
            .iter()
            .find(|(code, _)| *code == inputs.region)
            .map(|(_, name)| *name)
            .unwrap_or("Unknown region");
        extra.insert("region_name".into(), serde_json::Value::String(region_name.to_string()));
        extra.insert("oem".into(), serde_json::Value::String(inputs.oem.clone()));
        extra.insert(
            "product_base".into(),
            serde_json::Value::String(transsion_region_base_override(
                &inputs.product_base,
                &inputs.region,
            ).to_string()),
        );
        extra.insert("incremental".into(), serde_json::Value::String(inputs.incremental.clone()));
    }
    let result = HubResult {
        brand: "transsion",
        model,
        region: inputs.region.clone(),
        version: None,
        build: None,
        size_bytes: update.size.unwrap_or(0),
        filename,
        url: update.url,
        signed: None,
        found,
        checksums: HubChecksums::default(),
        extra,
    };
    result.render()
}

fn transsion_download(parsed: &HubArgs, out_path: &str) -> Result<String> {
    let (model, inputs) = transsion_inputs(parsed)?;
    let identity = TranssionIdentity::random();
    let update = transsion_check(&model, &inputs.android_version, &inputs.build_tag, &inputs, &identity)?;
    let url = update.url.ok_or_else(|| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(
            "no update available for this Transsion device/region (check-in succeeded, empty result)".to_string(),
        ))
    })?;
    let job = HubDownload {
        url,
        headers: vec![("Accept-Encoding".into(), "identity".into())],
        policy: RedirectPolicy::GoogleOta,
        expected_size: update.size,
        checksums: HubChecksums::default(),
        zip_eocd: true,
        out_path: PathBuf::from(out_path),
        resume: true,
    };
    Ok(run_hub_download(&job)?)
}

// --- oplus -------------------------------------------------------------------

fn oplus_result(parsed: &HubArgs, _details: bool) -> Result<String> {
    let supplied_url = parsed.flag("url").map(|s| s.trim()).filter(|s| !s.is_empty());
    let model = if let Some(model) = parsed.flag("model") {
        model.to_string()
    } else if supplied_url.is_some() {
        "supplied-url".to_string()
    } else {
        return Err(BridgeError::InvalidArgument("missing --model <model>".to_string()));
    };
    let ota_version = parsed.flag("ota-version").unwrap_or("").to_string();
    let rui: u8 = parsed.flag("rui").unwrap_or("3")
        .parse()
        .map_err(|_| BridgeError::InvalidArgument("--rui must be 1, 2 or 3".to_string()))?;
    let region = parsed.flag("region").unwrap_or("gl").to_ascii_lowercase();
    let update = if let Some(url) = parsed.flag("url") {
        // Direct downloadCheck URL: skip the encrypted lookup.
        OplusUpdate {
            version: None,
            download_check_url: Some(url.to_string()),
        }
    } else {
        oplus_lookup(parsed)?
    };
    let found = update.download_check_url.is_some();
    let mut extra = serde_json::Map::new();
    extra.insert(
        "download_check_url".into(),
        update.download_check_url.clone().into(),
    );
    extra.insert("ota_version".into(), serde_json::Value::String(ota_version));
    extra.insert("rui".into(), serde_json::json!(rui));
    extra.insert("endpoint_region".into(), serde_json::Value::String(region.clone()));
    let result = HubResult {
        brand: "oplus",
        model,
        region,
        version: update.version,
        build: None,
        size_bytes: 0,
        filename: None,
        url: update.download_check_url,
        signed: None,
        found,
        checksums: HubChecksums::default(),
        extra,
    };
    result.render()
}

fn oplus_download(parsed: &HubArgs, out_path: &str) -> Result<String> {
    let model = parsed.flag("model").unwrap_or("supplied-url").to_string();
    let supplied_url = parsed.flag("url").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let lookup = if supplied_url.is_some() {
        OplusUpdate { version: None, download_check_url: supplied_url.clone() }
    } else {
        oplus_lookup(parsed)?
    };
    let check_url = lookup.download_check_url.ok_or_else(|| {
        BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(
            "no update available for this oplus device (empty downloadCheck)".to_string(),
        ))
    })?;
    let direct = if supplied_url.is_some() && !oplus_supplied_url_is_download_check(&check_url) {
        check_url.clone()
    } else {
        oplus_resolve_direct(&check_url)?
    };
    let (md5, size) = oplus_head_cdn(&direct)?;
    if md5.is_none() {
        eprintln!(
            "[firmware-hub] oplus CDN did not advertise x-amz-meta-filemd5; verifying by size only"
        );
    }
    let job = HubDownload {
        url: direct,
        headers: vec![
            ("User-Agent".into(), "Dalvik/2.1.0 (Linux; Android 16)".into()),
            ("Accept-Encoding".into(), "identity".into()),
        ],
        policy: RedirectPolicy::HttpsOnly,
        expected_size: size,
        checksums: HubChecksums { md5, sha1: None, sha256: None },
        zip_eocd: true,
        out_path: PathBuf::from(out_path),
        resume: true,
    };
    let summary = run_hub_download(&job)?;
    // Wrap the download summary with the identity used for the lookup.
    let mut json: serde_json::Value = serde_json::from_str(&summary)
        .unwrap_or_else(|_| serde_json::json!({ "path": out_path }));
    json["brand"] = serde_json::Value::String("oplus".into());
    json["model"] = serde_json::Value::String(model);
    if let Some(v) = lookup.version {
        json["version"] = serde_json::Value::String(v);
    }
    Ok(serde_json::to_string(&json)?)
}

// --- xiaomi ------------------------------------------------------------------

fn xiaomi_result(parsed: &HubArgs, details: bool) -> Result<String> {
    let codename = parsed.require("codename")?;
    let region = parsed.flag("region").unwrap_or("").to_string();
    let kind = parsed.flag("kind").unwrap_or("recovery").to_ascii_lowercase();
    let branch = normalize_xiaomi_branch(parsed.flag("branch").unwrap_or("stable"));
    let (phone_id, phone_name) = normalize_xiaomi_phone_selection(
        parsed.flag("phone-id"), parsed.flag("phone-name")
    );

    let rom = if kind == "fastboot" {
        xiaomi_fastboot_lookup(&codename, &region)?
    } else if kind == "recovery" {
        let (rom, _) = xiaomi_recovery_lookup(
            &codename,
            &region,
            phone_id.as_deref(),
            phone_name.as_deref(),
            &branch,
        )?;
        rom
    } else {
        return Err(BridgeError::InvalidArgument(
            "--kind must be recovery or fastboot".to_string(),
        ));
    };

    let mut extra = serde_json::Map::new();
    extra.insert("codename".into(), serde_json::Value::String(rom.codename.clone()));
    extra.insert("kind".into(), serde_json::Value::String(kind.clone()));
    extra.insert("branch".into(), serde_json::Value::String(rom.branch.to_string()));
    extra.insert("rom_type".into(), serde_json::Value::String(rom.rom_type.to_string()));
    if details {
        extra.insert(
            "filename".into(),
            serde_json::Value::String(rom.filename.clone()),
        );
        extra.insert("size_bytes_human".into(), serde_json::json!(rom.size));
    }
    let result = HubResult {
        brand: "xiaomi",
        model: codename,
        region: rom.region.clone(),
        version: if rom.version.is_empty() { None } else { Some(rom.version.clone()) },
        build: None,
        size_bytes: rom.size.unwrap_or(0),
        filename: Some(rom.filename.clone()),
        url: Some(rom.url.clone()),
        signed: None,
        found: true,
        checksums: HubChecksums::default(),
        extra,
    };
    result.render()
}

fn xiaomi_download(parsed: &HubArgs, out_path: &str) -> Result<String> {
    let codename = parsed.require("codename")?;
    let region = parsed.flag("region").unwrap_or("").to_string();
    let kind = parsed.flag("kind").unwrap_or("recovery").to_ascii_lowercase();
    let rom = if kind == "fastboot" {
        xiaomi_fastboot_lookup(&codename, &region)?
    } else if kind == "recovery" {
        let branch = normalize_xiaomi_branch(parsed.flag("branch").unwrap_or("stable"));
        let (phone_id, phone_name) = normalize_xiaomi_phone_selection(
            parsed.flag("phone-id"), parsed.flag("phone-name")
        );
        let (rom, _) = xiaomi_recovery_lookup(
            &codename,
            &region,
            phone_id.as_deref(),
            phone_name.as_deref(),
            &branch,
        )?;
        rom
    } else {
        return Err(BridgeError::InvalidArgument(
            "--kind must be recovery or fastboot".to_string(),
        ));
    };
    // The listing's size is human-rounded; probe the exact size when missing.
    let expected = rom.size.or_else(|| {
        xiaomi_probe_size(&rom.url).inspect(|s| {
            eprintln!("[firmware-hub] xiaomi: probed exact size {s} bytes");
        })
    });
    let job = HubDownload {
        url: rom.url.clone(),
        headers: vec![
            ("User-Agent".into(), "FlashPilot-FirmwareHub/0.1".into()),
            ("Accept-Encoding".into(), "identity".into()),
        ],
        policy: RedirectPolicy::HttpsOnly,
        expected_size: expected,
        checksums: HubChecksums::default(),
        zip_eocd: rom.filename.to_ascii_lowercase().ends_with(".zip"),
        out_path: PathBuf::from(out_path),
        resume: true,
    };
    let summary = run_hub_download(&job)?;
    let mut json: serde_json::Value = serde_json::from_str(&summary)
        .unwrap_or_else(|_| serde_json::json!({ "path": out_path }));
    json["brand"] = serde_json::Value::String("xiaomi".into());
    json["codename"] = serde_json::Value::String(rom.codename);
    if !rom.version.is_empty() {
        json["version"] = serde_json::Value::String(rom.version);
    }
    Ok(serde_json::to_string(&json)?)
}

// --- motorola ----------------------------------------------------------------

fn moto_result(parsed: &HubArgs, details: bool) -> Result<String> {
    let model = parsed.require("model")?;
    let imei = parsed.flag("imei").map(|s| s.to_string());
    let serial = parsed.flag("serial").map(|s| s.to_string());
    let carrier = parsed.flag("carrier").map(|s| s.to_string());
    moto_validate_identity(&model, imei.as_deref(), serial.as_deref())?;
    let token = moto_token(parsed)?;
    let session = MotoSession::new(token.clone());
    let rsa_key = moto_fetch_rsa_key(&token)?;
    let items = moto_query_with_bounded_key_refresh(
        &session,
        &rsa_key,
        &token,
        &model,
        imei.as_deref(),
        serial.as_deref(),
        carrier.as_deref(),
    )?;
    if items.is_empty() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(
                "LMSA returned no firmware items for this device".to_string(),
            ),
        ));
    }

    let chosen = items
        .iter()
        .find(|i| carrier.as_deref().map(|c| i.carrier.eq_ignore_ascii_case(c)).unwrap_or(true))
        .ok_or_else(|| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(format!(
                "no firmware for carrier '{}' (found: {})",
                sanitize_text(carrier.as_deref().unwrap_or("")),
                sanitize_text(&items.iter().map(|i| i.carrier.clone()).collect::<Vec<_>>().join(", "))
            )))
        })?;

    let mut extra = serde_json::Map::new();
    extra.insert("market_name".into(), serde_json::Value::String(chosen.market_name.clone()));
    extra.insert("carrier".into(), serde_json::Value::String(chosen.carrier.clone()));
    extra.insert("fingerprint".into(), serde_json::Value::String(chosen.fingerprint.clone()));
    extra.insert("fastboot".into(), serde_json::Value::Bool(chosen.fastboot));
    extra.insert("publish_date".into(), serde_json::Value::String(chosen.publish_date.clone()));
    if details && items.len() > 1 {
        extra.insert(
            "items".into(),
            serde_json::Value::Array(items.iter().map(MotoItem::to_json).collect()),
        );
    }
    if details {
        extra.insert(
            "token_kind".into(),
            serde_json::Value::String(moto_token_kind(&token).to_string()),
        );
    }
    let result = HubResult {
        brand: "motorola",
        model,
        region: chosen.carrier.clone(),
        version: if chosen.rom_name.is_empty() { None } else { Some(chosen.rom_name.clone()) },
        build: if chosen.fingerprint.is_empty() { None } else { Some(chosen.fingerprint.clone()) },
        size_bytes: 0,
        filename: if chosen.rom_name.is_empty() { None } else { Some(chosen.rom_name.clone()) },
        url: if chosen.rom_uri.is_empty() { None } else { Some(chosen.rom_uri.clone()) },
        signed: None,
        found: !chosen.rom_uri.is_empty(),
        checksums: HubChecksums::default(),
        extra,
    };
    result.render()
}

fn moto_download(parsed: &HubArgs, out_path: &str) -> Result<String> {
    let model = parsed.require("model")?;
    let imei = parsed.flag("imei").map(|s| s.to_string());
    let serial = parsed.flag("serial").map(|s| s.to_string());
    let carrier = parsed.flag("carrier").map(|s| s.to_string());
    moto_validate_identity(&model, imei.as_deref(), serial.as_deref())?;
    let token = moto_token(parsed)?;
    let session = MotoSession::new(token.clone());
    let rsa_key = moto_fetch_rsa_key(&token)?;
    let items = moto_query_with_bounded_key_refresh(
        &session,
        &rsa_key,
        &token,
        &model,
        imei.as_deref(),
        serial.as_deref(),
        carrier.as_deref(),
    )?;
    let chosen = items
        .iter()
        .find(|i| !i.rom_uri.is_empty())
        .filter(|i| {
            carrier
                .as_deref()
                .map(|c| i.carrier.eq_ignore_ascii_case(c))
                .unwrap_or(true)
        })
        .ok_or_else(|| {
            BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(
                "no firmware item with a downloadable romResource for this device".to_string(),
            ))
        })?;
    // Probe the S3 object size (range-capable, public).
    let expected = {
        let agent = hub_agent_no_redirects();
        agent
            .head(&chosen.rom_uri)
            .call()
            .ok()
            .and_then(|r| r.header("Content-Length").and_then(|v| v.parse::<u64>().ok()))
    };
    let job = HubDownload {
        url: chosen.rom_uri.clone(),
        headers: vec![("Accept-Encoding".into(), "identity".into())],
        policy: RedirectPolicy::HttpsOnly,
        expected_size: expected,
        checksums: HubChecksums::default(),
        zip_eocd: true,
        out_path: PathBuf::from(out_path),
        resume: true,
    };
    let summary = run_hub_download(&job)?;
    let mut json: serde_json::Value = serde_json::from_str(&summary)
        .unwrap_or_else(|_| serde_json::json!({ "path": out_path }));
    json["brand"] = serde_json::Value::String("motorola".into());
    json["carrier"] = serde_json::Value::String(chosen.carrier.clone());
    json["fingerPrint"] = serde_json::Value::String(chosen.fingerprint.clone());
    Ok(serde_json::to_string(&json)?)
}

// --- apple -------------------------------------------------------------------

fn apple_result(parsed: &HubArgs, details: bool) -> Result<String> {
    let identifier = parsed.require("identifier")?;
    let device = apple_fetch_device(&identifier)?;
    let signed_only = parsed.flags.contains_key("signed-only");
    let unsigned_only = parsed.flags.contains_key("unsigned-only");
    let fw = apple_select_firmware(
        &device,
        parsed.flag("version"),
        parsed.flag("build"),
        signed_only,
        unsigned_only,
    )?;
    let mut extra = serde_json::Map::new();
    extra.insert("device_name".into(), serde_json::Value::String(device.name.clone()));
    if details {
        extra.insert(
            "boards".into(),
            serde_json::Value::Array(
                device
                    .boards
                    .iter()
                    .map(|b| serde_json::Value::String(b.clone()))
                    .collect(),
            ),
        );
        extra.insert(
            "versions".into(),
            serde_json::Value::Array(
                device
                    .firmwares
                    .iter()
                    .map(|f| {
                        serde_json::json!({
                            "version": f.version,
                            "buildid": f.buildid,
                            "signed": f.signed,
                            "releasedate": f.releasedate,
                        })
                    })
                    .collect(),
            ),
        );
    }
    let result = HubResult {
        brand: "apple",
        model: device.identifier.clone(),
        region: String::new(),
        version: if fw.version.is_empty() { None } else { Some(fw.version.clone()) },
        build: if fw.buildid.is_empty() { None } else { Some(fw.buildid.clone()) },
        size_bytes: fw.filesize,
        filename: fw.url.rsplit('/').next().map(|s| s.to_string()),
        url: if fw.url.is_empty() { None } else { Some(fw.url.clone()) },
        signed: Some(fw.signed),
        found: true,
        checksums: HubChecksums {
            md5: if fw.md5sum.is_empty() { None } else { Some(fw.md5sum.clone()) },
            sha1: if fw.sha1sum.is_empty() { None } else { Some(fw.sha1sum.clone()) },
            sha256: if fw.sha256sum.is_empty() { None } else { Some(fw.sha256sum.clone()) },
        },
        extra,
    };
    result.render()
}

fn apple_download(parsed: &HubArgs, out_path: &str) -> Result<String> {
    let identifier = parsed.require("identifier")?;
    let device = apple_fetch_device(&identifier)?;
    let signed_only = parsed.flags.contains_key("signed-only");
    let unsigned_only = parsed.flags.contains_key("unsigned-only");
    let fw = apple_select_firmware(
        &device,
        parsed.flag("version"),
        parsed.flag("build"),
        signed_only,
        unsigned_only,
    )?;
    // ipsw.me is the only provider with strong server-side checksums — use
    // the strongest advertised one (sha256 → sha1 → md5).
    let checksums = HubChecksums {
        md5: if fw.sha256sum.is_empty() && fw.sha1sum.is_empty() && !fw.md5sum.is_empty() {
            Some(fw.md5sum.clone())
        } else {
            None
        },
        sha1: if fw.sha256sum.is_empty() && !fw.sha1sum.is_empty() {
            Some(fw.sha1sum.clone())
        } else {
            None
        },
        sha256: if !fw.sha256sum.is_empty() {
            Some(fw.sha256sum.clone())
        } else {
            None
        },
    };
    if !checksums.any() {
        return Err(BridgeError::Protocol(
            crate::error::ProtocolError::UnexpectedResponse(
                "ipsw.me advertised no checksum for this firmware; refusing an unverifiable download".to_string(),
            ),
        ));
    }
    let job = HubDownload {
        url: fw.url.clone(),
        headers: vec![("Accept-Encoding".into(), "identity".into())],
        policy: RedirectPolicy::HttpsOnly,
        expected_size: if fw.filesize > 0 { Some(fw.filesize) } else { None },
        checksums,
        zip_eocd: false,
        out_path: PathBuf::from(out_path),
        resume: true,
    };
    let summary = run_hub_download(&job)?;
    let mut json: serde_json::Value = serde_json::from_str(&summary)
        .unwrap_or_else(|_| serde_json::json!({ "path": out_path }));
    json["brand"] = serde_json::Value::String("apple".into());
    json["identifier"] = serde_json::Value::String(device.identifier);
    json["buildid"] = serde_json::Value::String(fw.buildid);
    Ok(serde_json::to_string(&json)?)
}

struct FileSink {
    ckpt_path: PathBuf,
    file: Option<File>,
}

impl FileSink {
    async fn new(file_path: impl AsRef<Path>) -> io::Result<Self> {
        let file_path = file_path.as_ref().to_path_buf();
        let ckpt_path = PathBuf::from(format!("{}.ckpt", file_path.display()));
        if let Some(parent) = file_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&file_path)
            .await?;
        Ok(Self {
            ckpt_path,
            file: Some(file),
        })
    }
}

impl PartSink for FileSink {
    async fn existing_len(&mut self) -> io::Result<u64> {
        if let Some(f) = &mut self.file {
            Ok(f.metadata().await?.len())
        } else {
            Ok(0)
        }
    }

    async fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let f = self.file.as_mut().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "file closed"))?;
        f.seek(std::io::SeekFrom::Start(offset)).await?;
        f.read(buf).await
    }

    async fn truncate(&mut self, len: u64) -> io::Result<()> {
        let f = self.file.as_mut().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "file closed"))?;
        f.set_len(len).await
    }

    async fn read_checkpoint(&mut self) -> io::Result<Option<Vec<u8>>> {
        match tokio::fs::read(&self.ckpt_path).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn write(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        let f = self.file.as_mut().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "file closed"))?;
        f.seek(std::io::SeekFrom::Start(offset)).await?;
        f.write_all(data).await?;
        let total_written = offset + data.len() as u64;
        eprintln!("[progress] {total_written}");
        Ok(())
    }

    async fn save_checkpoint(&mut self, meta_bytes: &[u8]) -> io::Result<()> {
        tokio::fs::write(&self.ckpt_path, meta_bytes).await
    }

    async fn clear_checkpoint(&mut self) -> io::Result<()> {
        match tokio::fs::remove_file(&self.ckpt_path).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn on_start(&mut self, start: TransferStart) {
        eprintln!("[firmware-hub] transfer start: {start:?}");
    }
}

pub async fn history(model: &str, region: &str) -> Result<String> {
    let client = FusClient::new().map_err(|e| BridgeError::Internal(e.to_string()))?;
    let info = client.fetch_history(model, region).await.map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string())))?;
    let json = serde_json::json!({
        "latest": info.latest,
        "previous": info.previous,
        "beta": info.beta,
    });
    Ok(serde_json::to_string(&json)?)
}

pub async fn info(model: &str, region: &str, version: &str) -> Result<String> {
    let client = FusClient::new().map_err(|e| BridgeError::Internal(e.to_string()))?;
    let bin_info = client.fetch_binary_info(model, region, version).await.map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string())))?;
    let json = serde_json::json!({
        "version": bin_info.version(),
        "filename": bin_info.filename(),
        "decrypted_filename": bin_info.decrypted_filename(),
        "size_bytes": bin_info.encrypted_size(),
        "model": model,
        "region": region,
    });
    Ok(serde_json::to_string(&json)?)
}

pub async fn download(model: &str, region: &str, version: &str, out_path: &str) -> Result<String> {
    let client = FusClient::new().map_err(|e| BridgeError::Internal(e.to_string()))?;
    eprintln!("[firmware-hub] fetching binary info for {model} ({region}) v{version}...");
    let bin_info = client.fetch_binary_info(model, region, version).await.map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string())))?;
    eprintln!("[firmware-hub] initializing download session (size: {} bytes)...", bin_info.encrypted_size());
    let session = client.init_download(bin_info).await.map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string())))?;
    
    let target_path = PathBuf::from(out_path);
    let final_path = if target_path.is_dir() {
        target_path.join(session.info().decrypted_filename())
    } else {
        target_path
    };

    eprintln!("[firmware-hub] starting download and decryption into {}...", final_path.display());
    let mut sink = FileSink::new(&final_path).await?;
    let config = TransferConfig::default();
    let fingerprint = session.info().fingerprint();

    transfer_resumable(&session, &mut sink, fingerprint, &config, std::future::pending()).await
        .map_err(|e| BridgeError::Io(format!("transfer failed: {e}")))?;

    eprintln!("[firmware-hub] download & decryption completed successfully: {}", final_path.display());
    Ok(final_path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transsion_fingerprint_includes_region_and_itel_prefix() {
        let inputs = TranssionIdentityInputs {
            oem: "itel".into(),
            product_base: "X6850".into(),
            region: "IN".into(),
            android_version: "14".into(),
            build_tag: "UP1A.231005.007".into(),
            incremental: "260701V1096".into(),
        };
        let fp = transsion_fingerprint(&inputs).unwrap();
        assert_eq!(
            fp,
            "itel/X6850-IN/itel-X6850:14/UP1A.231005.007/260701V1096:user/release-keys"
        );

        let inputs = TranssionIdentityInputs {
            oem: "TECNO".into(),
            product_base: "KL7".into(),
            region: "OP".into(),
            android_version: "14".into(),
            build_tag: "UP1A.231005.007".into(),
            incremental: "260701V1096".into(),
        };
        assert_eq!(
            transsion_fingerprint(&inputs).unwrap(),
            "TECNO/KL7-OP/TECNO-KL7:14/UP1A.231005.007/260701V1096:user/release-keys"
        );
    }

    #[test]
    fn transsion_checkin_encoder_roundtrip_varints() {
        let identity = TranssionIdentity {
            imei: "123456789012345".into(),
            digest: "1-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            serial: "01234567".into(),
            mac: "aabbccddeeff".into(),
        };
        let body = transsion_build_checkin(&identity, "TECNO/KL7-OP/TECNO-KL7:14/UP1A.231005.007/1:user/release-keys", "KL7");
        assert!(!body.is_empty());
        assert_eq!(pb_read_varint(&[0x7f], 0), Some((127, 1)));
        assert_eq!(pb_read_varint(&[0x80, 0x01], 0), Some((128, 2)));
        let mut encoded = Vec::new();
        pb_put_varint(&mut encoded, 128);
        assert_eq!(pb_read_varint(&encoded, 0), Some((128, 2)));
        assert!(body.len() > 20);
    }

    #[test]
    fn transsion_url_allowlist_accepts_google_ota_only() {
        assert!(is_allowed_ota_url("https://android.googleapis.com/packages/ota/one.zip"));
        assert!(is_allowed_ota_url("https://android.googleapis.com/packages/ota-api/two.zip"));
        assert!(!is_allowed_ota_url("http://android.googleapis.com/packages/ota/one.zip"));
        assert!(!is_allowed_ota_url("https://evil.example/packages/ota/one.zip"));
        assert!(!is_allowed_ota_url("https://android.googleapis.com.evil.example/packages/ota/one.zip"));
    }

    #[test]
    fn oplus_ecb_and_ctr_roundtrip_fixed_key() {
        let pseudo_ecb = "0abcdefghijklmn";
        let encrypted_ecb = oplus_encrypt(1, "{\"ok\":true}", pseudo_ecb).unwrap();
        assert_eq!(oplus_decrypt(1, &encrypted_ecb).unwrap(), "{\"ok\":true}");

        let pseudo_ctr = "012345678901234";
        let encrypted_ctr = oplus_encrypt(3, "{\"ok\":true}", pseudo_ctr).unwrap();
        assert_eq!(oplus_decrypt(3, &encrypted_ctr).unwrap(), "{\"ok\":true}");
    }

    #[test]
    fn oplus_real_key_derivation_is_stable() {
        let key = oplus_real_key("012345678901234").unwrap();
        assert_eq!(key.len(), 16);
        assert_eq!(oplus_real_key("112345678901234").unwrap().len(), 16);
    }

    #[test]
    fn xiaomi_region_mapping_and_json_fixtures() {
        let (codename, region) = xiaomi_codename_region("sweet_global");
        assert_eq!(codename, "sweet");
        assert_eq!(region, "global");

        let apple: AppleDevice = apple_parse_device(&serde_json::json!({
            "name": "iPhone 14 Pro", "identifier": "iPhone15,2",
            "boards": [],
            "firmwares": [{"identifier":"iPhone15,2","version":"18.6","buildid":"22G86",
                "sha1sum":"abc","md5sum":"def","sha256sum":"123","filesize":10,
                "url":"https://example.invalid/iPhone.ipsw","releasedate":"2025-07-29","signed":false}]
        })).unwrap();
        assert_eq!(apple.identifier, "iPhone15,2");
        assert_eq!(apple.firmwares.len(), 1);

        let moto: serde_json::Value = serde_json::json!({
            "code":"0000", "desc":"Request success", "content":[{
                "modelName":"XT2435-1", "marketName":"motorola razr 2025",
                "carrier":"retla", "platform":"MTK", "fingerPrint":"fingerprint",
                "fastboot":true,
                "romResource":{"name":"XT2435-1.zip","uri":"https://example.invalid/rom.zip","publishDate":"2026-01-01"}
            }]
        });
        assert_eq!(moto["content"][0]["modelName"], "XT2435-1");
    }

    #[test]
    fn resume_negotiation_206_416_200_accounting() {
        assert_eq!(resume_negotiation(206, "bytes 1024-2047/4096", 1024), (true, 1024));
        assert_eq!(resume_negotiation(206, "bytes 0-1023/4096", 1024), (false, 0));
        assert_eq!(resume_negotiation(416, "bytes */4096", 4096), (false, 0));
        assert_eq!(resume_negotiation(200, "", 1024), (false, 0));
    }

    #[test]
    fn oplus_supplied_url_prefers_direct_url_not_lookup() {
        assert!(oplus_supplied_url_is_download_check("https://ota.example/downloadCheck?id=1"));
        assert!(!oplus_supplied_url_is_download_check("https://cdn.example/firmware.zip"));
    }

    #[test]
    fn motorola_identity_validation_and_fingerprint_status() {
        assert!(moto_validate_identity("XT2435-1", Some("123456789012345"), None).is_ok());
        assert!(moto_validate_identity("XT2435-1", None, Some("SERIAL-ABC123")).is_ok());
        assert!(moto_validate_identity("XT2435-1", Some("123"), None).is_err());
        assert!(moto_validate_identity("XT2435-1", None, Some("bad/serial")).is_err());
        let err = BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(
            "LMSA rejected the device fingerprint header (410)".to_string()
        ));
        assert!(moto_fingerprint_status(&err));
    }

    #[test]
    fn apple_signed_unsigned_selection() {
        let device = apple_parse_device(&serde_json::json!({
            "name":"Test iPhone", "identifier":"iPhone15,2", "boards":[],
            "firmwares":[
                {"version":"18.6","buildid":"22G86","filesize":10,"url":"https://example.invalid/signed.ipsw","signed":true},
                {"version":"18.7","buildid":"22H20","filesize":10,"url":"https://example.invalid/unsigned.ipsw","signed":false}
            ]
        })).unwrap();
        assert!(apple_select_firmware(&device, None, None, true, false).unwrap().signed);
        assert!(!apple_select_firmware(&device, None, None, false, true).unwrap().signed);
        assert!(apple_select_firmware(&device, None, None, false, false).is_ok());
        assert!(apple_select_firmware(&device, None, None, true, true).is_err());
    }

    #[test]
    fn xiaomi_branch_and_phone_selection_normalize() {
        assert_eq!(normalize_xiaomi_branch("Developer"), "developer");
        assert_eq!(normalize_xiaomi_branch("BETA"), "stable");
        let (id, name) = normalize_xiaomi_phone_selection(Some(" 123 "), Some(" Redmi Note  "));
        assert_eq!(id.as_deref(), Some("123"));
        assert_eq!(name.as_deref(), Some("Redmi Note"));
    }

    #[test]
    fn zip_eocd_and_disk_margin_sanity() {
        let mut eocd = vec![b'P', b'K', 0x05, 0x06];
        eocd.extend(std::iter::repeat(0u8).take(18));
        assert!(zip_tail_has_valid_eocd(&eocd));
        assert!(!zip_tail_has_valid_eocd(b"not a zip"));
        assert_eq!(DISK_MARGIN_BYTES, 16 * 1024 * 1024);
    }
}
