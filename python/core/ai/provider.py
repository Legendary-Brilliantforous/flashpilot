"""Chat providers for the AI advisor.

Two wire formats, one interface:

* ``openai`` — any OpenAI-compatible ``/chat/completions`` endpoint (OpenAI,
  OpenRouter, Groq, Mistral, and local servers such as Ollama or
  ``llama-server`` which speak the same schema);
* ``gemini`` — Google's native ``generativelanguage`` streaming API.

Only ``urllib`` is used, so the feature adds no HTTP dependency. Calls are
blocking generators: the GUI runs them in a worker thread and forwards
chunks to the UI, exactly like the existing update checker.

Nothing here logs the API key; error bodies are redacted before they reach a
message, and the key is only placed in the request header.
"""

from __future__ import annotations

import json
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, replace

from . import guard


class ProviderError(RuntimeError):
    """A provider call failed (bad key, quota, network, malformed reply)."""

    def __init__(self, message: str, status: int | None = None):
        super().__init__(message)
        self.status = status


@dataclass(frozen=True)
class Preset:
    """A selectable provider endpoint."""

    id: str
    label: str
    kind: str
    base_url: str
    model: str
    needs_key: bool = True
    note: str = ""


PRESETS: dict[str, Preset] = {
    "openai": Preset(
        "openai", "OpenAI", "openai",
        "https://api.openai.com/v1", "gpt-4o-mini",
        note="Platform key from platform.openai.com",
    ),
    "openrouter": Preset(
        "openrouter", "OpenRouter", "openai",
        "https://openrouter.ai/api/v1", "openai/gpt-4o-mini",
        note="One key for many models",
    ),
    "groq": Preset(
        "groq", "Groq", "openai",
        "https://api.groq.com/openai/v1", "llama-3.3-70b-versatile",
        note="Fast hosted inference",
    ),
    "gemini": Preset(
        "gemini", "Google Gemini", "gemini",
        "https://generativelanguage.googleapis.com/v1beta",
        "gemini-2.0-flash",
        note="Native Google API",
    ),
    "local": Preset(
        "local", "Local (Ollama / llama.cpp)", "openai",
        "http://localhost:11434/v1", "llama3.2",
        needs_key=False,
        note="Runs on this machine; no cloud key",
    ),
    "custom": Preset(
        "custom", "Custom OpenAI-compatible", "openai",
        "", "",
        note="Any /v1 endpoint that speaks chat/completions",
    ),
}


def preset(preset_id: str) -> Preset:
    """Look up a preset, falling back to ``custom``."""
    return PRESETS.get(preset_id or "", PRESETS["custom"])


@dataclass
class ProviderConfig:
    """Everything needed to talk to one endpoint."""

    preset_id: str = "openai"
    kind: str = "openai"
    base_url: str = ""
    model: str = ""
    api_key: str = ""
    temperature: float = 0.2
    max_tokens: int = 1200
    timeout: float = 60.0
    retry_delay: float = 1.0

    @classmethod
    def from_preset(
        cls, preset_id: str, api_key: str = "", model: str = ""
    ) -> "ProviderConfig":
        """Build a config from a preset, overriding model when given."""
        chosen = preset(preset_id)
        return cls(
            preset_id=chosen.id,
            kind=chosen.kind,
            base_url=chosen.base_url,
            model=model or chosen.model,
            api_key=api_key,
        )

    def with_key(self, api_key: str) -> "ProviderConfig":
        return replace(self, api_key=api_key or "")

    @property
    def needs_key(self) -> bool:
        return preset(self.preset_id).needs_key

    @property
    def is_local(self) -> bool:
        return self.preset_id == "local" or "localhost" in (self.base_url or "") \
            or "127.0.0.1" in (self.base_url or "")


