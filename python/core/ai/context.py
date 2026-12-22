"""Context assembly for the AI advisor.

Builds the exact message list sent to a provider:

1. the system prompt (role, strict domain, safety rules, answer contract);
2. recent conversation turns;
3. one user turn holding the question plus grounded context —
   the capability card, the current device (redacted), matched failure
   causes, the console tail, and retrieved operation notes.

The bundle has a token budget. When it is exceeded, context is dropped in a
fixed order — retrieved documents first, then the console tail, then the
oldest history — so the question and the device state always survive. Every
drop is recorded in :attr:`AdvisorContext.dropped` so the UI can say what was
left out.

Everything that leaves the machine passes through :func:`guard.redact` — the
user's own question included, because people paste IMEIs, serials and log
lines into it.
"""

from __future__ import annotations

from dataclasses import dataclass, field

from . import errors, guard
from .provider import estimate_tokens

DEFAULT_MAX_INPUT_TOKENS = 6000
DEFAULT_LOG_LINES = 120
DEFAULT_HISTORY_TURNS = 6

# A single log line can be enormous (dumped hex, a one-line stack trace). The
# tail is bounded by characters as well as lines, and bounded *before*
# redaction, so the redaction regexes never run over an unbounded blob.
MAX_TAIL_CHARS = 4000
# Prior turns are clipped from the front: a previous answer's "Fix"/"Risk"
# conclusion is the part a follow-up question depends on.
MAX_HISTORY_CHARS = 2000
# Representative keys shown per job/mode in the capability card. The full
# registry is discoverable through retrieval, so a small sample keeps the card
# from eating the prompt budget.
CARD_KEYS_PER_MODE = 2

# Stable, short labels for AdvisorContext.dropped. The UI renders them as
# "context left out: …", so they are part of the surface contract — reuse
# these constants instead of retyping the strings.
DROP_DOCUMENTS = "documents"
DROP_LOG_SHORTENED = "console tail (shortened)"
DROP_LOG = "console tail"
DROP_HISTORY = "oldest history"

_LOCK_HINTS = ("frp", "lock", "mdm", "unlock", "carrier", "knox")


@dataclass
class AdvisorContext:
    """A ready-to-send bundle plus what went into it."""

    messages: list[dict]
    used_docs: list[str] = field(default_factory=list)
    matched_causes: list[str] = field(default_factory=list)
    dropped: list[str] = field(default_factory=list)
    input_tokens: int = 0


def capability_card(flows, max_flows_per_mode: int = CARD_KEYS_PER_MODE) -> str:
    """Render the real flow registry as a compact capability list.

    Grounding the model in the flows that actually exist is what stops it
    inventing a command. The registry is large (hundreds of flows), so the card
    is a map rather than a catalogue: every job with its modes, each mode's
    flow count, and a few real keys to show the naming — full keys are
    discoverable through retrieval. Lock-removal jobs also get their human
    labels, since those are what the user sees in the GUI.
    """
    if not flows:
        return (
            "FlashPilot flow list unavailable. Do not name flow keys; describe "
            "methods generically and tell the user to open the matching page."
        )

    grouped: dict[str, dict[str, list[dict]]] = {}
    for flow in flows:
        if not isinstance(flow, dict):
            continue
        key = flow.get("key")
        if not key:
            continue
        job = (flow.get("job") or "Other").strip()
        mode = (flow.get("mode") or "—").strip()
        grouped.setdefault(job, {}).setdefault(mode, []).append(flow)
    if not grouped:
        return (
            "FlashPilot flow list unavailable. Do not name flow keys; describe "
            "methods generically and tell the user to open the matching page."
        )

    sample = max(1, int(max_flows_per_mode))
    total = sum(
        len(entries) for modes in grouped.values() for entries in modes.values()
    )
    lines = [
        "FlashPilot flows that exist (the only methods you may recommend).",
        f"{total} flows in {len(grouped)} jobs. Every job lists its modes as "
        f"'MODE <count>', each with up to {sample} real sample keys; a mode "
        "with more flows has more keys than shown.",
    ]
    for job in sorted(grouped):
        lock_job = any(hint in job.lower() for hint in _LOCK_HINTS)
        job_total = sum(len(entries) for entries in grouped[job].values())
        lines.append(f"- {job} — {job_total} flows")
        for mode in sorted(grouped[job]):
            entries = grouped[job][mode]
            # The registry repeats a key across jobs; show each key once, and
            # label only the first of a lock job's keys — labels double the
            # card's size and one example carries the naming convention.
            shown: list[dict] = []
            seen_keys: set[str] = set()
            for flow in entries:
                key = str(flow.get("key"))
                if key in seen_keys:
                    continue
                seen_keys.add(key)
                shown.append(flow)
                if len(shown) >= sample:
                    break
            if lock_job:
                names = ", ".join(
                    f"{f.get('key')} ({f.get('label')})" if index == 0
                    else str(f.get("key"))
                    for index, f in enumerate(shown)
                )
            else:
                names = ", ".join(str(f.get("key")) for f in shown)
            lines.append(f"  {mode} {len(entries)}: {names}")
    lines.append(
        "Anything not listed above does not exist in FlashPilot — say so "
        "plainly instead of suggesting it."
    )
    return "\n".join(lines)


