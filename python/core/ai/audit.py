"""Audit trail for advisor requests.

Every question, provider call, refusal and failure is recorded in
``~/.local/share/flashpilot/ai_audit.jsonl`` — same directory and shape as the
EXPERIMENTAL audit log, but with its own file and ``experimental: false``.

:func:`log_event` accepts a free-form ``event`` string; the names in
:data:`EVENTS` are the vocabulary the advisor uses, so the trail stays
queryable (``jq 'select(.event == "refusal")'``): every turn ends in exactly
one terminal event — ``reply``, ``local``, ``refusal``, ``error`` or
``cancel`` — and nothing is ever dropped or rejected for being unknown.

Privacy rules baked into this module:

* the question text is stored as a **SHA-256 hash**, not verbatim;
* anything whose field name looks like a secret (key, token, password,
  secret, authorization) is dropped;
* long free-text details are truncated;
* the API key is never passed in, and even if it were, it would be dropped.

Read helpers (:func:`read_events`, :func:`rotate`, :func:`clear`,
:func:`summary`) expose the trail for diagnostics without writing.
"""

from __future__ import annotations

import hashlib
import json
import os
import time

try:  # version is optional so this module works standalone in tests
    from .. import APP_VERSION  # type: ignore
except Exception:  # noqa: BLE001
    APP_VERSION = "unknown"

_SECRET_HINTS = ("key", "token", "secret", "password", "authorization", "bearer")
_MAX_DETAIL = 500

#: Documented ``event`` names. Purely descriptive: :func:`log_event` never
#: rejects an unknown event, and this tuple is not used for validation.
EVENTS = (
    "request",     # a provider call is about to start
    "reply",       # the provider answered
    "local",       # answered locally/offline, without a provider call
    "refusal",     # the advisor declined on policy grounds
    "error",       # the provider call failed
    "cancel",      # the user stopped the reply
    "test",        # key/connection probe succeeded
    "test_error",  # key/connection probe failed
)


def audit_path() -> str:
    """``$XDG_DATA_HOME/flashpilot/ai_audit.jsonl``."""
    base = os.environ.get("XDG_DATA_HOME") or os.path.expanduser("~/.local/share")
    return os.path.join(base, "flashpilot", "ai_audit.jsonl")


def _clean(fields: dict) -> dict:
    out = {}
    for name, value in fields.items():
        lowered = name.lower()
        # A secret-shaped *name* only drops string values; numeric counters
        # such as ``tokens_in`` are safe and useful in the audit trail.
        if any(hint in lowered for hint in _SECRET_HINTS) and isinstance(
            value, str
        ):
            continue
        if isinstance(value, str) and len(value) > _MAX_DETAIL:
            value = value[:_MAX_DETAIL] + "…"
        if isinstance(value, (str, int, float, bool)) or value is None:
            out[name] = value
        elif isinstance(value, (list, tuple)):
            out[name] = [str(v)[:80] for v in list(value)[:12]]
    return out


def hash_question(question: str) -> str:
    """Stable, non-reversible identifier for a question."""
    return hashlib.sha256((question or "").strip().encode("utf-8")).hexdigest()[:32]


#: Default rotation threshold for :func:`rotate`.
_DEFAULT_MAX_BYTES = 1024 * 1024  # 1 MiB


def read_events(limit: int | None = None) -> list[dict]:
    """Parse the audit JSONL file and return the event dicts in file order.

    A missing file yields an empty list. Blank lines are skipped and lines
    that are not a JSON object are ignored (the trail is written by
    :func:`log_event`, but readers must not crash on a partial write).
    *limit*, when given and ``> 0``, returns only the last *limit* events.
    """
    path = audit_path()
    if not os.path.isfile(path):
        return []
    events: list[dict] = []
    try:
        with open(path, encoding="utf-8") as fh:
            for line in fh:
                line = line.strip()
                if not line:
                    continue
                try:
                    entry = json.loads(line)
                except ValueError:
                    continue
                if isinstance(entry, dict):
                    events.append(entry)
    except OSError:
        return []
    if limit is not None and limit > 0:
        events = events[-limit:]
    return events


def rotate(max_bytes: float | None = None) -> str | None:
    """Rotate the audit file when it exceeds *max_bytes* (default 1 MiB).

    The file is moved to ``<path>.1`` (or ``<path>.old`` if that already
    exists) and a fresh, empty audit file is created at *path*. Returns
    the path of the rotated file, or ``None`` when nothing was rotated
    (missing file, or the file is within the limit).
    """
    path = audit_path()
    limit = _DEFAULT_MAX_BYTES if max_bytes is None else max_bytes
    if not os.path.isfile(path):
        return None
    try:
        if os.path.getsize(path) <= limit:
            return None
    except OSError:
        return None
    dest = path + ".1"
    if os.path.exists(dest):
        dest = path + ".old"
    try:
        os.replace(path, dest)
    except OSError:
        return None
    # Fresh file so log_event keeps appending to a valid path.
    try:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "a", encoding="utf-8"):
            pass
        os.chmod(path, 0o600)
    except OSError:
        pass
    return dest


def clear() -> int:
    """Remove the audit file; return how many events were removed."""
    path = audit_path()
    removed = len(read_events())
    try:
        if os.path.exists(path):
            os.remove(path)
    except OSError:
        pass
    return removed


def summary() -> dict:
    """Count events per event name over all events; ``{}`` when no file."""
    counts: dict[str, int] = {}
    for entry in read_events():
        name = entry.get("event")
        if not isinstance(name, str):
            continue
        counts[name] = counts.get(name, 0) + 1
    return counts


def log_event(event: str, question: str | None = None, **fields) -> None:
    """Append one audit entry. Never raises.

    *event* should be one of :data:`EVENTS` (an unknown name is still written,
    never rejected). *question* is stored hashed; ``fields`` are redacted and
    truncated by :func:`_clean`. Local answers, offline fallbacks and refusals
    use the same call as provider traffic — just a different event name.
    """
    entry = {
        "ts": time.time(),
        "ts_human": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "version": APP_VERSION,
        "feature": "ai_advisor",
        "event": event,
        "experimental": False,
    }
    if question is not None:
        entry["question_sha256"] = hash_question(question)
        entry["question_len"] = len(question or "")
    entry.update(_clean(fields))
    path = audit_path()
    try:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        try:
            rotate()
        except Exception:  # noqa: BLE001 - logging must never raise
            pass
        with open(path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(entry, ensure_ascii=False) + "\n")
        try:
            os.chmod(path, 0o600)
        except OSError:
            pass
    except OSError:
        pass