def list_models(config: ProviderConfig) -> list[str]:
    """Model ids the configured endpoint offers (read-only GET).

    OpenAI-compatible endpoints: GET {base}/models -> {"data": [{"id": ...}]}.
    Ollama (base ending in /v1): GET {base without /v1}/api/tags -> {"models": [{"name": ...}]}.
    Gemini: GET {base}/models -> {"models": [{"name": "models/gemini-..."}]} (strip the "models/" prefix).

    Returns a sorted, de-duplicated list. NEVER raises: on any network, HTTP,
    JSON or shape problem it returns [] so the UI can simply say "none found".
    Uses the configured timeout, capped at 10 seconds. Sends the API key as a
    Bearer token when the config needs one; for Gemini use the ``x-goog-api-key``
    header. Local endpoints need no key.
    """
    try:
        base = (config.base_url or "").rstrip("/")
        is_ollama = config.preset_id == "local" and base.endswith("/v1")
        if config.kind == "gemini":
            url = f"{base}/models"
        elif is_ollama:
            url = f"{base[:-len('/v1')]}/api/tags"
        else:
            url = f"{base}/models"

        headers = {}
        if config.needs_key and config.api_key:
            if config.kind == "gemini":
                headers["x-goog-api-key"] = config.api_key
            else:
                headers["Authorization"] = f"Bearer {config.api_key}"
        request = urllib.request.Request(url, headers=headers, method="GET")
        timeout = min(float(config.timeout), 10.0)
        with urllib.request.urlopen(request, timeout=timeout) as resp:
            payload = json.loads(resp.read().decode("utf-8"))

        if not isinstance(payload, dict):
            return []
        if config.kind == "gemini" or is_ollama:
            entries = payload.get("models")
            id_key = "name"
        else:
            entries = payload.get("data")
            id_key = "id"
        if not isinstance(entries, list):
            return []

        models = set()
        for entry in entries:
            if not isinstance(entry, dict):
                continue
            model_id = entry.get(id_key)
            if not isinstance(model_id, str) or not model_id:
                continue
            if config.kind == "gemini" and model_id.startswith("models/"):
                model_id = model_id[len("models/"):]
            if model_id:
                models.add(model_id)
        return sorted(models)
    except Exception:  # noqa: BLE001 - discovery must never break the UI
        return []


def validate(config: ProviderConfig) -> list[str]:
    """Human-readable problems with *config* (empty list means usable)."""
    problems: list[str] = []
    if config.kind not in ("openai", "gemini"):
        problems.append(f"unknown provider kind: {config.kind!r}")
    if not (config.base_url or "").strip():
        problems.append("base URL is empty")
    elif not config.base_url.startswith(("http://", "https://")):
        problems.append("base URL must start with http:// or https://")
    if not (config.model or "").strip():
        problems.append("model name is empty")
    if config.needs_key and not (config.api_key or "").strip():
        problems.append("API key is missing (store it in the system keyring)")
    if config.max_tokens < 64:
        problems.append("max tokens is too small")
    return problems


# Codepoint ranges that are written without spaces and tokenise at roughly
# one token per character: CJK ideographs, kana, Hangul, CJK punctuation and
# full-width forms. ``len / 4`` under-counts them about 4x, which quietly
# overshoots the context budget for the ja/zh/ko locales FlashPilot ships.
_CJK_RANGES = (
    (0x1100, 0x11FF),    # Hangul Jamo
    (0x2E80, 0x2FDF),    # CJK radicals / Kangxi
    (0x3000, 0x303F),    # CJK symbols and punctuation
    (0x3040, 0x30FF),    # Hiragana, Katakana
    (0x3130, 0x318F),    # Hangul compatibility Jamo
    (0x3400, 0x4DBF),    # CJK extension A
    (0x4E00, 0x9FFF),    # CJK unified ideographs
    (0xAC00, 0xD7AF),    # Hangul syllables
    (0xF900, 0xFAFF),    # CJK compatibility ideographs
    (0xFE30, 0xFE4F),    # CJK compatibility forms
    (0xFF00, 0xFFEF),    # Half-width / full-width forms
    (0x20000, 0x2FA1F),  # CJK extensions B-F + compatibility supplement
)


def _is_cjk(char: str) -> bool:
    """True when *char* sits in a range that costs ~1 token per character."""
    code = ord(char)
    return any(low <= code <= high for low, high in _CJK_RANGES)


