//! AI audio transcription via OpenAI-compatible `/audio/transcriptions` endpoints.

use std::time::Duration;

use crate::error::{BridgeError, Result};

const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_MODEL: &str = "whisper-1";
const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Upper bound for the TCP/TLS connect phase inside the overall request budget,
/// so a black-holed endpoint fails fast and distinctly from a slow upload.
const CONNECT_TIMEOUT_SECS: u64 = 15;
/// Maximum characters of provider error text kept for the user-visible message.
const ERROR_DETAIL_MAX_CHARS: usize = 400;
/// Maximum bytes read from a provider error body before sanitising it.
const ERROR_BODY_READ_LIMIT: usize = 8192;
/// Token-like runs at least this long are treated as credentials and redacted.
const TOKEN_REDACT_MIN_CHARS: usize = 32;
/// Placeholder substituted for secret or identifying fragments.
const REDACTED: &str = "[redacted]";

#[derive(Debug)]
pub struct TranscribeConfig {
    pub file: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub language: String,
    pub timeout_secs: u64,
}

pub fn run(args: &[String]) -> Result<String> {
    let cfg = parse_transcribe_args(args)?;
    transcribe(&cfg)
}

pub fn parse_transcribe_args(args: &[String]) -> Result<TranscribeConfig> {
    let mut file: Option<String> = None;
    let mut base_url: Option<String> = None;
    let mut model: Option<String> = None;
    let mut api_key: Option<String> = None;
    let mut language: Option<String> = None;
    let mut timeout_secs: Option<u64> = None;

    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].clone();
        let (key, inline_value) = match arg.strip_prefix("--") {
            Some(rest) => match rest.split_once('=') {
                Some((k, v)) => (k.to_string(), Some(v.to_string())),
                None => (rest.to_string(), None),
            },
            None => {
                return Err(BridgeError::InvalidArgument(format!(
                    "unexpected argument '{arg}' (expected --file <wav>)"
                )));
            }
        };
        if !matches!(
            key.as_str(),
            "file" | "base-url" | "model" | "language" | "key" | "timeout"
        ) {
            return Err(BridgeError::InvalidArgument(format!(
                "unknown option '--{key}'"
            )));
        }
        let value = match inline_value {
            Some(v) => v,
            None => {
                i += 1;
                match args.get(i) {
                    Some(v) => v.clone(),
                    None => {
                        return Err(BridgeError::InvalidArgument(format!(
                            "option '--{key}' requires a value"
                        )));
                    }
                }
            }
        };
        match key.as_str() {
            "file" => file = Some(value),
            "base-url" => base_url = Some(value),
            "model" => model = Some(value),
            "language" => language = Some(value),
            "key" => api_key = Some(value),
            "timeout" => {
                // Seconds may arrive as "60" or "60.0" (the GUI passes a float).
                let secs = value.parse::<f64>().map_err(|_| {
                    BridgeError::InvalidArgument(format!("invalid --timeout value: {value}"))
                })?;
                timeout_secs = Some(secs.round() as u64);
            }
            other => {
                return Err(BridgeError::InvalidArgument(format!(
                    "unknown option '--{other}'"
                )));
            }
        }
        i += 1;
    }

    let file = file.ok_or_else(|| {
        BridgeError::InvalidArgument("missing required option '--file <wav>'".to_string())
    })?;
    let base_url = base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
    let model = model.unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let language = language.unwrap_or_default();
    let timeout_secs = timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
    let api_key = match api_key {
        Some(k) if !k.trim().is_empty() => k,
        _ => std::env::var("FLASHPILOT_AI_KEY").unwrap_or_default(),
    };

    Ok(TranscribeConfig {
        file,
        base_url,
        model,
        api_key,
        language,
        timeout_secs,
    })
}

