//! AI audio transcription via OpenAI-compatible `/audio/transcriptions` endpoints.

use std::time::Duration;

use crate::error::{BridgeError, Result};

const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_MODEL: &str = "whisper-1";
const DEFAULT_TIMEOUT_SECS: u64 = 60;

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
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(cfg.timeout_secs))
        .build();
    let response = agent
        .post(&url)
        .set("Authorization", &format!("Bearer {}", cfg.api_key))
        .set("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .send_bytes(&body)
        .map_err(|e| {
            let msg = match e {
                ureq::Error::Status(code, resp) => {
                    let detail = resp.into_string().unwrap_or_default();
                    format!("transcription failed: HTTP {code}: {detail}")
                }
                other => format!("transcribe request failed: {other}"),
            };
            BridgeError::Internal(msg)
        })?;
    let status = response.status();
    let body = response
        .into_string()
        .map_err(|e| BridgeError::Internal(format!("failed to read transcription response: {e}")))?;
    if !(200..300).contains(&status) {
        return Err(BridgeError::Internal(format!(
            "transcription failed: HTTP {status}: {body}"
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
