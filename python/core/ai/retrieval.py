"""Dependency-free retrieval over FlashPilot's operation notes.

The corpus is the hand-written research under ``operations/`` (about 112
files, ~290 KB). That is small enough to index in memory at first use, and
small enough that a BM25-lite ranking over heading chunks is accurate enough
— no embeddings, no vector database, no new runtime dependency.

Installed packages may not ship ``operations/``; when the directory is absent
:func:`default_index` returns ``None`` and callers fall back to the capability
card alone (still grounded, just less prose).
"""

from __future__ import annotations

import math
import os
import re
import threading
from collections import Counter
from dataclasses import dataclass

_STOPWORDS = frozenset(
    """a an and are as at be been but by can could did do does for from had has
    have how i if in into is it its may might more most my no not of on or other
    our out over said same see should so some such than that the their them
    then there these they this those to too under up use used using was we
    were what when where which while who why will with would you your""".split()
)

_WORD_RE = re.compile(r"[a-z0-9][a-z0-9_.:+-]{1,}")
_HEADING_RE = re.compile(r"^(#{2,3})\s+(.*)$")
# Locale folders contain translated copies of the same research/README files.
_LOCALE_DIRS = frozenset(
    {"ar", "de", "es", "fr", "hi", "ja", "pt", "ru", "tr", "zh"}
)


@dataclass(frozen=True)
class Chunk:
    """One retrievable slice of a markdown document."""

    path: str
    heading: str
    text: str


def _tokenize(text: str) -> list[str]:
    return [
        tok
        for tok in _WORD_RE.findall(text.lower())
        if tok not in _STOPWORDS and len(tok) > 1
    ]


def _split_chunks(path: str, text: str, max_chars: int = 1600) -> list[Chunk]:
    """Split a document at ``##``/``###`` headings, then at blank lines."""
    chunks: list[Chunk] = []
    heading = os.path.basename(path)
    body: list[str] = []

    def flush() -> None:
        content = "\n".join(body).strip()
        if not content:
            return
        if len(content) <= max_chars:
            chunks.append(Chunk(path, heading, content))
            return
        paragraphs: list[str] = []
        current: list[str] = []
        size = 0
        for para in content.split("\n\n"):
            if size + len(para) > max_chars and current:
                paragraphs.append("\n\n".join(current))
                current, size = [para], len(para)
            else:
                current.append(para)
                size += len(para) + 2
        if current:
            paragraphs.append("\n\n".join(current))
        for piece in paragraphs:
            chunks.append(Chunk(path, heading, piece))

    for line in text.splitlines():
        match = _HEADING_RE.match(line)
        if match:
            flush()
            body = []
            heading = match.group(2).strip() or heading
        else:
            body.append(line)
    flush()
    return chunks


class KnowledgeIndex:
    """In-memory BM25 index over markdown documents."""

    def __init__(self, chunks: list[Chunk]):
        self.chunks = chunks
        self._tokens = [Counter(_tokenize(c.text)) for c in chunks]
        self._lengths = [sum(c.values()) for c in self._tokens]
        self._avg_len = (sum(self._lengths) / len(self._lengths)) if chunks else 0.0
        df: Counter = Counter()
        for counts in self._tokens:
            df.update(counts.keys())
        total = len(chunks) or 1
        self._idf = {
            term: math.log(1 + (total - freq + 0.5) / (freq + 0.5))
            for term, freq in df.items()
        }

    def __len__(self) -> int:
        return len(self.chunks)

    def search(self, query: str, k: int = 4) -> list[tuple[Chunk, float]]:
        """Return the *k* best chunks for *query*, best first."""
        terms = _tokenize(query)
        if not terms or not self.chunks:
            return []
        k1, b = 1.5, 0.75
        scored: list[tuple[float, int]] = []
        for idx, counts in enumerate(self._tokens):
            score = 0.0
            norm = k1 * (1 - b + b * (self._lengths[idx] / (self._avg_len or 1)))
            for term in set(terms):
                freq = counts.get(term, 0)
                if not freq:
                    continue
                score += self._idf.get(term, 0.0) * (
                    freq * (k1 + 1) / (freq + norm)
                )
            if score > 0:
                scored.append((score, idx))
        scored.sort(reverse=True)
        return [(self.chunks[i], score) for score, i in scored[: max(1, k)]]

    def render(self, query: str, k: int = 4, max_chars: int = 2400) -> str:
        """Render the best chunks as a compact, source-labelled block."""
        hits = self.search(query, k=k)
        if not hits:
            return ""
        out: list[str] = []
        used = 0
        for chunk, _score in hits:
            header = f"[{chunk.path} · {chunk.heading}]"
            piece = f"{header}\n{chunk.text.strip()}"
            if used + len(piece) > max_chars:
                continue
            out.append(piece)
            used += len(piece)
        return "\n\n".join(out)