def device_block(device: dict | None) -> str:
    """Render the current device with identifiers masked."""
    if not device:
        return "No device is currently selected in FlashPilot."
    fields = (
        ("model", "Model"),
        ("brand", "Brand"),
        ("chip", "Chip"),
        ("engine", "Engine"),
        ("device_type", "Form factor"),
        ("transport", "Transport"),
        ("mode", "USB mode"),
        ("adb", "ADB status"),
        ("android", "Android"),
        ("build", "Build"),
    )
    lines = ["Current device (selected in FlashPilot):"]
    for key, label in fields:
        value = device.get(key)
        if value:
            lines.append(f"- {label}: {guard.redact(str(value))}")
    serial = device.get("serial")
    if serial:
        lines.append(f"- Serial: {guard.mask_serial(serial)}")
    identity_source = device.get("identity_source")
    if identity_source:
        lines.append(f"- Identity source: {guard.redact(str(identity_source))}")
    model_known = device.get("model_known")
    if model_known is not None:
        lines.append(f"- Model known: {'yes' if model_known else 'no'}")
    if len(lines) == 1:
        lines.append("- No identity details are available yet (run Detect).")
    return "\n".join(lines)


def _mask_known_serial(text: str, serial: str | None) -> str:
    """Mask one *known* device serial by name (covers serials too short for
    the generic redaction rules)."""
    if not text or not serial:
        return text or ""
    return str(text).replace(str(serial), guard.mask_serial(serial))


def _tail(text: str, max_lines: int, max_chars: int = MAX_TAIL_CHARS) -> str:
    """Keep the newest *max_lines* lines and at most *max_chars* characters.

    Both bounds are needed: a single enormous line (a hex dump, a stack trace
    with no newlines) would otherwise be passed whole to the redaction regexes
    and to the provider. The newest lines are the ones carrying the failure.
    """
    if not text:
        return ""
    lines = str(text).splitlines()
    elided = False
    if max_lines > 0 and len(lines) > max_lines:
        lines = lines[-max_lines:]
        elided = True
    out = "\n".join(lines)
    if max_chars > 0 and len(out) > max_chars:
        out = out[-max_chars:]
        elided = True
    return ("…(earlier lines omitted)\n" + out) if elided else out


def _clip_to_tail(text: str, limit: int = MAX_HISTORY_CHARS) -> str:
    """Clip *text* to its last *limit* characters, marking the elision.

    Prior turns keep their tail, not their opening: an answer's conclusion
    ("Fix", "Risk") is what a follow-up question refers to, so truncating from
    the front loses exactly the useful part.
    """
    if len(text) <= limit:
        return text
    return "…[earlier part omitted] " + text[-limit:]


def _history_messages(history, turns: int, serial: str | None = None) -> list[dict]:
    if not history:
        return []
    rows = list(history)[-max(0, turns) * 2 :]
    out: list[dict] = []
    for row in rows:
        role = row.get("role")
        content = row.get("content") or ""
        if role in ("user", "assistant") and content:
            content = _mask_known_serial(content, serial)
            out.append(
                {
                    "role": role,
                    "content": _clip_to_tail(guard.redact(content)),
                }
            )
    return out


