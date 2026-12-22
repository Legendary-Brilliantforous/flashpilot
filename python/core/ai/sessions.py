"""Named chat sessions for the AI advisor.

A session is just a :class:`ChatHistory` stored under its own file in
``~/.local/share/flashpilot/ai_sessions/``. :class:`SessionManager` keeps the
list of sessions, the active one, and handles create/rename/delete without
losing data.

The name the user sees is Unicode (``Neuer Chat``, ``Новый чат``, ``新しいチャット``)
and is never used as a path. :func:`_slug` turns it into an ASCII-only filename
stem: a plain ASCII name keeps its readable form, anything else is stored as
``@<base64url>``. Translated default names therefore stay distinct on disk,
and no name can escape the sessions directory. Transcripts are written ``0600``
because they can quote device details.
"""

from __future__ import annotations

import base64
import os
import re
import unicodedata

from .history import ChatHistory, default_path

#: Longest human-visible session name, in characters.
NAME_LIMIT = 60
#: Longest ASCII filename stem, so ``<stem>.json`` stays under ``NAME_MAX``.
SLUG_LIMIT = 240
#: Marker for an encoded stem; a plain (sanitised) name never starts with it.
_SLUG_PREFIX = "@"

_CONTROL_RE = re.compile(r"[\x00-\x1f\x7f]")
_WS_RE = re.compile(r"\s+")
_PLAIN_RE = re.compile(r"[A-Za-z0-9 _-]+\Z")


def sessions_dir() -> str:
    base = os.environ.get("XDG_DATA_HOME") or os.path.expanduser("~/.local/share")
    return os.path.join(base, "flashpilot", "ai_sessions")


def _encode(name: str) -> str:
    """Reversible ASCII stem for a non-plain (Unicode) session name."""
    raw = base64.urlsafe_b64encode(name.encode("utf-8")).decode("ascii")
    return _SLUG_PREFIX + raw.rstrip("=")


def _safe_name(name: str) -> str:
    """Human-visible name: Unicode kept, control chars/path separators gone.

    Leading and trailing dots are stripped so a name can never become a hidden
    file or a ``..`` component, and whitespace is collapsed to single spaces.
    Non-ASCII names are shortened until their encoded stem fits
    :data:`SLUG_LIMIT`, which keeps the name itself the single source of truth
    for the filename (the round trip through :func:`_slug` is stable).
    """
    text = unicodedata.normalize("NFC", str(name or ""))
    text = _CONTROL_RE.sub(" ", text)
    text = text.replace("/", " ").replace("\\", " ")
    text = _WS_RE.sub(" ", text).strip(" .")
    text = text[:NAME_LIMIT].strip(" .")
    while text and not _PLAIN_RE.match(text) and len(_encode(text)) > SLUG_LIMIT:
        text = text[:-1].strip(" .")
    return text or "Untitled"


def _slug(name: str) -> str:
    """ASCII-only filename stem for a session name."""
    name = _safe_name(name)
    return name if _PLAIN_RE.match(name) else _encode(name)


def _name_from_slug(stem: str) -> str:
    """Recover the visible name from a filename stem (legacy names are plain)."""
    if not stem.startswith(_SLUG_PREFIX):
        return stem
    raw = stem[len(_SLUG_PREFIX) :]
    try:
        decoded = base64.urlsafe_b64decode(raw + "=" * (-len(raw) % 4))
        text = _safe_name(decoded.decode("utf-8"))
    except (ValueError, UnicodeDecodeError):
        return stem
    # Only trust a decoding that maps back onto the same file.
    return text if _encode(text) == stem else stem


def _harden(path: str) -> None:
    """Best-effort ``0600`` for a transcript (older builds created ``0644``)."""
    try:
        os.chmod(path, 0o600)
    except OSError:
        pass