pub fn transcribe(cfg: &TranscribeConfig) -> Result<String> {
    let file = cfg.file.trim();
    if file.is_empty() {
        return Err(BridgeError::InvalidArgument(
            "missing required option '--file <wav>'".to_string(),
        ));
    }
    if cfg.api_key.trim().is_empty() {
        return Err(BridgeError::InvalidArgument(
            "missing API key: pass --key <key> or set FLASHPILOT_AI_KEY".to_string(),
        ));
    }
    let bytes = std::fs::read(file)
        .map_err(|e| BridgeError::Io(format!("failed to read {}: {e}", file)))?;
    let boundary = "----FlashPilotAI";
    let body = build_multipart_body(
        boundary,
        file,
        content_type_for(file),
        &bytes,
        &cfg.model,
        &cfg.language,
    );
    let url = format!("{}/audio/transcriptions", cfg.base_url.trim_end_matches('/'));
    let connect_secs = cfg.timeout_secs.min(CONNECT_TIMEOUT_SECS);
    let mut builder = ureq::AgentBuilder::new().timeout(Duration::from_secs(cfg.timeout_secs));
    if connect_secs > 0 {
        builder = builder.timeout_connect(Duration::from_secs(connect_secs));
    }
    let agent = builder.build();
    let response = agent
        .post(&url)
        .set("Authorization", &format!("Bearer {}", cfg.api_key))
        .set("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .send_bytes(&body)
        .map_err(|e| {
            BridgeError::Internal(request_failure_message(
                e,
                cfg.timeout_secs,
                connect_secs,
            ))
        })?;
    let status = response.status();
    let body = response
        .into_string()
        .map_err(|e| BridgeError::Internal(format!("failed to read transcription response: {e}")))?;
    if !(200..300).contains(&status) {
        return Err(BridgeError::Internal(http_failure_message(
            status,
            &sanitize_error_detail(&body),
        )));
    }
    extract_transcription_text(&body)
}

/// Guess the multipart Content-Type for the file part from its extension,
/// defaulting to `audio/wav`.
fn content_type_for(filename: &str) -> &'static str {
    let ext = std::path::Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp3" | "m4a" | "mp4" | "mpeg" | "ogg" | "oga" => "audio/mpeg",
        "flac" => "audio/flac",
        _ => "audio/wav",
    }
}

/// Quote a filename for the `Content-Disposition` header: backslashes and
/// double quotes are escaped and control characters (including CR/LF) are
/// dropped, so a crafted name cannot break out of the header or inject parts.
fn escape_multipart_filename(filename: &str) -> String {
    let mut out = String::with_capacity(filename.len());
    for c in filename.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Build a multipart/form-data body for the Whisper-compatible endpoint:
/// file part, optional `model`, optional `language`, closing boundary.
fn build_multipart_body(
    boundary: &str,
    filename: &str,
    content_type: &str,
    data: &[u8],
    model: &str,
    language: &str,
) -> Vec<u8> {
    let filename = escape_multipart_filename(filename);
    let mut body: Vec<u8> = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
    )
    .as_bytes()
    .to_vec();
    body.extend_from_slice(data);
    body.extend_from_slice(
        format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n")
            .as_bytes(),
    );
    if !language.trim().is_empty() {
        body.extend_from_slice(
            format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{language}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// Build the user-visible message for a failed transcription request.
fn request_failure_message(err: ureq::Error, total_secs: u64, connect_secs: u64) -> String {
    match err {
        ureq::Error::Status(code, resp) => {
            let detail = read_error_detail(resp);
            http_failure_message(code, &detail)
        }
        ureq::Error::Transport(transport) => match timeout_phase(&transport) {
            Some(TimeoutPhase::Connect) => format!(
                "transcription request could not connect within {connect_secs}s \
                 (configured timeout {total_secs}s); check the network and --base-url"
            ),
            Some(TimeoutPhase::Transfer) => format!(
                "transcription request timed out after the configured {total_secs}s \
                 while uploading or awaiting the response; try a shorter clip or a larger --timeout"
            ),
            None => format!(
                "transcribe request failed: {}",
                sanitize_error_detail(&transport.to_string())
            ),
        },
    }
}

/// Format an HTTP failure with an already-sanitised detail string.
fn http_failure_message(code: u16, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        format!("transcription failed: HTTP {code}")
    } else {
        format!("transcription failed: HTTP {code}: {detail}")
    }
}

/// Which part of a request ran out of time.
enum TimeoutPhase {
    /// The TCP/TLS connection could not be established.
    Connect,
    /// The request body upload or the response read was too slow.
    Transfer,
}

/// Classify a transport error as a connect-phase or transfer-phase timeout,
/// or `None` when it failed for another reason.
fn timeout_phase(transport: &ureq::Transport) -> Option<TimeoutPhase> {
    use std::error::Error as _;
    let timed_out = transport
        .source()
        .and_then(|s| s.downcast_ref::<std::io::Error>())
        .map(|e| e.kind() == std::io::ErrorKind::TimedOut)
        .unwrap_or(false);
    if !timed_out {
        return None;
    }
    Some(match transport.kind() {
        ureq::ErrorKind::ConnectionFailed => TimeoutPhase::Connect,
        _ => TimeoutPhase::Transfer,
    })
}

/// Read a bounded slice of a provider error body and sanitise it for display.
fn read_error_detail(response: ureq::Response) -> String {
    use std::io::Read as _;
    let mut buf: Vec<u8> = Vec::new();
    let read = response
        .into_reader()
        .take(ERROR_BODY_READ_LIMIT as u64)
        .read_to_end(&mut buf);
    match read {
        Ok(_) => sanitize_error_detail(&String::from_utf8_lossy(&buf)),
        Err(e) => format!("<unreadable response body: {e}>"),
    }
}

/// Turn raw provider error text into a short, single-line message safe to show
/// in a toast: control characters collapse to spaces, credentials and
/// identifiers are replaced with [`REDACTED`], and the result is length-capped.
fn sanitize_error_detail(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len().min(ERROR_DETAIL_MAX_CHARS + 16));
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() || c.is_control() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            i += 1;
            continue;
        }
        if starts_with_ignore_case(&chars[i..], "/home/") || starts_with_ignore_case(&chars[i..], "/users/")
        {
            i = consume_while(&chars, i, is_path_char);
            out.push_str(REDACTED);
            continue;
        }
        if let Some(end) = email_run(&chars, i) {
            out.push_str(REDACTED);
            i = end;
            continue;
        }
        if is_token_char(c) {
            let mut end = consume_while(&chars, i, is_token_char);
            let run: String = chars[i..end].iter().collect();
            if run.len() >= TOKEN_REDACT_MIN_CHARS || run.to_ascii_lowercase().starts_with("sk-") {
                // Extend over dotted separators so key fragments do not leak.
                end = consume_while(&chars, end, is_secret_char);
                out.push_str(REDACTED);
            } else if is_imei_like(&run) {
                out.push_str(REDACTED);
            } else {
                out.push_str(&run);
            }
            i = end;
            continue;
        }
        out.push(c);
        i += 1;
    }
    cap_error_detail(out.trim_end())
}