def _compose(
    question: str,
    capability: str,
    device_text: str,
    causes_text: str,
    docs_text: str,
    log_text: str,
    history: list[dict],
    language: str = "en",
) -> list[dict]:
    blocks: list[str] = []
    if capability:
        blocks.append("## Capabilities\n" + capability)
    if device_text:
        blocks.append("## Device\n" + device_text)
    if causes_text:
        blocks.append("## Known causes\n" + causes_text)
    if log_text:
        blocks.append(
            "## Console tail\n" + guard.wrap_untrusted("device_log", log_text)
        )
    if docs_text:
        blocks.append(
            "## Relevant notes\n" + guard.wrap_untrusted("document", docs_text)
        )
    body = "\n\n".join(blocks)
    # The question is user-authored free text: it goes through the same
    # redaction as the device, log and history before it is composed in.
    safe_question = guard.redact(question.strip())
    user_content = (
        f"Question: {safe_question}\n\n{body}" if body else safe_question
    )
    messages = [{"role": "system", "content": guard.system_prompt(language)}]
    messages.extend(history)
    messages.append({"role": "user", "content": user_content})
    return messages


def _total_tokens(messages: list[dict]) -> int:
    return sum(estimate_tokens(m.get("content") or "") for m in messages)


def _note_drop(dropped: list[str], label: str) -> None:
    """Record one applied degradation, once, in the order it was applied."""
    if label not in dropped:
        dropped.append(label)


def build_messages(
    question: str,
    *,
    flows=None,
    device: dict | None = None,
    log_tail: str = "",
    history=None,
    index=None,
    include_docs: bool = True,
    max_input_tokens: int = DEFAULT_MAX_INPUT_TOKENS,
    log_lines: int = DEFAULT_LOG_LINES,
    history_turns: int = DEFAULT_HISTORY_TURNS,
    language: str = "en",
) -> AdvisorContext:
    """Assemble the advisor request within *max_input_tokens*.

    *history* is a list of ``{"role", "content"}`` dicts (oldest first);
    *index* is a :class:`python.core.ai.retrieval.KnowledgeIndex` or ``None``;
    *language* is the interface language selected by the user (the answer
    language, never auto-detected from the question).
    """
    capability = capability_card(flows) if flows else ""
    device_text = device_block(device)

    serial = (device or {}).get("serial") or None

    # Bound the log first, then redact: redaction regexes never see an
    # unbounded line. Derived blocks (matched causes quote a log line) are
    # built from this same redacted text so pasted identifiers cannot slip
    # through a side door.
    log_text = _tail(log_tail, log_lines) if log_tail else ""
    if log_text:
        log_text = guard.redact(_mask_known_serial(log_text, serial))
    causes_text = errors.render(log_text) if log_text else ""
    matched = [cause.title for cause, _line in errors.match(log_text)]

    docs_text = ""
    used_docs: list[str] = []
    if include_docs and index is not None:
        rendered = index.render(question, k=4)
        if rendered:
            used_docs = [
                line[1:].split(" · ")[0]
                for line in rendered.splitlines()
                if line.startswith("[") and " · " in line
            ]
            # Repository notes are sent off-machine too, and they quote console
            # output and local paths.
            docs_text = guard.redact(rendered)

    question_text = _mask_known_serial(question, serial)
    history_msgs = _history_messages(history, history_turns, serial=serial)

    dropped: list[str] = []
    messages = _compose(
        question_text, capability, device_text, causes_text, docs_text,
        log_text, history_msgs, language=language,
    )
    tokens = _total_tokens(messages)

    # Drop in the documented order: documents, console tail, oldest history.
    if tokens > max_input_tokens and docs_text:
        docs_text = ""
        used_docs = []
        _note_drop(dropped, DROP_DOCUMENTS)
        messages = _compose(
            question_text, capability, device_text, causes_text, "", log_text,
            history_msgs, language=language,
        )
        tokens = _total_tokens(messages)

    if tokens > max_input_tokens and log_text:
        log_text = _tail(guard.redact(log_text), 30)
        _note_drop(dropped, DROP_LOG_SHORTENED)
        messages = _compose(
            question_text, capability, device_text, causes_text, "", log_text,
            history_msgs, language=language,
        )
        tokens = _total_tokens(messages)

    while tokens > max_input_tokens and len(history_msgs) > 2:
        history_msgs = history_msgs[2:]
        _note_drop(dropped, DROP_HISTORY)
        messages = _compose(
            question_text, capability, device_text, causes_text, "", log_text,
            history_msgs, language=language,
        )
        tokens = _total_tokens(messages)

    if tokens > max_input_tokens and log_text:
        log_text = ""
        _note_drop(dropped, DROP_LOG)
        messages = _compose(
            question_text, capability, device_text, causes_text, "", "",
            history_msgs, language=language,
        )
        tokens = _total_tokens(messages)

    return AdvisorContext(
        messages=messages,
        used_docs=used_docs,
        matched_causes=matched,
        dropped=dropped,
        input_tokens=tokens,
    )