class SessionManager:
    def __init__(self, active: str | None = None):
        self._dir = sessions_dir()
        os.makedirs(self._dir, exist_ok=True)
        self._sessions: dict[str, ChatHistory] = {}
        self._active: str | None = None
        # Migrate a legacy single transcript into "Default" on first run.
        legacy = default_path()
        default_file = os.path.join(self._dir, "Default.json")
        if os.path.exists(legacy) and not os.path.exists(default_file):
            try:
                import shutil
                shutil.copy2(legacy, default_file)
                _harden(default_file)
            except OSError:
                pass
        names = self.list_names()
        if not names:
            names = ["Default"]
            # Materialise an empty transcript so list_names() sees it. The
            # atomic writer creates it 0600 from the first byte.
            try:
                ChatHistory(default_file).save()
            except OSError:
                pass
        if active and active in names:
            self._active = active
        else:
            self._active = names[0]
        self._load(self._active)

    def _path_for(self, name: str) -> str:
        return os.path.join(self._dir, _slug(name) + ".json")

    def list_names(self) -> list[str]:
        try:
            entries = sorted(os.listdir(self._dir))
        except OSError:
            return []
        names = []
        for entry in entries:
            if entry.endswith(".json"):
                names.append(_name_from_slug(entry[:-5]))
        return names

    def _load(self, name: str) -> ChatHistory:
        name = _safe_name(name)
        path = self._path_for(name)
        if name not in self._sessions:
            self._sessions[name] = ChatHistory(path)
        _harden(path)
        self._active = name
        return self._sessions[name]

    @property
    def active_name(self) -> str:
        return self._active or "Default"

    @property
    def active(self) -> ChatHistory:
        return self._load(self.active_name)

    def switch(self, name: str) -> ChatHistory:
        return self._load(name)

    def create(self, name: str = "New chat") -> str:
        name = _safe_name(name)
        # Avoid collisions ("Work", "Work 2", …). The suffixed candidate is
        # sanitised again so a name at NAME_LIMIT still changes (no loop).
        base = name[: NAME_LIMIT - 8]
        i = 2
        while name in self.list_names() or os.path.exists(self._path_for(name)):
            name = _safe_name(f"{base} {i}")
            i += 1
        history = ChatHistory(self._path_for(name))
        # Materialise the file so list_names() sees it — 0600, atomic.
        if not os.path.exists(self._path_for(name)):
            history.save()
        self._sessions[name] = history
        self._active = name
        return name

    def rename(self, old: str, new: str) -> str:
        old = _safe_name(old)
        new = _safe_name(new)
        if old == new:
            return old
        if old not in self.list_names():
            return old
        if new in self.list_names() and new != old:
            # Never overwrite another session: "Beta" → "Beta 2", "Beta 3", …
            base = new[: NAME_LIMIT - 8]
            i = 2
            while new in self.list_names():
                new = _safe_name(f"{base} {i}")
                i += 1
        src = self._path_for(old)
        dst = self._path_for(new)
        try:
            if os.path.exists(src):
                os.replace(src, dst)
                _harden(dst)
        except OSError:
            pass
        self._sessions.pop(old, None)
        self._sessions[new] = ChatHistory(dst)
        if self._active == old:
            self._active = new
        return new

    def delete(self, name: str) -> None:
        name = _safe_name(name)
        names = self.list_names()
        if len(names) <= 1:
            return  # never delete the last session
        path = self._path_for(name)
        try:
            if os.path.exists(path):
                os.remove(path)
        except OSError:
            pass
        self._sessions.pop(name, None)
        if self._active == name:
            remaining = [n for n in names if n != name]
            self._active = remaining[0] if remaining else "Default"
            self._load(self._active)

    def export_markdown(self, name: str | None = None) -> str:
        """Render one transcript as markdown, without switching sessions.

        Export is read-only: a transcript that is not loaded yet is read
        through a throwaway :class:`ChatHistory`, so the active session (and
        the session list) stay exactly as they were.
        """
        title = _safe_name(name) if name else self.active_name
        history = self._sessions.get(title)
        if history is None:
            history = self.active if not name else ChatHistory(self._path_for(title))
        lines = [f"# {title}", ""]
        for message in history.messages:
            role = "You" if message["role"] == "user" else "Advisor"
            lines.append(f"## {role}")
            lines.append("")
            lines.append(message["content"])
            lines.append("")
        return "\n".join(lines)