/// Enforce [`ERROR_DETAIL_MAX_CHARS`] on a sanitised detail string.
fn cap_error_detail(text: &str) -> String {
    if text.chars().count() <= ERROR_DETAIL_MAX_CHARS {
        return text.to_string();
    }
    let mut capped: String = text.chars().take(ERROR_DETAIL_MAX_CHARS).collect();
    capped.push('…');
    capped
}

/// A bare 14–16 digit run is treated as an IMEI/serial-like identifier.
fn is_imei_like(run: &str) -> bool {
    (14..=16).contains(&run.len()) && run.chars().all(|c| c.is_ascii_digit())
}

/// End index of a plausible e-mail address starting at `start`, if any.
fn email_run(chars: &[char], start: usize) -> Option<usize> {
    if !is_email_char(chars[start]) {
        return None;
    }
    let end = consume_while(chars, start, is_email_char);
    let run: String = chars[start..end].iter().collect();
    let (local, domain) = run.split_once('@')?;
    if local.is_empty()
        || domain.is_empty()
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return None;
    }
    Some(end)
}

/// Advance over characters while `pred` holds, returning the end index.
fn consume_while(chars: &[char], start: usize, pred: fn(char) -> bool) -> usize {
    let mut end = start;
    while end < chars.len() && pred(chars[end]) {
        end += 1;
    }
    end
}

/// Case-insensitive ASCII prefix check over a character slice.
fn starts_with_ignore_case(chars: &[char], prefix: &str) -> bool {
    let prefix: Vec<char> = prefix.chars().collect();
    chars.len() >= prefix.len()
        && chars[..prefix.len()]
            .iter()
            .zip(prefix.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// Characters that may appear in a credential-like token run.
fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/')
}

/// Token characters plus dotted separators, for extending a redacted key.
fn is_secret_char(c: char) -> bool {
    is_token_char(c) || c == '.'
}

/// Characters that may appear in an e-mail address.
fn is_email_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-' | '@')
}

/// Characters that may appear in an absolute home-directory path.
fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.' | '~' | '+' | '@')
}

