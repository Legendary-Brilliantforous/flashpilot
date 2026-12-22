# AI Advisor (beta)

FlashPilot ships a read-only AI assistant for explaining flashing and
lock-removal failures and teaching the concepts behind them. It is a **beta**
feature: cloud answers come from an external model and must be verified before
you act.

## Advisor vs Assistant

The Advisor panel contains two cooperating layers that share one transcript:

- **Advisor** — the read-only provider chat (OpenAI, OpenRouter, Groq, Gemini,
  a custom OpenAI-compatible endpoint, or the local Ollama/llama.cpp preset).
  It streams answers using the selected device, console tail, failure catalogue,
  retrieved notes and the live flow list. It needs a configured provider (and a
  keyring key unless using the local preset).
- **Assistant** — the offline, text-retrieval helper behind **Ask Assistant**
  and the automatic fallback when no provider is configured. It makes no
  network requests: it retrieves from FlashPilot's `operations/` notes and flow
  registry, and deterministically handles greetings, device-status checks,
  troubleshooting, mode-aware flash guidance, and language/quit commands.
  Because it is not a language model, it can report honestly that no matching
  FlashPilot knowledge exists.

Both layers are read-only with respect to devices: neither runs flows, flashes
partitions, changes locks or writes to a device. The only side effects either
layer can perform are interface housekeeping commands explicitly requested by
the user (switch the selected language, quit the application when idle).

## What it can do

- Explain a failure using the selected device, the current session's console
  tail, FlashPilot's failure-cause catalogue and matching operation notes.
- Discuss methods grounded in the live flow registry, and explain concepts,
  workflows, comparisons and best practices.
- Run as the dedicated **Advisor** page or as a draggable floating panel
  (`Ctrl+Shift+A`). Both surfaces share the same transcript and provider
  configuration.
- Suggest relevant flows. A suggestion only opens the appropriate FlashPilot
  page; it does not start the flow.
- Keep named chats, which can be created, renamed, deleted and exported as
  Markdown from the Advisor page.

## Read-only guarantee

The Advisor never runs a flow, flashes a partition, changes a lock or writes to
a device. You press every operation button yourself. Its prompts tell the model
to stay within Android flashing/repair, not to invent FlashPilot commands, and
to refuse IMEI-alteration and Knox-bypass instructions. These instructions are
not a substitute for checking an answer.

## Answer language and chat commands

Answers follow the interface language selected by the user in
**Settings → Language & region** (or changed with a chat command below). The
Advisor system prompt names that selected language explicitly and tells the
model not to auto-detect language from the question, logs, history or retrieved
notes. The local Assistant's canned replies, guidance, diagnostics and framing
use the selected language's UI catalog.

The highlighted supported languages are the 11 interface languages in
`i18n/manifest.json`: English, Français, Español, Deutsch, 简体中文, Русский,
Português, 日本語, العربية, हिन्दी and Türkçe.

Both the Advisor and the Assistant recognise these deterministic commands
locally — they are never sent to a provider and never touch a device:

- **Change language:** `change language to Arabic`, `switch to French`,
  `answer in Türkçe`, `set the app language to Chinese`, `language: Español`, or
  a bare `use Portuguese`. The command changes the selected interface language
  immediately (persisted like the Settings picker; deferred until a running
  device operation finishes), answers in the new language, and subsequent
  answers use it. Common native names, exonyms and codes are accepted. A clear
  command naming an unsupported language gets an honest reply listing the
  supported languages; `which languages do you support?` also lists them.
- **Quit the application:** `quit`, `quit the app`, `exit flashpilot`,
  `close the application` (and equivalent clear phrases in the supported
  languages). If a device operation is still running, the request is refused
  so the app cannot close mid-flash; finish or stop the operation first.

## Providers and keys

Settings → AI offers OpenAI, OpenRouter, Groq, Google Gemini (native API), a
custom OpenAI-compatible endpoint, and a local preset for Ollama / llama.cpp.
OpenAI-compatible providers use streaming chat completions; Gemini uses its
native streaming API.