def build_from_root(root: str) -> KnowledgeIndex | None:
    """Index every knowledge ``*.md`` under *root*; ``None`` when absent.

    Localized copies of the operation notes (``operations/<lang>/…``) are
    skipped: indexing the same document in ten languages made BM25 rank a
    translated README above the English research note that actually answers
    the question.
    """
    if not root or not os.path.isdir(root):
        return None
    chunks: list[Chunk] = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(
            name for name in dirnames if name.lower() not in _LOCALE_DIRS
        )
        for name in sorted(filenames):
            if not name.lower().endswith(".md"):
                continue
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, root)
            try:
                with open(full, encoding="utf-8") as fh:
                    text = fh.read()
            except OSError:
                continue
            chunks.extend(_split_chunks(rel, text))
    if not chunks:
        return None
    return KnowledgeIndex(chunks)


def _flows_to_chunks(path: str) -> list[Chunk]:
    """Turn src/flows.rs flow! lines into retrievable chunks."""
    if not path or not os.path.isfile(path):
        return []
    try:
        with open(path, encoding="utf-8") as fh:
            text = fh.read()
    except OSError:
        return []
    # flow!(\"key\", \"label\", \"Job\", \"MODE\")
    pattern = re.compile(
        r'flow!\(\s*"([^"]+)"\s*,\s*"([^"]*)"\s*,\s*"([^"]*)"\s*,\s*"([^"]*)"'
    )
    grouped: dict[str, list[str]] = {}
    for match in pattern.finditer(text):
        key, label, job, mode = match.groups()
        grouped.setdefault(job or "Other", []).append(
            f"- `{key}` — {label} [{mode}]"
        )
    chunks: list[Chunk] = []
    for job, lines in grouped.items():
        body = "\n".join(lines)
        chunks.append(
            Chunk(path="src/flows.rs", heading=f"Flows: {job}", text=body)
        )
    return chunks


def build_combined(roots: list[str], flows_path: str | None = None) -> KnowledgeIndex | None:
    """Merge chunks from several corpora into one index."""
    chunks: list[Chunk] = []
    for root in roots:
        idx = build_from_root(root)
        if idx is not None:
            chunks.extend(idx.chunks)
    if flows_path:
        chunks.extend(_flows_to_chunks(flows_path))
    if not chunks:
        return None
    return KnowledgeIndex(chunks)


_INDEX: KnowledgeIndex | None = None
_INDEX_BUILT = False
# Guards the one-time build: the GUI thread and a worker thread can both ask
# for the index at the same moment, and building it takes ~0.6 s.
_INDEX_LOCK = threading.Lock()


def candidate_roots() -> list[str]:
    """Where the corpora may live (repo checkout, then install).

    ``operations/`` is the hand-written research corpus. The ``docs/`` tree is
    deliberately not indexed: it is project/marketing documentation (README,
    CHANGELOG, UI notes, translations), not device-repair knowledge, and it
    used to outrank the real operation notes on simple questions.
    """
    here = os.path.dirname(os.path.abspath(__file__))
    repo = os.path.dirname(os.path.dirname(os.path.dirname(here)))
    return [
        os.path.join(repo, "operations"),
        "/usr/share/flashpilot/operations",
    ]


def candidate_flows_path() -> str | None:
    here = os.path.dirname(os.path.abspath(__file__))
    repo = os.path.dirname(os.path.dirname(os.path.dirname(here)))
    for path in (
        os.path.join(repo, "src", "flows.rs"),
        "/usr/share/flashpilot/src/flows.rs",
    ):
        if os.path.isfile(path):
            return path
    return None


def default_index() -> KnowledgeIndex | None:
    """The shared index for this process (built on first use, then cached).

    Thread-safe: concurrent callers wait for one build and then share it, so
    the GUI never pays for a second ~0.6 s index while a worker builds it.
    """
    global _INDEX, _INDEX_BUILT
    if _INDEX_BUILT:  # fast path: already built, no lock needed
        return _INDEX
    with _INDEX_LOCK:
        if not _INDEX_BUILT:  # another thread may have built it while we waited
            _INDEX = build_combined(candidate_roots(), candidate_flows_path())
            _INDEX_BUILT = True
        return _INDEX


def prewarm() -> KnowledgeIndex | None:
    """Build the shared index now, e.g. from a worker before the first question.

    Returns the same object :func:`default_index` will serve; a no-op when the
    index is already cached.
    """
    return default_index()


def reset_default_index() -> None:
    """Drop the cached index (tests, or after an install changes the corpus)."""
    global _INDEX, _INDEX_BUILT
    with _INDEX_LOCK:
        _INDEX, _INDEX_BUILT = None, False