def estimate_tokens(text: str) -> int:
    """Rough token estimate: ~1 token per CJK character, ~4 latin chars each.

    Mixing both rates keeps the budget honest for translated prompts (a
    Japanese question of 200 characters is ~200 tokens, not ~50 as the latin
    ``len / 4`` rule alone would claim).
    """
    if not text:
        return 1
    sample = str(text)
    cjk = sum(1 for char in sample if _is_cjk(char))
    latin = len(sample) - cjk
    return max(1, cjk + latin // 4)


# --------------------------------------------------------------------------
# Request building
# --------------------------------------------------------------------------

def _openai_body(config: ProviderConfig, messages: list[dict]) -> dict:
    body = {
        "model": config.model,
        "messages": messages,
        "temperature": config.temperature,
        "max_tokens": config.max_tokens,
        "stream": True,
    }
    if not config.is_local:
        body["stream_options"] = {"include_usage": True}
    return body


def _gemini_body(config: ProviderConfig, messages: list[dict]) -> dict:
    system_parts: list[str] = []
    contents: list[dict] = []
    for message in messages:
        role = message.get("role")
        text = message.get("content") or ""
        if role == "system":
            system_parts.append(text)
            continue
        contents.append(
            {
                "role": "model" if role == "assistant" else "user",
                "parts": [{"text": text}],
            }
        )
    body: dict = {
        "contents": contents,
        "generationConfig": {
            "temperature": config.temperature,
            "maxOutputTokens": config.max_tokens,
        },
    }
    if system_parts:
        body["systemInstruction"] = {"parts": [{"text": "\n\n".join(system_parts)}]}
    return body


def build_request(
    config: ProviderConfig, messages: list[dict]
) -> tuple[str, dict, dict]:
    """Return ``(url, headers, body)`` for *config*; raises on bad config."""
    problems = validate(config)
    if problems:
        raise ProviderError("; ".join(problems))

    if config.kind == "gemini":
        base = config.base_url.rstrip("/")
        model = config.model.strip()
        if model.startswith("models/"):
            model = model[len("models/"):]
        url = f"{base}/models/{model}:streamGenerateContent?alt=sse"
        headers = {
            "Content-Type": "application/json",
            "x-goog-api-key": config.api_key,
        }
        return url, headers, _gemini_body(config, messages)

    url = config.base_url.rstrip("/") + "/chat/completions"
    headers = {"Content-Type": "application/json"}
    if config.api_key:
        headers["Authorization"] = f"Bearer {config.api_key}"
    # OpenRouter recommends (but does not require) these headers for
    # attribution and rate-limit tiers. Send them when the endpoint is
    # OpenRouter so models that gate on them do not reject the request.
    if "openrouter.ai" in (config.base_url or "").lower():
        headers["HTTP-Referer"] = (
            "https://github.com/Legendary-Brilliantforous/flashpilot"
        )
        headers["X-Title"] = "FlashPilot"
    return url, headers, _openai_body(config, messages)


# --------------------------------------------------------------------------
# Response parsing
# --------------------------------------------------------------------------

def _extract_text(kind: str, payload: dict) -> str:
    """Pull the incremental text out of one streamed JSON object."""
    if kind == "gemini":
        candidates = payload.get("candidates") or []
        if not candidates:
            return ""
        parts = (candidates[0].get("content") or {}).get("parts") or []
        return "".join(part.get("text") or "" for part in parts)
    choices = payload.get("choices") or []
    if not choices:
        return ""
    delta = choices[0].get("delta") or {}
    if "content" in delta:
        return delta.get("content") or ""
    message = choices[0].get("message") or {}
    return message.get("content") or ""


def _extract_usage(kind: str, payload: dict) -> dict:
    if kind == "gemini":
        usage = payload.get("usageMetadata") or {}
        return {
            "in": usage.get("promptTokenCount"),
            "out": usage.get("candidatesTokenCount"),
        }
    usage = payload.get("usage") or {}
    return {"in": usage.get("prompt_tokens"), "out": usage.get("completion_tokens")}


# --------------------------------------------------------------------------
# Calls
# --------------------------------------------------------------------------

# Retry waits are sliced into short naps so a cancelled request returns at once
# instead of blocking the worker thread (and the Stop button) for up to 10 s.
_CANCEL_POLL_SECONDS = 0.1


def _cancelled(cancel) -> bool:
    """True when the caller's *cancel* callable asks us to stop.

    A broken cancel callable must never break the request itself.
    """
    if cancel is None:
        return False
    try:
        return bool(cancel())
    except Exception:  # noqa: BLE001
        return False


def _sleep_unless_cancelled(delay: float, cancel) -> bool:
    """Wait up to *delay* seconds; return True if cancelled meanwhile.

    ``time.sleep`` cannot be interrupted, so a rate-limit back-off made the
    GUI's Stop button look dead. Sleeping in small slices lets the caller's
    flag be observed within ~100 ms without busy-waiting.
    """
    remaining = max(0.0, float(delay or 0.0))
    while remaining > 0.0:
        if _cancelled(cancel):
            return True
        slice_ = min(_CANCEL_POLL_SECONDS, remaining)
        time.sleep(slice_)
        remaining -= slice_
    return _cancelled(cancel)


def stream_chat(
    config: ProviderConfig,
    messages: list[dict],
    cancel=None,
    usage_out: dict | None = None,
):
    """Yield text chunks for *messages*.

    *cancel* is an optional zero-argument callable; returning ``True`` stops
    the stream cleanly (the GUI uses it for its Stop button). ``usage_out`` is
    filled with token counts when the provider reports them, plus
    ``truncated=True`` when the answer stopped at the output-token budget.

    A retry re-sends the whole request, so it is only allowed while nothing has
    reached the caller yet: after the first yielded chunk a second attempt
    would append the answer again and duplicate the visible text, so the error
    is surfaced instead.
    """
    url, headers, body = build_request(config, messages)
    data = json.dumps(body).encode("utf-8")
    attempt = 0
    while True:
        attempt += 1
        # Do not spend a request (or a key) on a conversation already stopped.
        if _cancelled(cancel):
            return
        request = urllib.request.Request(
            url, data=data, headers=headers, method="POST"
        )
        emitted = False
        try:
            with urllib.request.urlopen(request, timeout=config.timeout) as resp:
                for chunk in _iter_response(
                    config.kind, resp, cancel, usage_out
                ):
                    emitted = True
                    yield chunk
            return
        except urllib.error.HTTPError as exc:
            status = exc.code
            snippet = ""
            try:
                snippet = exc.read().decode("utf-8", "replace")[:2000]
            except Exception:  # noqa: BLE001
                pass
            retry_after = exc.headers.get("Retry-After") if exc.headers else None
            if (
                status in (429, 500, 502, 503, 504)
                and attempt == 1
                and not emitted
            ):
                delay = config.retry_delay
                try:
                    delay = min(float(retry_after), 10.0)
                except (TypeError, ValueError):
                    pass
                if _sleep_unless_cancelled(max(0.0, delay), cancel):
                    return
                continue
            hint = ""
            if status in (401, 403):
                hint = " — the API key was rejected; check it in Settings → AI"
            elif status == 404:
                hint = " — the model name or base URL is wrong"
            elif status == 429:
                hint = " — rate limited or out of quota"
            raise ProviderError(
                f"{status} from {config.preset_id}{hint}: "
                f"{_clean_detail(_error_detail(snippet))}",
                status=status,
            ) from None
        except urllib.error.URLError as exc:
            raise ProviderError(
                f"cannot reach {config.base_url}: {guard.redact(str(exc.reason))}"
            ) from None
        except TimeoutError:
            raise ProviderError(
                f"the request timed out after {config.timeout:g}s"
            ) from None


# Finish reasons meaning "the model had more to say but ran out of output
# budget". Without this the answer looks complete while stopping mid-sentence.
_TRUNCATION_REASONS = {
    "openai": {"length", "max_tokens"},
    "gemini": {"max_tokens", "length", "max_output_tokens"},
}


def _is_truncated(kind: str, payload: dict) -> bool:
    """True when the provider says the reply was cut off by ``max_tokens``."""
    reasons = _TRUNCATION_REASONS.get(kind, _TRUNCATION_REASONS["openai"])
    if kind == "gemini":
        candidates = payload.get("candidates") or []
        if not candidates:
            return False
        reason = candidates[0].get("finishReason") or ""
    else:
        choices = payload.get("choices") or []
        if not choices:
            return False
        reason = choices[0].get("finish_reason") or ""
    return str(reason).strip().lower() in reasons


def _iter_payloads(line: str):
    """Yield decoded JSON objects (and ``[DONE]``) from one SSE line.

    ``raw_decode`` gives each object's exact end, so another ``data:`` field
    after it can be parsed without splitting on JSON string contents.
    """
    if not line.startswith("data:"):
        if line == "[DONE]":
            yield line
            return
        if not line.startswith("{"):
            return
        try:
            payload = json.loads(line)
        except ValueError:
            return
        if isinstance(payload, dict):
            yield payload
        return

    remaining = line[5:].strip()
    decoder = json.JSONDecoder()
    while remaining:
        if remaining == "[DONE]":
            yield remaining
            return
        if remaining.startswith("data:"):
            remaining = remaining[5:].strip()
            continue
        if not remaining.startswith("{"):
            return
        try:
            payload, end = decoder.raw_decode(remaining)
        except ValueError:
            return
        if isinstance(payload, dict):
            yield payload
        remaining = remaining[end:].strip()
        if remaining.startswith("data:"):
            remaining = remaining[5:].strip()
        elif remaining:
            return


def _iter_response(kind: str, resp, cancel, usage_out: dict | None):
    for raw in resp:
        if cancel is not None and cancel():
            return
        line = raw.decode("utf-8", "replace").strip()
        if not line or line.startswith((":", "event:")):
            continue
        for payload in _iter_payloads(line):
            if payload == "[DONE]":
                return
            text = _extract_text(kind, payload)
            if text:
                yield text
            if usage_out is not None:
                usage = _extract_usage(kind, payload)
                if usage.get("in"):
                    usage_out["in"] = usage["in"]
                if usage.get("out"):
                    usage_out["out"] = usage["out"]
                if _is_truncated(kind, payload):
                    usage_out["truncated"] = True


# Error bodies are attacker-influenced (HTML pages, request echoes) and may
# contain keys, emails or identifiers; a toast cannot wrap or scroll, so every
# detail is redacted and capped once, here, for all callers.
_MAX_ERROR_DETAIL = 400


def _clean_detail(text: str) -> str:
    """Redact and cap provider error text before it reaches a message."""
    detail = guard.redact(str(text or "")).strip()
    if len(detail) > _MAX_ERROR_DETAIL:
        detail = detail[:_MAX_ERROR_DETAIL].rstrip() + "…"
    return detail or "(no detail)"


def _error_detail(body: str) -> str:
    """Pull a human-readable message out of an OpenAI-style error body."""
    try:
        payload = json.loads(body)
    except (json.JSONDecodeError, TypeError):
        return _clean_detail(body)
    if isinstance(payload, dict):
        err = payload.get("error")
        if isinstance(err, dict):
            msg = err.get("message")
            if msg:
                return _clean_detail(str(msg))
        elif isinstance(err, str) and err:
            return _clean_detail(err)
        for key in ("message", "detail"):
            if payload.get(key):
                return _clean_detail(str(payload[key]))
    return _clean_detail(body)


def _safe_filename(name: str) -> str:
    """Sanitise a multipart ``filename=`` value.

    The header is a single line: a double quote would end the quoted string and
    a CR/LF would start a new header line, letting a hostile file name inject
    extra multipart parts. Both are dropped (as are all control characters) so
    the part always stays well-formed while keeping a recognisable label.
    """
    kept = [
        char
        for char in str(name or "")
        if char != '"' and ord(char) >= 32 and ord(char) != 127
    ]
    return "".join(kept).strip() or "audio"


def transcribe(
    config: ProviderConfig,
    audio_path: str,
    language: str = "",
) -> str:
    """Transcribe an audio file using the OpenAI-compatible Whisper endpoint.

    Sends the file as multipart/form-data to ``/audio/transcriptions``.
    Returns the transcribed text, or raises ``ProviderError`` on failure.
    """
    import mimetypes
    import os

    url = config.base_url.rstrip("/") + "/audio/transcriptions"
    boundary = "----FlashPilotBoundary" + str(int(time.time() * 1000))
    CRLF = b"\r\n"

    mime = mimetypes.guess_type(audio_path)[0] or "audio/wav"
    filename = _safe_filename(os.path.basename(audio_path))
    with open(audio_path, "rb") as f:
        file_data = f.read()

    parts = []
    # File part
    parts.append(
        ("--" + boundary + "\r\n").encode("ascii")
        + ('Content-Disposition: form-data; name="file"; filename="%s"\r\n' % filename).encode("utf-8")
        + ("Content-Type: %s\r\n\r\n" % mime).encode("ascii")
        + file_data
        + CRLF
    )
    # Model part
    parts.append(
        ("--" + boundary + "\r\n").encode("ascii")
        + b'Content-Disposition: form-data; name="model"\r\n\r\n'
        + b"whisper-1\r\n"
    )
    if language:
        parts.append(
            ("--" + boundary + "\r\n").encode("ascii")
            + b'Content-Disposition: form-data; name="language"\r\n\r\n'
            + language.encode("utf-8")
            + CRLF
        )
    parts.append(("--" + boundary + "--\r\n").encode("ascii"))
    body = b"".join(parts)

    headers = {"Content-Type": "multipart/form-data; boundary=" + boundary}
    if config.api_key:
        headers["Authorization"] = "Bearer " + config.api_key

    request = urllib.request.Request(url, data=body, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=config.timeout) as resp:
            raw = resp.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as exc:
        snippet = ""
        try:
            snippet = exc.read().decode("utf-8", "replace")[:2000]
        except Exception:  # noqa: BLE001
            pass
        raise ProviderError(
            "%d from transcription: %s" % (exc.code, _error_detail(snippet)),
            status=exc.code,
        ) from None
    except urllib.error.URLError as exc:
        raise ProviderError(
            "network error: %s" % _clean_detail(str(exc.reason))
        ) from None

    try:
        payload = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise ProviderError(
            "malformed transcription response: %s" % _clean_detail(str(exc))
        ) from None
    text = payload.get("text", "")
    if not text:
        raise ProviderError("empty transcription result")
    return text.strip()


def complete(
    config: ProviderConfig,
    messages: list[dict],
    cancel=None,
    usage_out: dict | None = None,
) -> str:
    """Blocking convenience wrapper returning the whole reply."""
    return "".join(stream_chat(config, messages, cancel=cancel, usage_out=usage_out))