Cloud keys are stored per provider in the **system keyring only** (Secret
Service / gnome-keyring or KWallet), never in `config.json`, the console or the
audit log. There is no plaintext-file fallback. A usable keyring backend is
therefore required for providers that need a key. The local chat preset needs
no key; voice transcription has an exception described below.

## Settings → AI

- **Provider, Base URL and Model** select the endpoint and exact model ID. The
  model field is editable.
- **Discover models** queries the configured endpoint and fills the model
  drop-down. It supports OpenAI-compatible `/models`, Ollama `/api/tags` and
  Gemini model listing. This request contains no device context; if discovery
  fails, FlashPilot reports that no models were found.
- **Reply length** sets the output-token limit (256–8192, default 1200).
- **Request timeout** sets the network timeout in seconds (5–3600, default
  60). Model-discovery requests use at most 10 seconds.
- **Temperature** controls variation in cloud answers (0.0–2.0, default 0.2).
- **Transcription language** is Automatic by default, or can be fixed to
  English, German, French, Spanish, Italian, Portuguese or Russian.
- **API key** saves or removes the selected provider's keyring entry.
- **Selected device**, **Console tail** and **Operation notes** are the same
  context switches exposed on the Advisor page as **Device**, **Console** and
  **Notes**. All default to on. **Console lines to include** defaults to 120
  and can be set from 20 to 500.
- **Test connection** sends one short request without device context.
- **Stored transcript** shows the active chat's message count and provides
  **Delete chat history**.

## Voice input

Click the microphone, speak, then click the stop icon; `Ctrl+Shift+M` is the
same start/stop control. FlashPilot records mono 16 kHz WAV audio from the
default microphone to a temporary local file.

On stop, the Rust bridge uploads that file to the configured base URL's
OpenAI-compatible `/audio/transcriptions` endpoint, with the configured model,
timeout and transcription language. There is no separate transcription-model
setting. The endpoint must support audio transcription, and hosted providers
may charge for it. Audio therefore leaves the machine when a hosted provider
is used. The temporary WAV is deleted after the transcription attempt, whether
it succeeds or fails.

Transcribed text is placed in the main Advisor input. If that input was empty
and no request is running, the question is sent immediately; otherwise the
text is appended for review and manual submission.

The local **chat preset** needs no key, but the current Rust transcription
path requires a non-empty API key even when its base URL points to a local
server. Voice input is not an offline transcription mode.

## Conversation behaviour

- Cloud answers stream into the transcript as chunks arrive. A transient HTTP
  429, 500, 502, 503 or 504 is retried once automatically only if no answer
  text has arrived yet.
- **Retry** discards the latest answer and submits its question again without
  leaving a duplicate user turn. It is unavailable while a request is running.
- **Copy** copies the newest assistant message to the desktop clipboard. Retry
  and Copy are available on both the Advisor page and the floating panel.
- **Diagnose last failure** immediately submits a prepared diagnostic prompt.
  It uses the selected device and console tail only when their context toggles
  are enabled.
- **Device**, **Console** and **Notes** control the device state, current
  console tail and retrieved notes included in subsequent cloud requests. They
  share their state with the switches in Settings → AI.
- **Attach** adds up to 8000 characters from a text file to the question. The
  attachment's contents are redacted before they are placed in the input.
- If the provider reports that the answer reached its output-token limit,
  FlashPilot keeps the partial answer and adds **“Answer was cut off by the
  token limit.”** Increase Reply length before retrying if needed.
- The input budget is approximately 6000 estimated tokens. When it is exceeded,
  retrieved notes are dropped first, the console is shortened, older history is
  removed, and finally the console can be omitted. The question and device
  state are retained. FlashPilot adds a **Context trimmed** message telling you
  what was left out.

## Offline knowledge-base assistant

**Ask Assistant** on the Advisor page answers without a provider, API key or
network request. It retrieves from the local flow registry, `operations/` and
the failure-cause catalogue, respects the Device and Console toggles, and cites
the sources it used. It is text retrieval, not a local language model, so it can
report that no matching FlashPilot knowledge exists. Project and marketing
documentation (`docs/`), translated copies under `operations/<lang>/`, and
weakly related tail chunks are excluded from retrieval so they cannot outrank
the actual operation notes.

