"""Named chat sessions."""

from __future__ import annotations

import json
import os
import stat

from python.core.ai import sessions


def _files():
    return sorted(os.listdir(sessions.sessions_dir()))


def _mode(path):
    return stat.S_IMODE(os.stat(path).st_mode)


def test_create_switch_delete(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    assert manager.active_name in manager.list_names()
    name = manager.create("Work")
    assert name == "Work"
    assert "Work" in manager.list_names()
    manager.switch(manager.list_names()[0])
    manager.delete("Work")
    assert "Work" not in manager.list_names()


def test_rename_moves_the_file(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    manager.create("Alpha")
    manager.rename("Alpha", "Beta")
    assert "Beta" in manager.list_names()
    assert "Alpha" not in manager.list_names()
    assert os.path.exists(os.path.join(sessions.sessions_dir(), "Beta.json"))


def test_cannot_delete_the_last_session(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    only = manager.list_names()[0]
    manager.delete(only)
    assert manager.list_names() == [only]


def test_export_markdown_contains_messages(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    manager.active.append("user", "hello")
    manager.active.append("assistant", "hi there")
    md = manager.export_markdown()
    assert "hello" in md
    assert "hi there" in md
    assert "## You" in md
    assert "## Advisor" in md


def test_legacy_transcript_is_migrated(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    legacy_dir = os.path.join(str(tmp_path), "flashpilot")
    os.makedirs(legacy_dir, exist_ok=True)
    legacy_path = os.path.join(legacy_dir, "ai_history.json")
    with open(legacy_path, "w", encoding="utf-8") as fh:
        json.dump({"version": 1, "messages": [{"role": "user", "content": "old", "ts": 1.0}]}, fh)
    manager = sessions.SessionManager()
    assert "old" in [m["content"] for m in manager.active.messages]


# -- Unicode names (translated "New chat") ---------------------------------
def test_unicode_default_names_produce_distinct_files(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    ru = manager.create("Новый чат")
    ja = manager.create("新しいチャット")
    zh = manager.create("新聊天")

    names = manager.list_names()
    assert {ru, ja, zh} <= set(names)
    # One file per session: no collapse onto "Untitled"/"Untitled 2".
    assert len(names) == len(set(names))
    paths = {manager._path_for(n) for n in names}
    assert len(paths) == len(names)
    assert all(os.path.exists(p) for p in paths)
    # Filenames stay ASCII-only and inside the sessions directory.
    for entry in _files():
        entry.encode("ascii")
        assert os.path.dirname(os.path.join(sessions.sessions_dir(), entry)) == (
            sessions.sessions_dir()
        )
    # A fresh manager reads the same Unicode names back.
    reopened = sessions.SessionManager()
    assert {ru, ja, zh} <= set(reopened.list_names())


def test_names_cannot_traverse_or_hide(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    for hostile in ("../../etc/passwd", "..", ".hidden", "a/b\\c", "\x00\x1b[31m"):
        name = manager.create(hostile)
        path = manager._path_for(name)
        assert os.path.dirname(path) == sessions.sessions_dir()
        assert not os.path.basename(path).startswith(".")
        assert ".." not in os.path.basename(path)
        assert os.path.basename(path).endswith(".json")
        assert name in manager.list_names()


def test_long_unicode_names_still_get_a_unique_suffix(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    first = manager.create("あ" * 60)
    second = manager.create("あ" * 60)
    assert first != second
    assert manager._path_for(first) != manager._path_for(second)
    assert os.path.exists(manager._path_for(first))
    assert os.path.exists(manager._path_for(second))
    assert len(os.path.basename(manager._path_for(first))) <= 255


def test_rename_never_overwrites_another_session(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    manager.create("Alpha")
    manager.active.append("user", "alpha only")
    manager.create("Beta")
    manager.active.append("user", "beta only")

    renamed = manager.rename("Alpha", "Beta")
    assert renamed != "Beta"
    assert renamed in manager.list_names()
    beta = manager.switch("Beta")
    assert [m["content"] for m in beta.messages] == ["beta only"]
    moved = manager.switch(renamed)
    assert [m["content"] for m in moved.messages] == ["alpha only"]


def test_legacy_plain_filenames_are_still_the_same_session(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    legacy_file = os.path.join(sessions.sessions_dir(), "Old Chat.json")
    with open(legacy_file, "w", encoding="utf-8") as fh:
        json.dump({"version": 1, "messages": [{"role": "user", "content": "legacy", "ts": 1.0}]}, fh)

    reopened = sessions.SessionManager()
    assert "Old Chat" in reopened.list_names()
    assert reopened._path_for("Old Chat") == legacy_file
    assert [m["content"] for m in reopened.switch("Old Chat").messages] == ["legacy"]
    assert _files().count("Old Chat.json") == 1


# -- files are private from the moment they exist --------------------------
def test_every_session_file_is_0600(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()  # materialises "Default"
    manager.create("Work")
    manager.create("Новый чат")
    for entry in _files():
        assert _mode(os.path.join(sessions.sessions_dir(), entry)) == 0o600, entry


def test_legacy_0644_transcript_is_tightened_on_switch(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    legacy_file = os.path.join(sessions.sessions_dir(), "Loose.json")
    with open(legacy_file, "w", encoding="utf-8") as fh:
        json.dump({"version": 1, "messages": []}, fh)
    os.chmod(legacy_file, 0o644)
    manager.switch("Loose")
    assert _mode(legacy_file) == 0o600


# -- export is read-only ---------------------------------------------------
def test_export_does_not_switch_the_active_session(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    manager.create("Work")
    manager.active.append("user", "work question")
    active = manager.switch(manager.list_names()[0])
    active.append("user", "home question")
    before = manager.active_name

    md = manager.export_markdown("Work")
    assert "work question" in md
    assert "home question" not in md
    assert manager.active_name == before
    assert [m["content"] for m in manager.active.messages] == ["home question"]


def test_export_of_an_unloaded_session_creates_nothing(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path))
    manager = sessions.SessionManager()
    before = _files()
    md = manager.export_markdown("Nope")
    assert md.strip() == "# Nope"
    assert manager.active_name == "Default"
    assert _files() == before
