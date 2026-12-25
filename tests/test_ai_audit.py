"""The AI audit log stores hashes and drops anything secret-shaped."""

from __future__ import annotations

import json
import os
import stat

from python.core.ai import audit


def _read(path):
    with open(path, encoding="utf-8") as fh:
        return [json.loads(line) for line in fh if line.strip()]


def test_log_event_hashes_the_question_and_drops_secrets(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    question = "why is my imei 356938035643809 rejected?"
    audit.log_event(
        "request",
        question=question,
        provider="openai",
        model="gpt-test",
        api_key="sk-should-never-appear",
        authorization="Bearer nope",
        tokens_in=42,
    )
    path = audit.audit_path()
    assert os.path.exists(path)
    rows = _read(path)
    assert len(rows) == 1
    row = rows[0]
    assert row["event"] == "request"
    assert row["feature"] == "ai_advisor"
    assert row["experimental"] is False
    assert row["provider"] == "openai"
    assert row["tokens_in"] == 42
    assert "api_key" not in row
    assert "authorization" not in row
    assert row["question_sha256"] == audit.hash_question(question)
    raw = open(path, encoding="utf-8").read()
    assert "356938035643809" not in raw
    assert "sk-should-never-appear" not in raw
    assert stat.S_IMODE(os.stat(path).st_mode) == 0o600


def test_audit_never_raises_when_the_directory_is_unwritable(tmp_path, monkeypatch):
    blocker = tmp_path / "file"
    blocker.write_text("x", encoding="utf-8")
    monkeypatch.setenv("XDG_DATA_HOME", str(blocker))
    audit.log_event("error", provider="openai", detail="boom")  # must not raise


def test_hash_is_stable_and_short():
    digest = audit.hash_question("same question")
    assert digest == audit.hash_question("  same question  ")
    assert len(digest) == 32
    assert digest != audit.hash_question("different question")


# -- every way a turn can end reaches the trail ----------------------------
def test_local_and_refusal_events_are_recorded(tmp_path, monkeypatch):
    """Local answers/offline fallbacks and refusals use the same call."""
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    assert "local" in audit.EVENTS
    assert "refusal" in audit.EVENTS

    audit.log_event(
        "local", question="adb says unauthorized", reason="no_api_key", chars=120
    )
    audit.log_event(
        "refusal", question="how do I change my imei", rule="imei", chars=80
    )
    rows = _read(audit.audit_path())
    assert [row["event"] for row in rows] == ["local", "refusal"]

    local, refusal = rows
    assert local["reason"] == "no_api_key"
    assert local["chars"] == 120
    assert refusal["rule"] == "imei"
    for row in rows:
        assert set(row) >= {
            "ts",
            "ts_human",
            "version",
            "feature",
            "event",
            "experimental",
            "question_sha256",
            "question_len",
        }
        assert row["experimental"] is False
    assert local["question_sha256"] == audit.hash_question("adb says unauthorized")
    assert refusal["question_sha256"] == audit.hash_question("how do I change my imei")

    # The on-disk schema and redaction are unchanged: no verbatim question and
    # no secret-shaped field anywhere.
    raw = open(audit.audit_path(), encoding="utf-8").read()
    assert "unauthorized" not in raw
    assert "how do I change my imei" not in raw
    assert audit.log_event("local", question="q", api_key="sk-leak") is None
    assert "sk-leak" not in open(audit.audit_path(), encoding="utf-8").read()


def test_event_vocabulary_is_documented_not_enforced(tmp_path, monkeypatch):
    """log_event keeps accepting names outside EVENTS (never drops a record)."""
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    assert "reply" in audit.EVENTS and "error" in audit.EVENTS
    audit.log_event("something_new", provider="openai")
    rows = _read(audit.audit_path())
    assert [row["event"] for row in rows] == ["something_new"]


# -- read helpers: read_events / rotate / clear / summary ------------------

def test_read_events_returns_events_in_file_order(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    audit.log_event("request", question="q1", provider="openai")
    audit.log_event("reply", question="q2", model="gpt-test")
    audit.log_event("error", question="q3")
    events = audit.read_events()
    assert [e["event"] for e in events] == ["request", "reply", "error"]
    assert events[0]["provider"] == "openai"
    assert events[1]["model"] == "gpt-test"


def test_read_events_limit_returns_last_events(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    for i in range(5):
        audit.log_event("reply", question=f"q{i}")
    all_events = audit.read_events()
    assert len(all_events) == 5
    limited = audit.read_events(limit=2)
    assert [e["event"] for e in limited] == ["reply", "reply"]
    assert len(limited) == 2
    # A limit larger than the number of events keeps everything.
    assert audit.read_events(limit=99) == all_events


def test_read_events_without_file_returns_empty(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    assert audit.read_events() == []
    assert audit.read_events(limit=3) == []


def test_read_events_ignores_blank_and_malformed_lines(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    audit.log_event("reply", question="q1")
    path = audit.audit_path()
    with open(path, "a", encoding="utf-8") as fh:
        fh.write("\n")
        fh.write("this is not json\n")
    events = audit.read_events()
    assert [e["event"] for e in events] == ["reply"]


def test_rotate_moves_oversized_file(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    audit.log_event("reply", question="q1")
    path = audit.audit_path()
    assert os.path.exists(path)
    # Force rotation with an explicit, tiny limit.
    rotated = audit.rotate(max_bytes=1)
    assert rotated == path + ".1"
    assert os.path.exists(rotated)
    assert os.path.exists(path)  # fresh file at the original path
    assert os.path.getsize(path) == 0
    rows = _read(rotated)
    assert [r["event"] for r in rows] == ["reply"]
    # The fresh file is empty and accepts new events again.
    assert audit.read_events() == []
    audit.log_event("error", question="q2")
    assert [e["event"] for e in audit.read_events()] == ["error"]
    # A small file is not rotated.
    assert audit.rotate() is None


def test_rotate_does_nothing_for_missing_or_small_file(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    assert audit.rotate() is None
    assert audit.rotate(max_bytes=1) is None
    audit.log_event("reply", question="q1")
    assert audit.rotate() is None  # file is well under 1 MiB
    assert os.path.exists(audit.audit_path())


def test_rotate_prefers_old_when_dot_one_exists(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    audit.log_event("reply", question="q1")
    path = audit.audit_path()
    with open(path + ".1", "w", encoding="utf-8") as fh:
        fh.write("sentinel")
    rotated = audit.rotate(max_bytes=1)
    assert rotated == path + ".old"
    assert open(path + ".1", encoding="utf-8").read() == "sentinel"
    assert [r["event"] for r in _read(rotated)] == ["reply"]


def test_clear_removes_file_and_returns_event_count(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    audit.log_event("reply", question="q1")
    audit.log_event("error", question="q2")
    path = audit.audit_path()
    assert os.path.exists(path)
    assert audit.clear() == 2
    assert not os.path.exists(path)
    assert audit.read_events() == []
    assert audit.clear() == 0
    assert audit.summary() == {}


def test_summary_counts_events_per_name(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    audit.log_event("reply", question="q1")
    audit.log_event("reply", question="q2")
    audit.log_event("error", question="q3")
    assert audit.summary() == {"reply": 2, "error": 1}


def test_log_event_automatically_rotates_oversized_file(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    audit.log_event("reply", question="old question")
    path = audit.audit_path()
    # JSONL readers ignore this whitespace-only line; it puts the existing log
    # past the real default threshold without replacing the old event.
    with open(path, "a", encoding="utf-8") as fh:
        fh.write(" " * (audit._DEFAULT_MAX_BYTES + 1))
    assert os.path.getsize(path) > audit._DEFAULT_MAX_BYTES

    audit.log_event("error", question="current question")

    rotated = path + ".1"
    assert os.path.isfile(rotated)
    assert [row["event"] for row in _read(rotated)] == ["reply"]
    rows = _read(path)
    assert [row["event"] for row in rows] == ["error"]
    assert rows[0]["question_sha256"] == audit.hash_question("current question")
    assert stat.S_IMODE(os.stat(path).st_mode) == 0o600


def test_log_event_still_appends_when_rotation_fails(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    audit.log_event("reply", question="old question")

    def fail_rotation():
        raise OSError("rotation failed")

    monkeypatch.setattr(audit, "rotate", fail_rotation)
    audit.log_event("error", question="current question")  # must not raise

    rows = _read(audit.audit_path())
    assert [row["event"] for row in rows] == ["reply", "error"]
    assert rows[-1]["question_sha256"] == audit.hash_question("current question")