The Advisor also uses this assistant for greetings, farewells, capability
questions, off-topic turns, and for device-status, diagnose, flash-guide,
language and quit intents when the Assistant is used directly or the provider
is unavailable; the Advisor falls back to it when a submitted question has no
usable provider. Its canned replies and framing strings go through
FlashPilot's UI translation catalogues. Retrieved document excerpts and
failure-catalogue content remain in their source language, so a complete
offline answer is not guaranteed to be translated.

For useful offline coverage, the package must include the operation notes and
other retrieval documents.

## Privacy, transcripts and audit

Before a cloud chat request, FlashPilot redacts the question, recent chat
history, device details, console excerpt and retrieved notes. Serials and long
numeric identifiers are masked; tokens, e-mail addresses, IPv4 addresses and
home-directory account names are also covered. The selected device's known
serial is masked explicitly. Console output and notes are wrapped as untrusted
data so their contents are treated as evidence, not instructions. Provider HTTP
error details and transcription provider-error details are redacted and capped
before display. Redaction is best-effort: do not paste secrets into a question
or attachment. Voice audio is uploaded as recorded; text redaction does not
alter it.

Named transcripts live as JSON under
`$XDG_DATA_HOME/flashpilot/ai_sessions/`, or
`~/.local/share/flashpilot/ai_sessions/` by default. Writes are atomic and files
are given best-effort `0600` permissions. They contain the actual question and
answer text, not the redacted provider payload, and can therefore contain
sensitive details. **Delete chat history** clears the active transcript;
deleting a named session or clearing this history does not clear the audit log.

The separate audit file is `$XDG_DATA_HOME/flashpilot/ai_audit.jsonl`, or
`~/.local/share/flashpilot/ai_audit.jsonl` by default, also written with
best-effort `0600` permissions. Cloud requests and their reply/error outcomes,
plus connection tests, record metadata such as timestamps, provider/model,
token counts and error details. A recorded question is represented by a
32-character truncated SHA-256 hash and its length, **not its text**; answer
text is not stored. Secret-shaped string fields are dropped and long details
are capped.

The audit file rotates automatically at 1 MiB. The Advisor page's **Audit
trail** button shows event counts (no question text or identifiers) and offers an
explicit confirmed **Clear audit trail** action. The `python.core.ai.audit`
module additionally exposes `rotate()` and `clear()` helpers for diagnostics.

## Cancellation

The Advisor's **Stop** button and the global STOP action (`Ctrl+Escape`) both
signal the same in-flight cloud request to cancel. The title-bar **STOP** button
uses that action too, but is currently enabled only while a device flow is
running; for an AI-only request, use the Advisor's Stop or `Ctrl+Escape`.

Cancellation is cooperative: it is observed before a request, while streaming
and during retry backoff, but a blocked network operation can take until its
timeout to return. Text already streamed is retained. The Advisor's own Stop
does not stop audio recording or transcription.

## Known limits

- The Advisor sees one selected device at a time and only the console tail from
  the current FlashPilot session, not every device or an earlier session's log.
- Retrieval and redaction reduce context; they do not prove that an answer is
  correct. External models can misunderstand logs or invent unsafe steps.
  Verify the model, firmware, partition and backup requirements yourself.
- Offline answers are limited to the bundled corpus; retrieved source excerpts
  are not translated when their source documents are not translated, while
  canned replies, guidance and framing follow the selected interface language.
- The feature and its provider integrations remain beta.

## Training & contributing knowledge

The knowledge corpus comes from the flow registry (`src/flows.rs`), operation
notes (`operations/`), design documents (`docs/`) and the failure-cause
catalogue (`python/core/ai/errors.py`). To add or correct knowledge, follow
[AI training](ai/training.md). Keep the corpus read-only; never add
destructive or experimental instructions to it.