/// Extract the transcribed text from a `/audio/transcriptions` JSON response.
fn extract_transcription_text(resp_json: &str) -> Result<String> {
    let parsed: serde_json::Value = serde_json::from_str(resp_json).map_err(|e| {
        BridgeError::Internal(format!("invalid transcription response JSON: {e}"))
    })?;
    let text = parsed
        .get("text")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        return Err(BridgeError::Internal(
            "transcription response missing 'text'".to_string(),
        ));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcribe_args_defaults() {
        let raw = vec![
            "--file".to_string(),
            "/tmp/sample.wav".to_string(),
            "--key".to_string(),
            "test-key".to_string(),
        ];
        let cfg = parse_transcribe_args(&raw).unwrap();
        assert_eq!(cfg.file, "/tmp/sample.wav");
        assert_eq!(cfg.base_url, "https://api.openai.com/v1");
        assert_eq!(cfg.model, "whisper-1");
        assert_eq!(cfg.language, "");
        assert_eq!(cfg.timeout_secs, 60);
        assert_eq!(cfg.api_key, "test-key");
    }

    #[test]
    fn transcribe_args_env_key_fallback() {
        std::env::set_var("FLASHPILOT_AI_KEY", "env-key");
        let raw = vec!["--file".to_string(), "/tmp/sample.wav".to_string()];
        let cfg = parse_transcribe_args(&raw).unwrap();
        assert_eq!(cfg.api_key, "env-key");
        std::env::remove_var("FLASHPILOT_AI_KEY");
    }

    #[test]
    fn transcribe_args_missing_file_is_invalid() {
        let err = parse_transcribe_args(&[]).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)));
    }

    #[test]
    fn transcribe_args_unknown_option_is_invalid() {
        let raw = vec!["--file".to_string(), "/tmp/sample.wav".to_string(), "--bogus".to_string()];
        let err = parse_transcribe_args(&raw).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)));
    }

    #[test]
    fn transcribe_args_missing_value_is_invalid() {
        let raw = vec!["--file".to_string()];
        let err = parse_transcribe_args(&raw).unwrap_err();
        assert!(matches!(err, BridgeError::InvalidArgument(_)));
    }

    #[test]
    fn transcribe_args_supports_inline_equals_form() {
        let raw = vec![
            "--file=/tmp/sample.wav".to_string(),
            "--base-url=https://example.com/v1".to_string(),
            "--model=small".to_string(),
            "--language=en".to_string(),
            "--timeout=30".to_string(),
            "--key=abc".to_string(),
        ];
        let cfg = parse_transcribe_args(&raw).unwrap();
        assert_eq!(cfg.file, "/tmp/sample.wav");
        assert_eq!(cfg.base_url, "https://example.com/v1");
        assert_eq!(cfg.model, "small");
        assert_eq!(cfg.language, "en");
        assert_eq!(cfg.timeout_secs, 30);
        assert_eq!(cfg.api_key, "abc");
    }

    #[test]
    fn transcribe_args_accept_float_timeout() {
        let raw = vec![
            "--file".to_string(),
            "/tmp/sample.wav".to_string(),
            "--timeout=60.0".to_string(),
        ];
        let cfg = parse_transcribe_args(&raw).unwrap();
        assert_eq!(cfg.timeout_secs, 60);
    }

    #[test]
    fn multipart_body_contains_file_model_and_language() {
        let body = build_multipart_body(
            "----FlashPilotAI",
            "clip.wav",
            "audio/wav",
            b"RIFF1234WAVEfmt ",
            "whisper-1",
            "en",
        );
        let s = String::from_utf8_lossy(&body).to_string();
        assert!(s.starts_with("--"));
        assert!(s.contains("name=\"file\""));
        assert!(s.contains("filename=\"clip.wav\""));
        assert!(s.contains("Content-Type: audio/wav"));
        assert!(s.contains("name=\"model\"\r\n\r\nwhisper-1"));
        assert!(s.contains("name=\"language\"\r\n\r\nen"));
        assert!(s.trim_end().ends_with("--"));
    }

    #[test]
    fn multipart_body_omits_empty_language() {
        let body = build_multipart_body(
            "----FlashPilotAI",
            "clip.wav",
            "audio/wav",
            b"RIFF1234",
            "whisper-1",
            "",
        );
        let s = String::from_utf8_lossy(&body).to_string();
        assert!(!s.contains("name=\"language\""));
    }

    #[test]
    fn content_type_defaults_for_unknown_extension() {
        assert_eq!(content_type_for("clip.mp3"), "audio/mpeg");
        assert_eq!(content_type_for("clip.wav"), "audio/wav");
        assert_eq!(content_type_for("clip.unknown"), "audio/wav");
    }

    #[test]
    fn multipart_filename_escapes_quotes_and_strips_crlf() {
        let body = build_multipart_body(
            "----FlashPilotAI",
            "ev\"il\r\nX-Injected: 1.wav",
            "audio/wav",
            b"RIFF1234",
            "whisper-1",
            "",
        );
        let s = String::from_utf8_lossy(&body).to_string();
        // The quote is escaped and the CR/LF payload is gone entirely.
        assert!(
            s.contains("filename=\"ev\\\"ilX-Injected: 1.wav\""),
            "unexpected disposition: {s}"
        );
        assert!(!s.contains("\r\nX-Injected"), "header injection survived: {s}");
        // Exactly one file part, so nothing was injected as a new part.
        assert_eq!(s.matches("filename=").count(), 1, "body: {s}");
    }

    #[test]
    fn multipart_filename_escapes_backslashes() {
        let body = build_multipart_body(
            "----FlashPilotAI",
            "C:\\temp\\clip.wav",
            "audio/wav",
            b"RIFF1234",
            "whisper-1",
            "",
        );
        let s = String::from_utf8_lossy(&body).to_string();
        assert!(
            s.contains("filename=\"C:\\\\temp\\\\clip.wav\""),
            "unexpected disposition: {s}"
        );
    }

    #[test]
    fn multipart_body_embeds_audio_bytes_and_fields() {
        let audio = b"RIFF\x00\x01\xff\xfeWAVEfmt binarypayload";
        let body = build_multipart_body(
            "----FlashPilotAI",
            "clip.wav",
            "audio/wav",
            audio,
            "whisper-1",
            "en",
        );
        assert!(
            body.windows(audio.len()).any(|w| w == audio),
            "audio bytes were altered"
        );
        let s = String::from_utf8_lossy(&body).to_string();
        assert!(s.contains("name=\"model\"\r\n\r\nwhisper-1\r\n"));
        assert!(s.contains("name=\"language\"\r\n\r\nen\r\n"));
        assert!(s.contains("Content-Type: audio/wav"));
    }

    #[test]
    fn error_detail_redacts_credentials_and_identifiers() {
        let long_token = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
        let raw = format!(
            "bad key sk-live-ABC123.DEF: hint for user@example.com, \
             imei 356789012345671, path /home/elijah/secret/clip.wav, \
             path /Users/bob/Library/x and Bearer {long_token} denied"
        );
        let out = sanitize_error_detail(&raw);
        assert!(!out.contains("sk-live"), "api key leaked: {out}");
        assert!(!out.contains("ABC123"), "api key leaked: {out}");
        assert!(!out.contains("user@example.com"), "email leaked: {out}");
        assert!(!out.contains("356789012345671"), "imei leaked: {out}");
        assert!(!out.contains("elijah"), "home path leaked: {out}");
        assert!(!out.contains("bob"), "home path leaked: {out}");
        assert!(!out.contains(long_token), "bearer token leaked: {out}");
        assert!(out.contains(REDACTED), "no redaction marker: {out}");
        assert!(!out.contains('\r') && !out.contains('\n'));
    }

    #[test]
    fn error_detail_caps_length() {
        let raw = "provider error ".repeat(200);
        let out = sanitize_error_detail(&raw);
        assert!(
            out.chars().count() <= ERROR_DETAIL_MAX_CHARS + 1,
            "detail not capped: {} chars",
            out.chars().count()
        );
        assert!(out.ends_with('…'), "truncated detail should be marked");
    }

    #[test]
    fn error_detail_collapses_control_characters() {
        let out = sanitize_error_detail("boom\r\n\tline\u{7}two");
        assert_eq!(out, "boom line two");
    }

    #[test]
    fn error_detail_keeps_plain_text() {
        let out = sanitize_error_detail("invalid_request_error: audio file too short");
        assert_eq!(out, "invalid_request_error: audio file too short");
    }

    #[test]
    fn http_failure_message_omits_empty_detail() {
        let msg = http_failure_message(500, "");
        assert_eq!(msg, "transcription failed: HTTP 500");
        let msg = http_failure_message(401, "invalid key");
        assert_eq!(msg, "transcription failed: HTTP 401: invalid key");
    }

    #[test]
    fn transcription_text_parses_openai_response() {
        let text = extract_transcription_text(
            r#"{"id":"abc","object":"transcription","text":"hello world"}"#,
        )
        .unwrap();
        assert_eq!(text, "hello world");
    }

    #[test]
    fn transcription_text_rejects_missing_text() {
        let err = extract_transcription_text(r#"{"id":"abc"}"#).unwrap_err();
        assert!(matches!(err, BridgeError::Internal(_)));
    }

    #[test]
    fn transcription_text_rejects_bad_json() {
        let err = extract_transcription_text("not-json").unwrap_err();
        assert!(matches!(err, BridgeError::Internal(_)));
    }
}
