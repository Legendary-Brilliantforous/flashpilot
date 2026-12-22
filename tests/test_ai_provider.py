"""Provider wire format + streaming tests (OpenAI-compatible and Gemini).

A local ``http.server`` stands in for the provider so the real request body,
headers and SSE parsing are exercised — no network, no mocks of urllib.
"""

from __future__ import annotations

import email.message
import io
import json
import threading
import time
import urllib.error
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from python.core.ai import provider
from python.core.ai.provider import ProviderConfig, ProviderError


class _State:
    def __init__(self):
        self.requests: list[dict] = []
        self.status = 200
        self.chunks: list[bytes] = []
        self.content_type = "text/event-stream"
        self.transcript = "hello from whisper"
        self.error_message = "nope"
        self.get_status = 200
        self.get_body = b"{}"


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):  # noqa: N802 - BaseHTTPRequestHandler API
        state: _State = self.server.state  # type: ignore[attr-defined]
        state.requests.append(
            {
                "path": self.path,
                "headers": {k.lower(): v for k, v in self.headers.items()},
                "content_type": "",
                "raw": b"",
                "body": {},
            }
        )
        body = state.get_body
        self.send_response(state.get_status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):  # noqa: N802 - BaseHTTPRequestHandler API
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length)
        state: _State = self.server.state  # type: ignore[attr-defined]
        ctype = (self.headers.get("Content-Type") or "").lower()
        state.requests.append(
            {
                "path": self.path,
                "headers": {k.lower(): v for k, v in self.headers.items()},
                "content_type": ctype,
                "raw": raw,
                "body": json.loads(raw or b"{}") if "json" in ctype else {},
            }
        )
        if state.status != 200:
            body = json.dumps({"error": {"message": state.error_message}}).encode()
            self.send_response(state.status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if self.path.endswith("/audio/transcriptions"):
            body = json.dumps({"text": state.transcript}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(200)
        self.send_header("Content-Type", state.content_type)
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        try:
            for chunk in state.chunks:
                self.wfile.write(f"{len(chunk):X}\r\n".encode() + chunk + b"\r\n")
            self.wfile.write(b"0\r\n\r\n")
        except (BrokenPipeError, ConnectionResetError):
            # The cancel test closes the stream early; that is the point.
            pass

    def log_message(self, *args):  # silence the test server
        return


@pytest.fixture()
def server():
    httpd = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    httpd.state = _State()  # type: ignore[attr-defined]
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    try:
        yield httpd
    finally:
        httpd.shutdown()
        httpd.server_close()


def _openai_cfg(server, **kwargs) -> ProviderConfig:
    port = server.server_address[1]
    cfg = ProviderConfig(
        preset_id="openai",
        kind="openai",
        base_url=f"http://127.0.0.1:{port}/v1",
        model="test-model",
        api_key="sk-test-key",
        retry_delay=0.0,
        **kwargs,
    )
    return cfg


def _sse(*payloads) -> list[bytes]:
    return [
        f"data: {json.dumps(p)}\n\n".encode() for p in payloads
    ] + [b"data: [DONE]\n\n"]


# --------------------------------------------------------------------------
# Presets + validation
# --------------------------------------------------------------------------

def test_presets_cover_every_shipped_endpoint():
    ids = set(provider.PRESETS)
    assert {"openai", "openrouter", "groq", "gemini", "local", "custom"} <= ids
    assert provider.PRESETS["local"].needs_key is False
    assert provider.PRESETS["gemini"].kind == "gemini"


def test_validate_reports_missing_key_and_url():
    cfg = ProviderConfig(
        preset_id="openai", kind="openai", base_url="", model=""
    )
    problems = provider.validate(cfg)
    assert any("base URL" in p for p in problems)
    assert any("model" in p for p in problems)
    assert any("API key" in p for p in problems)


def test_local_preset_needs_no_key():
    cfg = ProviderConfig.from_preset("local")
    assert provider.validate(cfg) == []
    assert cfg.is_local is True


# --------------------------------------------------------------------------
# Request building
# --------------------------------------------------------------------------

def test_openai_request_shape():
    cfg = ProviderConfig(
        preset_id="openai",
        kind="openai",
        base_url="https://api.example.test/v1",
        model="test-model",
        api_key="sk-test-key",
    )
    url, headers, body = provider.build_request(
        cfg, [{"role": "user", "content": "hi"}]
    )
    assert url.endswith("/v1/chat/completions")
    assert headers["Authorization"] == "Bearer sk-test-key"
    assert body["model"] == "test-model"
    assert body["stream"] is True
    assert body["messages"][0]["content"] == "hi"
    assert body["stream_options"] == {"include_usage": True}


def test_openrouter_request_adds_attribution_headers():
    cfg = ProviderConfig(
        preset_id="openrouter",
        kind="openai",
        base_url="https://openrouter.ai/api/v1",
        model="openai/gpt-4o-mini",
        api_key="sk-or-test",
    )
    _url, headers, _body = provider.build_request(
        cfg, [{"role": "user", "content": "hi"}]
    )
    assert headers["Authorization"] == "Bearer sk-or-test"
    assert headers.get("HTTP-Referer") == (
        "https://github.com/Legendary-Brilliantforous/flashpilot"
    )
    assert headers.get("X-Title") == "FlashPilot"


def test_local_request_omits_usage_option_and_auth(server):
    cfg = ProviderConfig.from_preset("local")
    cfg.base_url = f"http://127.0.0.1:{server.server_address[1]}/v1"
    _url, headers, body = provider.build_request(
        cfg, [{"role": "user", "content": "hi"}]
    )
    assert "Authorization" not in headers
    assert "stream_options" not in body


def test_gemini_request_shape(server):
    cfg = ProviderConfig(
        preset_id="gemini",
        kind="gemini",
        base_url="https://example.test/v1beta",
        model="models/gemini-test",
        api_key="gm-key",
    )
    url, headers, body = provider.build_request(
        cfg,
        [
            {"role": "system", "content": "be brief"},
            {"role": "user", "content": "why"},
            {"role": "assistant", "content": "because"},
        ],
    )
    assert url == (
        "https://example.test/v1beta/models/gemini-test:"
        "streamGenerateContent?alt=sse"
    )
    assert headers["x-goog-api-key"] == "gm-key"
    assert body["systemInstruction"]["parts"][0]["text"] == "be brief"
    assert [c["role"] for c in body["contents"]] == ["user", "model"]


# --------------------------------------------------------------------------
# Model discovery
# --------------------------------------------------------------------------

def test_list_models_returns_sorted_openai_ids(server):
    server.state.get_body = json.dumps(
        {"data": [{"id": "zeta"}, {"id": "alpha"}, {"id": "zeta"}]}
    ).encode()

    assert provider.list_models(_openai_cfg(server)) == ["alpha", "zeta"]
    assert server.state.requests[-1]["path"] == "/v1/models"


def test_list_models_returns_empty_for_http_error(server):
    server.state.get_status = 500
    server.state.get_body = b'{"error": "unavailable"}'
    assert provider.list_models(_openai_cfg(server)) == []


def test_list_models_returns_empty_for_malformed_bodies(server):
    for body in (
        b"not json",
        b'{"data": {"id": "not-a-list"}}',
        b'{"data": [{"id": 42}]}',
    ):
        server.state.get_body = body
        assert provider.list_models(_openai_cfg(server)) == []


def test_list_models_returns_empty_for_unreachable_host():
    cfg = ProviderConfig(
        preset_id="custom",
        kind="openai",
        base_url="http://127.0.0.1:1/v1",
        model="m",
        api_key="k",
        timeout=0.1,
    )
    assert provider.list_models(cfg) == []


def test_list_models_sends_key_only_when_config_needs_one(server):
    server.state.get_body = b'{"data": []}'
    assert provider.list_models(_openai_cfg(server)) == []
    hosted = server.state.requests[-1]
    assert hosted["headers"]["authorization"] == "Bearer sk-test-key"

    local = ProviderConfig.from_preset("local")
    local.base_url = f"http://127.0.0.1:{server.server_address[1]}/v1"
    local.api_key = "must-not-be-sent"
    server.state.get_body = b'{"models": [{"name": "llama3.2"}]}'
    assert provider.list_models(local) == ["llama3.2"]
    local_request = server.state.requests[-1]
    assert local_request["path"] == "/api/tags"
    assert "authorization" not in local_request["headers"]
    assert "x-goog-api-key" not in local_request["headers"]


def test_list_models_uses_gemini_key_and_strips_model_prefix(server):
    server.state.get_body = json.dumps(
        {"models": [{"name": "models/gemini-b"}, {"name": "models/gemini-a"}]}
    ).encode()
    cfg = ProviderConfig(
        preset_id="gemini",
        kind="gemini",
        base_url=f"http://127.0.0.1:{server.server_address[1]}/v1beta",
        model="gemini-a",
        api_key="gm-key",
    )

    assert provider.list_models(cfg) == ["gemini-a", "gemini-b"]
    request = server.state.requests[-1]
    assert request["path"] == "/v1beta/models"
    assert request["headers"]["x-goog-api-key"] == "gm-key"
    assert "authorization" not in request["headers"]


# --------------------------------------------------------------------------
# Streaming
# --------------------------------------------------------------------------

def test_openai_stream_collects_text_and_usage(server):
    server.state.chunks = _sse(
        {"choices": [{"delta": {"content": "Hello"}}]},
        {"choices": [{"delta": {"content": " world"}}]},
        {"choices": [], "usage": {"prompt_tokens": 12, "completion_tokens": 3}},
    )
    usage: dict = {}
    text = provider.complete(
        _openai_cfg(server),
        [{"role": "user", "content": "say hi"}],
        usage_out=usage,
    )
    assert text == "Hello world"
    assert usage == {"in": 12, "out": 3}
    assert server.state.requests[0]["body"]["stream"] is True


def test_stream_skips_events_and_collects_multiple_data_fields(server):
    first = json.dumps({"choices": [{"delta": {"content": "Hello"}}]})
    second = json.dumps({"choices": [{"delta": {"content": " world"}}]})
    ignored = json.dumps({"choices": [{"delta": {"content": " ignored"}}]})
    server.state.chunks = [
        b"event: message\n",
        f"data: {first} data: {second}\n\n".encode(),
        b"event: done\n",
        b"data: [DONE]\n\n",
        f"data: {ignored}\n\n".encode(),
    ]

    assert provider.complete(
        _openai_cfg(server), [{"role": "user", "content": "say hi"}]
    ) == "Hello world"


def test_gemini_stream_collects_text(server):
    server.state.chunks = _sse(
        {"candidates": [{"content": {"parts": [{"text": "BROM"}]}}]},
        {"candidates": [{"content": {"parts": [{"text": " mode"}]}}]},
    )
    cfg = ProviderConfig(
        preset_id="gemini",
        kind="gemini",
        base_url=f"http://127.0.0.1:{server.server_address[1]}/v1beta",
        model="gemini-test",
        api_key="gm-key",
    )
    assert provider.complete(cfg, [{"role": "user", "content": "x"}]) == "BROM mode"


def test_non_streaming_json_reply_is_accepted(server):
    server.state.content_type = "application/json"
    server.state.chunks = [
        json.dumps(
            {"choices": [{"message": {"content": "plain reply"}}]}
        ).encode()
    ]
    assert (
        provider.complete(_openai_cfg(server), [{"role": "user", "content": "x"}])
        == "plain reply"
    )


def test_cancel_stops_the_stream(server):
    server.state.chunks = _sse(
        {"choices": [{"delta": {"content": "one"}}]},
        {"choices": [{"delta": {"content": "two"}}]},
    )
    seen = []

    def cancel():
        return len(seen) >= 1

    for piece in provider.stream_chat(
        _openai_cfg(server), [{"role": "user", "content": "x"}], cancel=cancel
    ):
        seen.append(piece)
    assert seen == ["one"]


def test_401_raises_with_key_hint_and_redacts(server):
    server.state.status = 401
    with pytest.raises(ProviderError) as exc:
        provider.complete(_openai_cfg(server), [{"role": "user", "content": "x"}])
    assert exc.value.status == 401
    assert "API key" in str(exc.value)


def test_429_is_retried_once(server):
    calls = {"n": 0}

    class _Flaky(_Handler):
        def do_POST(self):  # noqa: N802
            calls["n"] += 1
            if calls["n"] == 1:
                self.send_response(429)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            super().do_POST()

    httpd = ThreadingHTTPServer(("127.0.0.1", 0), _Flaky)
    httpd.state = _State()
    httpd.state.chunks = _sse({"choices": [{"delta": {"content": "ok"}}]})
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    try:
        cfg = ProviderConfig(
            preset_id="openai",
            kind="openai",
            base_url=f"http://127.0.0.1:{httpd.server_address[1]}/v1",
            model="m",
            api_key="k",
            retry_delay=0.0,
        )
        assert provider.complete(cfg, [{"role": "user", "content": "x"}]) == "ok"
        assert calls["n"] == 2
    finally:
        httpd.shutdown()
        httpd.server_close()


def test_unreachable_endpoint_raises_provider_error():
    cfg = ProviderConfig(
        preset_id="custom",
        kind="openai",
        base_url="http://127.0.0.1:1/v1",
        model="m",
        api_key="k",
        timeout=1.0,
    )
    with pytest.raises(ProviderError) as exc:
        provider.complete(cfg, [{"role": "user", "content": "x"}])
    assert "cannot reach" in str(exc.value)


# --------------------------------------------------------------------------
# Retries, cancellation, truncation and error hygiene
# --------------------------------------------------------------------------

def _http_error(status: int, body: bytes) -> urllib.error.HTTPError:
    return urllib.error.HTTPError(
        "http://127.0.0.1/v1/chat/completions",
        status,
        "provider error",
        email.message.Message(),
        io.BytesIO(body),
    )


class _ResponseThenError:
    """A streamed response that delivers one chunk and then fails mid-stream."""

    def __init__(self, chunk: bytes, error: Exception):
        self._chunk = chunk
        self._error = error

    def __enter__(self):
        return self

    def __exit__(self, *exc_info):
        return False

    def __iter__(self):
        yield self._chunk
        raise self._error


def test_retry_never_repeats_text_already_streamed(monkeypatch):
    # A retry re-sends the whole answer; once a chunk reached the caller the
    # second copy would be appended as a duplicate. No retry after text.
    calls = {"n": 0}

    def stub_urlopen(request, timeout=None):
        calls["n"] += 1
        return _ResponseThenError(
            b'data: {"choices": [{"delta": {"content": "half"}}]}\n\n',
            _http_error(429, b'{"error": {"message": "slow down"}}'),
        )

    monkeypatch.setattr(provider.urllib.request, "urlopen", stub_urlopen)
    cfg = ProviderConfig(
        preset_id="openai",
        kind="openai",
        base_url="http://127.0.0.1:9/v1",
        model="m",
        api_key="k",
        retry_delay=0.0,
    )

    seen = []
    with pytest.raises(ProviderError) as info:
        for piece in provider.stream_chat(
            cfg, [{"role": "user", "content": "x"}]
        ):
            seen.append(piece)

    assert seen == ["half"]
    assert calls["n"] == 1
    assert "429" in str(info.value)


def test_backoff_wait_is_cancellable(server):
    # Stop must work during a rate-limit back-off, not only between chunks.
    server.state.status = 429
    checks = {"n": 0}

    def cancel():
        # False for the pre-request check, True once we are waiting to retry.
        checks["n"] += 1
        return checks["n"] > 1

    cfg = _openai_cfg(server)
    cfg.retry_delay = 5.0

    started = time.monotonic()
    pieces = list(
        provider.stream_chat(
            cfg, [{"role": "user", "content": "x"}], cancel=cancel
        )
    )
    elapsed = time.monotonic() - started

    assert pieces == []
    assert elapsed < 1.0, f"back-off blocked for {elapsed:.2f}s"
    assert len(server.state.requests) == 1


def test_cancel_before_the_request_opens_nothing(server):
    cfg = _openai_cfg(server)
    assert list(
        provider.stream_chat(
            cfg, [{"role": "user", "content": "x"}], cancel=lambda: True
        )
    ) == []
    assert server.state.requests == []


def test_openai_length_finish_marks_usage_truncated(server):
    server.state.chunks = _sse(
        {"choices": [{"delta": {"content": "partial"}}]},
        {"choices": [{"delta": {}, "finish_reason": "length"}]},
    )
    usage: dict = {}
    text = provider.complete(
        _openai_cfg(server), [{"role": "user", "content": "x"}], usage_out=usage
    )
    assert text == "partial"
    assert usage["truncated"] is True


def test_gemini_max_tokens_finish_marks_usage_truncated(server):
    server.state.chunks = _sse(
        {"candidates": [{"content": {"parts": [{"text": "partial"}]}}]},
        {
            "candidates": [
                {"content": {"parts": [{"text": ""}]},
                 "finishReason": "MAX_TOKENS"}
            ]
        },
    )
    cfg = ProviderConfig(
        preset_id="gemini",
        kind="gemini",
        base_url=f"http://127.0.0.1:{server.server_address[1]}/v1beta",
        model="gemini-test",
        api_key="gm-key",
    )
    usage: dict = {}
    assert provider.complete(
        cfg, [{"role": "user", "content": "x"}], usage_out=usage
    ) == "partial"
    assert usage["truncated"] is True


def test_normal_finish_does_not_set_truncated(server):
    server.state.chunks = _sse(
        {"choices": [{"delta": {"content": "done"}, "finish_reason": "stop"}]},
    )
    usage: dict = {}
    provider.complete(
        _openai_cfg(server), [{"role": "user", "content": "x"}], usage_out=usage
    )
    assert "truncated" not in usage


def test_http_error_detail_is_redacted_and_capped(server):
    server.state.status = 401
    server.state.error_message = "Bearer sk-secret-key-1234567890 " + "A" * 5000

    with pytest.raises(ProviderError) as info:
        provider.complete(_openai_cfg(server), [{"role": "user", "content": "x"}])

    message = str(info.value)
    assert "sk-secret-key-1234567890" not in message
    assert "API key" in message
    assert len(message) < 600


def test_error_detail_caps_giant_html_pages():
    detail = provider._error_detail("<html>" + "x" * 5000 + "</html>")
    assert len(detail) <= 401
    assert detail.endswith("…")


# --------------------------------------------------------------------------
# Token estimate (CJK locales ship with the app)
# --------------------------------------------------------------------------

def test_estimate_tokens_gives_cjk_characters_their_own_token():
    chinese = "下载模式失败" * 10  # 60 characters, no spaces
    japanese = "ダウンロードモードに入れません" * 3
    korean = "다운로드 모드에 들어갈 수 없습니다" * 3

    for text in (chinese, japanese, korean):
        # ~1 token per character, not the latin len/4 rule.
        assert provider.estimate_tokens(text) >= len(text) * 0.7

    # Equal-length latin text keeps the cheap 4-characters-per-token rate.
    latin = "x" * len(chinese)
    assert provider.estimate_tokens(latin) == len(latin) // 4
    assert provider.estimate_tokens(chinese) > provider.estimate_tokens(latin) * 3


def test_estimate_tokens_keeps_empty_and_short_inputs_at_one():
    assert provider.estimate_tokens("") == 1
    assert provider.estimate_tokens("hi") == 1


# --------------------------------------------------------------------------
# Audio transcription (Whisper-compatible endpoint)
# --------------------------------------------------------------------------

def _write_wav(path):
    import wave

    with wave.open(str(path), "wb") as handle:
        handle.setnchannels(1)
        handle.setsampwidth(2)
        handle.setframerate(16000)
        handle.writeframes(b"\x00\x00" * 1600)


def test_transcribe_posts_multipart_and_returns_text(server, tmp_path):
    audio = tmp_path / "clip.wav"
    _write_wav(audio)
    cfg = _openai_cfg(server)

    text = provider.transcribe(cfg, str(audio))

    assert text == "hello from whisper"
    req = server.state.requests[-1]
    assert req["path"] == "/v1/audio/transcriptions"
    assert req["content_type"].startswith("multipart/form-data; boundary=")
    assert req["headers"]["authorization"] == "Bearer sk-test-key"
    body = req["raw"]
    assert b'name="model"' in body and b"whisper-1" in body
    assert b'name="file"; filename="clip.wav"' in body
    assert b"Content-Type: audio/x-wav" in body or b"Content-Type: audio/wav" in body


def test_transcribe_sends_language_when_given(server, tmp_path):
    audio = tmp_path / "clip.wav"
    _write_wav(audio)
    cfg = _openai_cfg(server)

    provider.transcribe(cfg, str(audio), language="fr")

    body = server.state.requests[-1]["raw"]
    assert b'name="language"' in body and b"\r\nfr\r\n" in body


def test_transcribe_surfaces_provider_message(server, tmp_path):
    audio = tmp_path / "clip.wav"
    _write_wav(audio)
    server.state.status = 402
    cfg = _openai_cfg(server)

    with pytest.raises(ProviderError) as info:
        provider.transcribe(cfg, str(audio))

    assert info.value.status == 402
    assert "nope" in str(info.value)


def test_error_detail_extracts_openai_message():
    body = '{"error": {"message": "needs audio balance", "code": 402}}'
    assert provider._error_detail(body) == "needs audio balance"
    assert provider._error_detail("not json") == "not json"


def test_transcribe_escapes_multipart_filename(server, tmp_path):
    # A quote or CRLF in the name would break out of the Content-Disposition
    # part and inject extra multipart fields.
    audio = tmp_path / 'flash"audio\r\n.wav'
    _write_wav(audio)

    provider.transcribe(_openai_cfg(server), str(audio))

    body = server.state.requests[-1]["raw"]
    assert b'filename="flashaudio.wav"' in body
    assert b'flash"audio' not in body
    assert b"\r\n\r\n\r\n" not in body
    assert body.count(b"Content-Disposition") == 2


def test_transcribe_redacts_provider_error_text(server, tmp_path):
    audio = tmp_path / "clip.wav"
    _write_wav(audio)
    server.state.status = 402
    server.state.error_message = (
        "contact dev@example.com - Bearer sk-live-abcdef123456"
    )

    with pytest.raises(ProviderError) as info:
        provider.transcribe(_openai_cfg(server), str(audio))

    message = str(info.value)
    assert info.value.status == 402
    assert "dev@example.com" not in message
    assert "sk-live-abcdef123456" not in message
