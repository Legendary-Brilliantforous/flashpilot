"""The FlashPilot Assistant — local, text-based, knowledge-grounded.

This is the assistant layer *behind* the LLM chat advisor: a text-based
assistant that reads FlashPilot's own knowledge base and answers from it.

It is built on the same BM25-lite :class:`~python.core.ai.retrieval.KnowledgeIndex`
used by the advisor, but over the *combined* corpus — operation notes, docs and
the flow registry (``src/flows.rs``) — so it understands every FlashPilot flow,
job, mode, document and repo text we have.

It is error-aware: pass a console tail (from the live window, an attached file or
a pasted failure) and the assistant grounds the answer in the known failure
causes the tail actually matches, alongside the retrieved notes.

It is device-aware: the selected device (ADB status, model, transport, mode) can
be folded into the answer, so "is the ADB connected?" gets a grounded reply.

It is command-aware: flow keys mentioned in a question are resolved against the
real registry, so near-miss commands ("frp_adb") are corrected to the real key
("adb_frp") instead of being answered blindly.

It is meta-aware: greetings, farewells, capability questions and off-topic turns
are recognised directly (small talk) instead of falling through to an empty
retrieval, so casual conversation and clearly-off-domain questions get a proper
reply.

Today it is deliberately text-based and read-only: it retrieves and answers
from the corpus, citing sources. The roadmap (per the Advisor design) is for it
to grow into the local assistant that eventually debugs problems, flashes and
removes locks — but it must never execute anything, and it must never invent
commands that do not exist.

Nothing here calls an LLM and nothing here executes a flow.
"""

from __future__ import annotations

import re
from dataclasses import dataclass, field
from typing import Callable

from . import errors, guard, languages
from .retrieval import KnowledgeIndex

# Snake_case identifiers are how FlashPilot names its flows (``adb_frp``,
# ``frp_browser``, ``mtk_frp``, ``odin_flash_tar`` …); kebab-case variants
# (``adb-frp``) normalize onto the same shape.
_FLOW_KEY_RE = re.compile(r"\b[a-z][a-z0-9]*(?:[_\-][a-z0-9]+)+\b")

# Tokens that switch the assistant into "explain the failure / check the
# connection" mode, where live device context is relevant.
_CONTEXT_TOKENS = (
    "adb",
    "connect",
    "device",
    "transport",
    "mode",
    "unauthor",
    "permission",
    "usb",
    "fastboot",
    "udev",
    "plugdev",
    "modemmanager",
    "usbmuxd",
    "lock",
)

# Small-talk / meta-intent detection. The local assistant answers from
# FlashPilot's knowledge base; before retrieving we recognise greetings,
# farewells, capability questions and off-topic turns so the conversation
# flows instead of falling through to a bare "no answer".
_GREETING_RE = re.compile(
    r"^(?:hi+|hello+|hey+|heya+|hiya|yo|hola|bonjour|namaste|greetings|howdy|"
    r"sup|hai|guten|moin|shalom|good (?:morning|afternoon|evening))\b[\s!.,?]*$",
    re.IGNORECASE,
)
_GREETING_PREFIX_RE = re.compile(
    r"^(?:hi+|hello+|hey+|heya+|hiya|yo|hola|bonjour|namaste|greetings|howdy|"
    r"sup|hai|guten|moin|shalom|good (?:morning|afternoon|evening))\b",
    re.IGNORECASE,
)
_GREETING_TAILS = {
    "there",
    "flashpilot",
    "fp",
    "you",
    "friend",
    "buddy",
    "mate",
    "assistant",
    "advisor",
}
_FAREWELL_RE = re.compile(
    r"^(?:thanks|thank you|thank you so much|ty|bye+|goodbye|see you|later|"
    r"got it|ok+|okay|cool|great)[\s!.,?]*$",
    re.IGNORECASE,
)
_CAPABILITY_RE = re.compile(
    r"\b(who are you|what can you do|what can i ask|what do you (?:know|do)|"
    r"your (?:abilities|capabilities|features)|what are your (?:abilities|features)"
    r")\b|^\s*help(?:\s+me)?\s*[?.!]*\s*$",
    re.IGNORECASE,
)
# Live device-status questions are deliberately full-turn matches. Restricting
# the shape keeps procedures ("how do I flash a connected device?") on the
# normal knowledge-retrieval path instead of hijacking them with probe data.
_DEVICE_STATUS_RE = re.compile(
    r"^(?:"
    r"(?:which|what)(?:\s+usb)?\s+(?:device|phone)\s+is\s+"
    r"(?:connected|plugged\s+in)|"
    r"is\s+(?:(?:a|any|my)\s+)?(?:device|phone)\s+"
    r"(?:connected|plugged\s+in)|"
    r"is\s+anything\s+connected|"
    r"(?:what\s+is|what's)\s+(?:connected|plugged\s+in)|"
    r"(?:which|what)\s+mode\s+is\s+my\s+(?:device|phone)\s+in|"
    r"what\s+(?:device|phone)\s+do\s+i\s+have|"
    r"connected\s+devices?|"
    r"device\s+status|"
    r"check\s+my\s+device"
    r")$",
    re.IGNORECASE,
)
_FLASHPILOT_TOPIC_RE = re.compile(
    r"flash|firmware|odin|pit|scatter|qualcomm|mediatek|mtk|brom|bootloader|"
    r"android|adb|fastboot|frp|unlock|wipe|reset|battery|network|usb|reboot|"
    r"baseband|modem|carrier|flashing|boot|remove|repair|flow|"
    r"\bedl\b|\bemergency[\s_\-]+download\b|\b9008\b|\bqcom\b|"
    r"\bfirehose\b|\bprogrammer\b|\bsamsung\b|\bdownload[\s_\-]+mode\b|"
    r"\bspreadtrum\b|\bunisoc\b|\bspd\b|\bbsl\b|\brockchip\b|"
    r"\brk(?:\d+[a-z0-9]*)?\b|\bpreloader\b|\bda\b|\bpac\b|\bvbmeta\b|"
    r"\bboot[\s_\-]+image\b|\bemmc\b|\bufs\b|\bnv[\s_\-]+data\b|"
    r"\bqcn\b|\bimei\b|"
    r"\bdevices?\b|\bphones?\b|\bconsole\b|\blogs?\b|\berrors?\b|"
    r"\bfail(?:ed|ure|s|ing)?\b|\boperations?\b|\bdiagnos\w*|\bdebug\w*|"
    r"\bpartitions?\b|\brecovery\b|\broms?\b|\broot\b|\bmagisk\b|\btwrp\b|"
    r"\bdrivers?\b|\bcables?\b|\bports?\b|\bconnect\w*|\bdetect\w*|"
    r"\bbrick\w*|\bstuck\b|\bscreen\b|\block\b|\binstall\w*|\bupdate\w*|"
    r"\bota\b|\bbackup\w*|\brestore\w*|\bsim\b",
    re.IGNORECASE,
)
# Troubleshooting turns ("why did the last operation fail?", the Diagnose
# button's prompt) must use the console tail and device snapshot even when the
# wording has no protocol keyword of its own.
_DIAGNOSE_RE = re.compile(
    r"\bdiagnos\w*|\bdebug\b|"
    r"\b(?:what|why)\b.{0,40}\b(?:fail\w*|went\s+wrong|broke|error\w*)\b|"
    r"\bexplain\b.{0,60}\b(?:fail\w*|error\w*|console|log|tail)\b|"
    r"\blast\s+(?:operation|failure|error|flow|run)\b|"
    r"\bconsole\s+tail\b|\berror\s+log\b",
    re.IGNORECASE,
)
# "How do I flash this device?" turns get an actionable answer that names the
# device's current mode and the real FlashPilot flows rather than a doc dump.
_FLASH_GUIDE_RE = re.compile(
    r"\bhow\s+(?:do\s+i|can\s+i|to|would\s+i)\s+(?:re)?flash\b|"
    r"\b(?:re)?flash\s+(?:this|my|the)\s+(?:device|phone|tablet|mobile)\b|"
    r"\b(?:re)?flash\s+(?:firmware|stock\s+rom|rom)\b|"
    r"\binstall\s+(?:stock\s+)?firmware\b|\breflash\b",
    re.IGNORECASE,
)

_GREETING_ANSWER = (
    "Hey — I'm the FlashPilot Assistant. I answer from FlashPilot's knowledge "
    "base on Android firmware flashing and repair: bootloaders, FRP and "
    "screen-lock removal, firmware packages, backups and console diagnostics.\n\n"
    "Ask me something like \"how do I remove FRP with ADB?\" or paste a console "
    "error and I'll help you debug it."
)

_FAREWELL_ANSWER = (
    "Bye — I'm the FlashPilot Assistant. Ask me about FlashPilot flashing, FRP "
    "or lock removal anytime."
)

_CAPABILITY_ANSWER = (
    "I can answer from FlashPilot's knowledge base about:\n"
    "- Android firmware flashing (Odin, MediaTek BROM/DA, Qualcomm EDL, UNISOC "
    "BSL, fastboot)\n"
    "- FRP removal and screen-lock / MDM removal methods\n"
    "- Bootloader modes, USB/ADB authorization and interface-claim problems\n"
    "- Reading device identity and interpreting FlashPilot console output\n"
    "- Firmware packages (AP/BL/CP/CSC, scatter, PIT, PAC)\n\n"
    "I stay read-only: I never execute flows, and you press the buttons."
)

_OFF_TOPIC_ANSWER = (
    "I'm the FlashPilot Assistant — I only answer questions about Android "
    "firmware flashing and repair (bootloaders, FRP/screen-lock removal, "
    "firmware packages, backups, console diagnostics).\n\n"
    "I don't have knowledge about that. Ask me something FlashPilot-related, "
    "or paste a device console error and I'll explain the likely cause and fix."
)

# Deterministic housekeeping commands handled locally in both the Assistant
# and the Advisor (never sent to a provider and never a device operation).
_LANGUAGE_CHANGED_SOURCE = (
    "Language changed to {language}. Answers will now be in {language}."
)
_LANGUAGE_UNSUPPORTED_SOURCE = (
    "{language} is not a supported FlashPilot language. "
    "Supported languages: {languages}."
)
_LANGUAGE_SUPPORTED_LIST_SOURCE = (
    "FlashPilot supports these languages: {languages}. "
    "Ask me to change language to one of them."
)
_QUIT_CONFIRM_SOURCE = "Closing FlashPilot now. Goodbye."
_QUIT_BLOCKED_SOURCE = (
    "An operation is still running. Finish or stop it before closing FlashPilot."
)

# Additional user-visible English source strings (the i18n catalog keys).
# The command-correction message is a *template*: the wrong token and the
# correct key are filled in after translation. The device-context and
# console-error labels are translated individually, then the live data is
# appended.
_COMMAND_CORRECTION_SOURCE = (
    "Command correction: `{token}` is not a FlashPilot flow key — "
    "the right key is `{key}`."
)

_DEVICE_CONTEXT_PREFIX = "Device context: "

_DEVICE_CONTEXT_PART_SOURCES = {
    "adb": "ADB status: ",
    "model": "Model: ",
    "brand": "Brand: ",
    "chip": "Chip: ",
    "engine": "Engine: ",
    "transport": "Transport: ",
    "mode": "Mode: ",
    "device_type": "Form factor: ",
    "android": "Android: ",
    "build": "Build: ",
}

# Live USB probe answers. The probe is performed by the GUI; this module only
# formats the resulting plain dictionaries. Values are inserted *after*
# translation so translators can reorder each sentence without renaming the
# placeholders.
_DEVICE_STATUS_NONE_SOURCE = (
    "No device is connected right now. The USB bus was checked."
)
_DEVICE_STATUS_CONNECTED_SOURCE = (
    "{model} is connected. Mode: {mode}. Serial: {serial}. "
    "Identity source: {source}."
)
_DEVICE_STATUS_MODEL_UNKNOWN_SOURCE = (
    "A device is connected. Mode: {mode}. The actual device/model cannot be "
    "determined automatically from this mode. Use the \"Read Device Info\" "
    "action in FlashPilot for a deeper read."
)
_DEVICE_STATUS_PROBE_ERROR_SOURCE = "The device check failed: {reason}"
_DEVICE_STATUS_MULTI_SOURCE = "Device check results:\n{devices}"
_DEVICE_STATUS_ANDROID_SOURCE = " Android version: {android}."
_DEVICE_STATUS_BUILD_SOURCE = " Build: {build}."

# Troubleshooting / flash-guidance sources. Placeholders are filled after
# translation so translators can reorder whole sentences safely.
_DIAGNOSE_NO_TAIL_SOURCE = (
    "The console tail is empty, so there is no failure output to diagnose yet. "
    "Run the operation that failed, then try again — or paste the exact error "
    "line here."
)
_DIAGNOSE_NO_PATTERN_SOURCE = (
    "I checked the recent console tail and found no known FlashPilot failure "
    "pattern. Most recent lines:\n{tail}\n\n"
    "If the real error line is not shown above, paste it here and I will "
    "explain it."
)
_FLASH_GUIDE_NO_DEVICE_SOURCE = (
    "No device is selected yet — run Detect first. FlashPilot's Flash Firmware "
    "flows by mode (back up first):"
)
_FLASH_GUIDE_ADB_SOURCE = (
    "The selected device ({model}) is in ADB mode, which cannot flash firmware. "
    "Reboot it into its download mode — Samsung: Download mode (Odin); "
    "MediaTek: preloader/BROM; Qualcomm: EDL (9008); UNISOC: BSL — then use "
    "the matching Flash Firmware flow:"
)
_FLASH_GUIDE_MODE_SOURCE = (
    "The selected device ({model}) is in {mode} mode. Use the Flash Firmware "
    "flow that matches this mode, and back up first:"
)
_FLASH_GUIDE_NO_FLOWS_SOURCE = (
    "Open the Flash Firmware job in FlashPilot for this device and follow its "
    "on-screen steps."
)
_DEVICE_IDENTITY_SOURCE_LABELS = {
    "adb": "ADB",
    "usb": "USB descriptor",
    "mode": "the mode's device-info read",
}

_ERROR_WHY_SOURCE = "Why: "
_ERROR_FIX_SOURCE = "Fix: "
_ERROR_RISK_SOURCE = "Risk: "
_ERROR_MATCHED_SOURCE = "Matched: "

# Framing templates for retrieved / console pieces: the data (chunk path,
# chunk heading, console cause title) is filled in after translation.
_CHUNK_FRAME_SOURCE = "[{path} · {heading}]"
_CONSOLE_FRAME_SOURCE = "[console · {title}]"

#: Names of module-level constants holding user-visible English sources.
#: ``scripts/i18n_extract.py`` reads this list (by AST, without importing this
#: package) so the catalogs stay in sync with core strings that have no Qt
#: ``tr()`` call. Every string the GUI can show must be listed here.
TRANSLATABLE_CONSTANTS: tuple[str, ...] = (
    "_GREETING_ANSWER",
    "_FAREWELL_ANSWER",
    "_CAPABILITY_ANSWER",
    "_OFF_TOPIC_ANSWER",
    "_COMMAND_CORRECTION_SOURCE",
    "_DEVICE_CONTEXT_PREFIX",
    "_DEVICE_CONTEXT_PART_SOURCES",
    "_DEVICE_STATUS_NONE_SOURCE",
    "_DEVICE_STATUS_CONNECTED_SOURCE",
    "_DEVICE_STATUS_MODEL_UNKNOWN_SOURCE",
    "_DEVICE_STATUS_PROBE_ERROR_SOURCE",
    "_DEVICE_STATUS_MULTI_SOURCE",
    "_DEVICE_STATUS_ANDROID_SOURCE",
    "_DEVICE_STATUS_BUILD_SOURCE",
    "_DIAGNOSE_NO_TAIL_SOURCE",
    "_DIAGNOSE_NO_PATTERN_SOURCE",
    "_FLASH_GUIDE_NO_DEVICE_SOURCE",
    "_FLASH_GUIDE_ADB_SOURCE",
    "_FLASH_GUIDE_MODE_SOURCE",
    "_FLASH_GUIDE_NO_FLOWS_SOURCE",
    "_DEVICE_IDENTITY_SOURCE_LABELS",
    "_LANGUAGE_CHANGED_SOURCE",
    "_LANGUAGE_UNSUPPORTED_SOURCE",
    "_LANGUAGE_SUPPORTED_LIST_SOURCE",
    "_QUIT_CONFIRM_SOURCE",
    "_QUIT_BLOCKED_SOURCE",
    "_ERROR_WHY_SOURCE",
    "_ERROR_FIX_SOURCE",
    "_ERROR_RISK_SOURCE",
    "_ERROR_MATCHED_SOURCE",
    "_CHUNK_FRAME_SOURCE",
    "_CONSOLE_FRAME_SOURCE",
)

_SMALL_TALK_INTENTS = ("greeting", "farewell", "capability", "off_topic")
_ANSWERS = {
    "greeting": _GREETING_ANSWER,
    "farewell": _FAREWELL_ANSWER,
    "capability": _CAPABILITY_ANSWER,
    "off_topic": _OFF_TOPIC_ANSWER,
}

# Protocol labels are stable display values, like the existing live device
# context's transport value, rather than prose that needs translation.
_DEVICE_MODE_LABELS = {
    "adb": "ADB",
    "download": "Download",
    "download mode": "Download",
    "odin": "Download",
    "samsung download": "Download",
    "samsung download mode": "Download",
    "samsung odin": "Download",
    "brom": "BROM",
    "mtk brom": "BROM",
    "mediatek brom": "BROM",
    "samsung brom": "BROM",
    "edl": "EDL",
    "qcom edl": "EDL",
    "qualcomm edl": "EDL",
    "fastboot": "Fastboot",
    "bsl": "BSL",
    "spd": "BSL",
    "spd bsl": "BSL",
    "unisoc": "BSL",
    "unisoc bsl": "BSL",
    "spreadtrum": "BSL",
    "spreadtrum bsl": "BSL",
    "mtp": "MTP",
}
_DEVICE_IDENTITY_SOURCE_ALIASES = {
    "adb": "adb",
    "usb": "usb",
    "descriptor": "usb",
    "usb descriptor": "usb",
    "usb descriptor read": "usb",
    "mode": "mode",
    "mode info": "mode",
    "mode device info": "mode",
    "device info": "mode",
    "mode device info read": "mode",
    "the mode's device info read": "mode",
    "mtk download info": "mode",
    "download mode info": "mode",
}


def _probe_text(value: object) -> str:
    """Return a probe value as single-line text suitable for one device row."""
    return re.sub(r"\s+", " ", str(value or "").strip())


def _probe_mode(probe: dict) -> str:
    """Friendly protocol label for a probe, without guessing a missing mode."""
    value = _probe_text(probe.get("transport") or probe.get("engine"))
    if not value:
        return "—"
    normalized = re.sub(r"[\s_\-]+", " ", value.casefold()).strip()
    return _DEVICE_MODE_LABELS.get(normalized, value)


DEFAULT_TOP_K = 4
DEFAULT_MAX_ANSWER_CHARS = 2400


@dataclass
class AssistantAnswer:
    """A retrieved, source-cited answer from the FlashPilot Assistant."""

    question: str
    answer: str
    sources: list[str] = field(default_factory=list)
    confidence: float = 0.0
    complete: bool = True
    corrections: list[str] = field(default_factory=list)
    # Deterministic housekeeping action for the GUI to apply on the GUI thread
    # (e.g. {"type": "set_language", "language": "ar"} or {"type": "quit"}).
    action: dict | None = None


class FlashPilotAssistant:
    """Text-based assistant over FlashPilot's full knowledge base."""

    def __init__(
        self,
        index: KnowledgeIndex | None = None,
        top_k: int = DEFAULT_TOP_K,
        max_answer_chars: int = DEFAULT_MAX_ANSWER_CHARS,
        flows: list[dict] | None = None,
        translate: Callable[[str], str] | None = None,
    ):
        self.index = index
        self.top_k = max(1, int(top_k))
        self.max_answer_chars = max(1, int(max_answer_chars))
        self.flows = list(flows or [])
        # Optional translator (e.g. the GUI's ``tr``): a callable mapping an
        # English source string to its translation. ``None`` keeps the
        # assistant's English strings verbatim.
        self.translate = translate

    @classmethod
    def from_default(
        cls,
        flows: list[dict] | None = None,
        translate: Callable[[str], str] | None = None,
    ) -> "FlashPilotAssistant":
        """Build the assistant over the shared default corpus index."""
        from . import retrieval

        return cls(index=retrieval.default_index(), flows=flows, translate=translate)

    # ------------------------------------------------------------------
    # Translation hook
    # ------------------------------------------------------------------
    def _tr(self, text: str) -> str:
        """Translate *text* through the injected translator, if any.

        With no translator the English source is returned unchanged, so the
        default (offline, English) behaviour is byte-identical to before.
        """
        if self.translate is not None:
            return self.translate(text)
        return text

    # ------------------------------------------------------------------
    # Flow awareness — flow-key retrieval + command correction
    # ------------------------------------------------------------------
    def _flow_key_mentions(self, question: str) -> list[str]:
        """Normalized flow keys mentioned in *question*, in order of appearance."""
        found: list[str] = []
        for match in _FLOW_KEY_RE.finditer(question or ""):
            token = re.sub(r"[^a-z0-9]+", "_", match.group(0).lower()).strip("_")
            if token and token not in found:
                found.append(token)
        return found

    def _resolve_flow(self, token: str, flows: list[dict] | None) -> tuple[dict | None, bool]:
        """Resolve a mentioned flow token against the real registry.

        Returns ``(flow, corrected)`` — *corrected* is True when the token did
        not match a real key but fuzzy-matched a flow label (the user used a
        wrong command; we are correcting them).
        """
        norm = re.sub(r"[^a-z0-9]+", "_", str(token).strip().lower()).strip("_")
        registry = [f for f in (flows if flows is not None else self.flows) or [] if isinstance(f, dict)]
        best: dict | None = None
        best_score = 0
        for flow in registry:
            key = str(flow.get("key") or "")
            if not key:
                continue
            if key.strip().lower().replace("-", "_") == norm:
                return flow, False
            label = str(flow.get("label") or "").lower()
            score = sum(1 for word in norm.split("_") if len(word) > 2 and word in label)
            if score > best_score:
                best, best_score = flow, score
        if best is None or best_score <= 0:
            return None, False
        return best, True

    def _flow_context(
        self, question: str, flows: list[dict] | None, top_k: int
    ) -> tuple[list[tuple], list[str]]:
        """Flow-key hits for the question plus any command corrections."""
        hits: list[tuple] = []
        corrections: list[str] = []
        if self.index is None:
            return hits, corrections
        tokens = self._flow_key_mentions(question)
        if not tokens:
            return hits, corrections
        seen: set = set()
        for token in tokens:
            flow, corrected = self._resolve_flow(token, flows)
            if corrected and flow is not None:
                corrections.append(
                    self._tr(_COMMAND_CORRECTION_SOURCE).format(
                        token=token, key=flow.get("key")
                    )
                )
            for chunk, score in self.index.search(token, k=top_k):
                if chunk in seen:
                    continue
                seen.add(chunk)
                hits.append((chunk, score))
        return hits, corrections

    # ------------------------------------------------------------------
    # Device context
    # ------------------------------------------------------------------
    def _device_context(self, device: dict | None) -> str:
        """One-line redacted device context (ADB status, model, mode …)."""
        if not device:
            return ""
        parts: list[str] = []
        adb = str(device.get("adb") or "").strip()
        if adb:
            parts.append(self._tr(_DEVICE_CONTEXT_PART_SOURCES["adb"]) + adb)
        for key in (
            "model", "brand", "chip", "engine",
            "transport", "mode", "device_type", "android", "build",
        ):
            value = str(device.get(key) or "").strip()
            if value:
                parts.append(self._tr(_DEVICE_CONTEXT_PART_SOURCES[key]) + value)
        if not parts:
            return ""
        return self._tr(_DEVICE_CONTEXT_PREFIX) + " · ".join(
            guard.redact(p) for p in parts
        )

    def _needs_context(self, question: str, error_hits: list) -> bool:
        """Does this question / failure call for live device context?"""
        if error_hits:
            return True
        q = (question or "").lower()
        return any(token in q for token in _CONTEXT_TOKENS)

    # ------------------------------------------------------------------
    # Small talk / off-topic intent
    # ------------------------------------------------------------------
    def _is_greeting(self, question: str) -> bool:
        """True for casual greetings (\"hi\", \"hey\", \"good morning\", …)."""
        q = re.sub(r"^[\s!.,?]+|[\s!.,?]+$", "", (question or "").strip())
        m = _GREETING_PREFIX_RE.match(q)
        if not m:
            return False
        tail = q[m.end() :].strip().lower()
        return tail == "" or tail in _GREETING_TAILS

    def _is_farewell(self, question: str) -> bool:
        """True for casual closers / acknowledgements (\"thanks\", \"bye\", …)."""
        return bool(_FAREWELL_RE.fullmatch((question or "").strip()))

    def _is_capability_question(self, question: str) -> bool:
        """True for \"what can you do?\" / \"who are you?\" / \"help\" style turns."""
        return bool(_CAPABILITY_RE.search((question or "").strip()))

    def _is_device_status_question(self, question: str) -> bool:
        """True only for a direct question about the currently attached device."""
        normalized = re.sub(r"\s+", " ", (question or "").strip().lower())
        normalized = normalized.rstrip(" ?.!").strip()
        return bool(_DEVICE_STATUS_RE.fullmatch(normalized))

    def _is_off_topic(self, question: str, flow_tokens: list[str], error_hits: list) -> bool:
        """Heuristic domain gate: is this question about FlashPilot at all?

        Flow-key mentions and console-error hits always count as on-topic
        (the user is clearly inside the domain); otherwise the question must
        carry at least one FlashPilot domain keyword.
        """
        if flow_tokens or error_hits:
            return False
        return not _FLASHPILOT_TOPIC_RE.search(question or "")

    def _small_talk(self, question: str, answer: str) -> AssistantAnswer:
        """Build a small-talk / meta answer (greeting, farewell, capability, off-topic)."""
        return AssistantAnswer(
            question=question,
            answer=self._tr(answer),
            sources=[],
            confidence=0.0,
            complete=True,
        )

    def _control_answer(
        self, question: str, *, allow_quit: bool = True
    ) -> AssistantAnswer:
        """Answer a language-change or quit command deterministically."""
        control = languages.parse_control_command(question)
        if control is None:
            return AssistantAnswer(
                question=question, answer="", complete=False
            )
        action = None
        if control.kind == "quit":
            if not allow_quit:
                text = self._tr(_QUIT_BLOCKED_SOURCE)
            else:
                text = self._tr(_QUIT_CONFIRM_SOURCE)
                action = {"type": "quit"}
        elif control.kind == "language":
            chosen = languages.language_for(control.value)
            text = self._tr(_LANGUAGE_CHANGED_SOURCE).format(language=chosen.name)
            action = {
                "type": "set_language",
                "language": chosen.code,
                "language_name": chosen.name,
            }
        elif control.kind == "language_unsupported":
            text = self._tr(_LANGUAGE_UNSUPPORTED_SOURCE).format(
                language=guard.redact(control.value),
                languages=languages.supported_names(),
            )
        else:  # language_missing / supported-language listing
            text = self._tr(_LANGUAGE_SUPPORTED_LIST_SOURCE).format(
                languages=languages.supported_names()
            )
        return AssistantAnswer(
            question=question,
            answer=text,
            sources=[],
            confidence=0.0,
            complete=True,
            action=action,
        )

    def _is_diagnose_question(self, question: str, error_hits: list) -> bool:
        """True for troubleshooting turns that should explain the console tail."""
        text = question or ""
        if _DIAGNOSE_RE.search(text):
            return True
        if error_hits and re.search(
            r"\b(?:why|explain|what happened|cause)\b", text, re.IGNORECASE
        ):
            return True
        return False

    def _is_flash_guide_question(self, question: str) -> bool:
        """True for "how do I flash this device?" style turns."""
        return bool(_FLASH_GUIDE_RE.search(question or ""))

    def intent(self, question: str, log_tail: str = "") -> str:
        """Classify a user turn for the local assistant.

        Returns one of ``"empty"``, ``"greeting"``, ``"farewell"``,
        ``"capability"``, ``"device_status"``, ``"diagnose"``,
        ``"flash_guide"``, ``"off_topic"`` or ``"knowledge"`` (fall through to
        corpus retrieval). Small-talk / meta turns and live-status questions
        never need the index.
        """
        question = (question or "").strip()
        if not question:
            return "empty"
        control = languages.parse_control_command(question)
        if control is not None:
            return "quit" if control.kind == "quit" else "language"
        if self._is_greeting(question):
            return "greeting"
        if self._is_farewell(question):
            return "farewell"
        if self._is_capability_question(question):
            return "capability"
        if self._is_device_status_question(question):
            return "device_status"
        flow_tokens = self._flow_key_mentions(question)
        error_hits = errors.match(log_tail, limit=6) if log_tail else []
        if self._is_diagnose_question(question, error_hits):
            return "diagnose"
        if not flow_tokens and self._is_flash_guide_question(question):
            return "flash_guide"
        if self._is_off_topic(question, flow_tokens, error_hits):
            return "off_topic"
        return "knowledge"

    # ------------------------------------------------------------------
    # Troubleshooting and flash guidance
    # ------------------------------------------------------------------
    def _error_piece(self, cause, line: str) -> str:
        """Render one matched console cause with its why/fix/risk text."""
        piece = (
            f"{self._tr(_CONSOLE_FRAME_SOURCE).format(title=cause.title)}\n"
            f"{self._tr(_ERROR_WHY_SOURCE)}{cause.why}\n"
            f"{self._tr(_ERROR_FIX_SOURCE)}{cause.fix}"
        )
        if cause.risk:
            piece = f"{piece}\n{self._tr(_ERROR_RISK_SOURCE)}{cause.risk}"
        if line:
            piece = f"{piece}\n{self._tr(_ERROR_MATCHED_SOURCE)}{line}"
        return piece

    def _diagnose_answer(
        self,
        question: str,
        log_tail: str,
        device: dict | None,
        flows: list[dict] | None,
        history: list[str] | None,
    ) -> AssistantAnswer:
        """Explain the console tail (and selected device) without dumping docs.

        Known failure patterns win; when none match, the answer honestly shows
        the most recent console lines instead of refusing or inventing a cause.
        """
        error_hits = errors.match(log_tail, limit=6) if log_tail else []
        sections: list[str] = []
        sources: list[str] = []
        device_context = self._device_context(device)
        if device_context:
            sections.append(device_context)
        if error_hits:
            for cause, line in error_hits:
                sections.append(self._error_piece(cause, line))
        else:
            lines = [ln for ln in str(log_tail or "").splitlines() if ln.strip()]
            if lines:
                tail = guard.redact("\n".join(lines[-8:]))
                if len(tail) > 1200:
                    tail = tail[-1200:]
                sections.append(
                    self._tr(_DIAGNOSE_NO_PATTERN_SOURCE).format(tail=tail)
                )
            else:
                sections.append(self._tr(_DIAGNOSE_NO_TAIL_SOURCE))

        used = sum(len(part) for part in sections)
        corrections: list[str] = []
        if self.index is not None and error_hits:
            hits = list(self.index.search(question, k=self.top_k))
            for prior in (history or [])[-5:]:
                for chunk, score in self.index.search(prior, k=self.top_k):
                    if all(chunk != existing for existing, _s in hits):
                        hits.append((chunk, score))
            flow_hits, corrections = self._flow_context(question, flows, self.top_k)
            for chunk, score in flow_hits:
                if all(chunk != existing for existing, _s in hits):
                    hits.append((chunk, score))
            for chunk, _score in self._relevant_hits(hits):
                piece = (
                    f"{self._tr(_CHUNK_FRAME_SOURCE).format(path=chunk.path, heading=chunk.heading)}\n"
                    f"{chunk.text.strip()}"
                )
                if used + len(piece) > self.max_answer_chars:
                    continue
                sections.append(piece)
                used += len(piece)
                if chunk.path not in sources:
                    sources.append(chunk.path)
        if corrections:
            sections = corrections + sections
        answer = "\n\n".join(part for part in sections if part).strip()
        return AssistantAnswer(
            question=question,
            answer=answer,
            sources=sources,
            confidence=0.0,
            complete=bool(answer),
            corrections=list(corrections),
        )

    def _flash_guide_answer(
        self,
        question: str,
        device: dict | None,
        flows: list[dict] | None,
    ) -> AssistantAnswer:
        """Answer "how do I flash this device?" with its mode and real flows."""
        device = device or {}
        model = str(device.get("model") or device.get("brand") or "").strip()
        model = guard.redact(model) or "—"
        mode_raw = str(device.get("mode") or device.get("transport") or "").strip()
        normalized = re.sub(r"[\s_\-]+", " ", mode_raw.casefold()).strip()
        mode = _DEVICE_MODE_LABELS.get(normalized, mode_raw)
        if not mode_raw:
            intro = self._tr(_FLASH_GUIDE_NO_DEVICE_SOURCE)
        elif mode.casefold() == "adb":
            intro = self._tr(_FLASH_GUIDE_ADB_SOURCE).format(model=model)
        else:
            intro = self._tr(_FLASH_GUIDE_MODE_SOURCE).format(model=model, mode=mode)
        registry = flows if flows is not None else self.flows
        rows: list[str] = []
        for flow in registry or []:
            if not isinstance(flow, dict):
                continue
            if "flash" not in str(flow.get("job") or "").lower():
                continue
            key = str(flow.get("key") or "").strip()
            if not key:
                continue
            label = str(flow.get("label") or key).strip()
            flow_mode = str(flow.get("mode") or "").strip()
            line = f"- `{key}` — {label}"
            if flow_mode:
                line += f" [{flow_mode}]"
            rows.append(line)
        body = "\n".join(rows[:12]) if rows else self._tr(_FLASH_GUIDE_NO_FLOWS_SOURCE)
        answer = f"{intro}\n\n{body}"
        return AssistantAnswer(
            question=question,
            answer=answer,
            sources=[],
            confidence=0.0,
            complete=True,
        )

    def _relevant_hits(self, hits: list[tuple]) -> list[tuple]:
        """Drop tail chunks whose score is far below the best match."""
        if not hits:
            return []
        best = max(score for _chunk, score in hits)
        floor = best * 0.3
        return [(chunk, score) for chunk, score in hits if score >= floor]

    def device_status_answer(self, probes: list[dict], *, now: str = "") -> str:
        """Answer a live-status question from read-only probe result dicts.

        The caller owns all USB work. ``now`` is an optional probe timestamp for
        callers that track one; the answer itself only reports the supplied
        snapshot, so formatting remains deterministic and has no clock dependency.
        """
        if not probes:
            return self._tr(_DEVICE_STATUS_NONE_SOURCE)

        lines: list[str] = []
        for probe in probes:
            error = _probe_text(probe.get("error"))
            if error:
                reason = guard.redact(error)
                if len(reason) > 180:
                    reason = reason[:177].rstrip() + "..."
                lines.append(
                    self._tr(_DEVICE_STATUS_PROBE_ERROR_SOURCE).format(reason=reason)
                )
                continue

            mode = _probe_mode(probe)
            if not probe.get("model_known"):
                lines.append(
                    self._tr(_DEVICE_STATUS_MODEL_UNKNOWN_SOURCE).format(mode=mode)
                )
                continue

            brand = _probe_text(probe.get("brand"))
            model_name = _probe_text(probe.get("model"))
            model = model_name or brand or "—"
            if brand and model_name:
                normalized_brand = re.sub(r"[\s_\-]+", "", brand).casefold()
                normalized_model = re.sub(r"[\s_\-]+", "", model_name).casefold()
                if normalized_brand and not normalized_model.startswith(normalized_brand):
                    model = f"{brand} {model_name}"
            serial = guard.mask_serial(_probe_text(probe.get("serial")))

            identity = _probe_text(probe.get("identity_source"))
            normalized_identity = re.sub(
                r"[\s_\-]+", " ", identity.casefold()
            ).strip()
            identity_key = _DEVICE_IDENTITY_SOURCE_ALIASES.get(normalized_identity)
            if identity_key is not None:
                source = self._tr(_DEVICE_IDENTITY_SOURCE_LABELS[identity_key])
            else:
                source = guard.redact(identity) or "—"

            line = self._tr(_DEVICE_STATUS_CONNECTED_SOURCE).format(
                model=model,
                mode=mode,
                serial=serial,
                source=source,
            )
            android = _probe_text(probe.get("android"))
            if android:
                line += self._tr(_DEVICE_STATUS_ANDROID_SOURCE).format(android=android)
            build = _probe_text(probe.get("build"))
            if build:
                line += self._tr(_DEVICE_STATUS_BUILD_SOURCE).format(build=build)
            lines.append(line)

        if len(lines) == 1:
            return lines[0]
        devices = "\n".join(f"- {line}" for line in lines)
        return self._tr(_DEVICE_STATUS_MULTI_SOURCE).format(devices=devices)

    # ------------------------------------------------------------------
    # Answering
    # ------------------------------------------------------------------
    def ask(
        self,
        question: str,
        *,
        log_tail: str = "",
        device: dict | None = None,
        flows: list[dict] | None = None,
        history: list[str] | None = None,
        probes: list[dict] | None = None,
        allow_quit: bool = True,
    ) -> AssistantAnswer:
        """Retrieve and return a text answer for *question*.

        *log_tail* (console output) grounds the answer in matched known causes;
        *device* (live device state) is folded in when relevant;
        *flows* (the flow registry) enables command correction;
        *history* (prior user questions, oldest last) gives follow-up turns
        context ("what about the bootloader?" after "how do I remove FRP?").
        *probes* is an optional, already-collected live device snapshot used only
        for a ``device_status`` turn; this method never starts a probe itself.

        Returns an :class:`AssistantAnswer` with the retrieved text (or an
        explicit "not complete" marker when nothing could be retrieved). The
        answer is assembled from the best-matching knowledge-base chunks, plus
        any flow chunks named by flow keys in the question, plus any failure
        causes matched in the console tail. It cites its sources and may carry
        command corrections.
        """
        question = (question or "").strip()
        if not question:
            return AssistantAnswer(
                question=question, answer="", sources=[], confidence=0.0, complete=False
            )

        turn_intent = self.intent(question, log_tail=log_tail)
        if turn_intent in ("language", "quit"):
            return self._control_answer(question, allow_quit=allow_quit)
        if turn_intent in _SMALL_TALK_INTENTS:
            return self._small_talk(question, _ANSWERS[turn_intent])
        if turn_intent == "device_status" and probes is not None:
            return AssistantAnswer(
                question=question,
                answer=self.device_status_answer(probes),
                sources=[],
                confidence=0.0,
                complete=True,
            )
        if turn_intent == "flash_guide":
            return self._flash_guide_answer(question, device, flows)
        if turn_intent == "diagnose":
            return self._diagnose_answer(question, log_tail, device, flows, history)
        if self.index is None:
            return AssistantAnswer(
                question=question, answer="", sources=[], confidence=0.0, complete=False
            )

        error_hits = errors.match(log_tail, limit=6) if log_tail else []
        hits = list(self.index.search(question, k=self.top_k))
        # Conversation context: rank prior turns' knowledge alongside the
        # current question so follow-ups ("what about the bootloader?") resolve
        # against what was already discussed.
        for prior in (history or [])[-5:]:
            for chunk, score in self.index.search(prior, k=self.top_k):
                if any(existing == chunk for existing, _score in hits):
                    continue
                hits.append((chunk, score))
        flow_hits, corrections = self._flow_context(question, flows, self.top_k)
        for chunk, score in flow_hits:
            if any(existing == chunk for existing, _score in hits):
                continue
            hits.append((chunk, score))
        hits = self._relevant_hits(hits)
        sections: list[str] = []
        if corrections:
            sections.extend(corrections)
        device_context = ""
        if self._needs_context(question, error_hits):
            device_context = self._device_context(device)
            if device_context:
                sections.insert(0, device_context)
        used = 0
        sources: list[str] = []
        for chunk, score in hits:
            frame = self._tr(_CHUNK_FRAME_SOURCE).format(
                path=chunk.path, heading=chunk.heading
            )
            piece = f"{frame}\n{chunk.text.strip()}"
            if used + len(piece) > self.max_answer_chars:
                continue
            sections.append(piece)
            used += len(piece)
            if chunk.path not in sources:
                sources.append(chunk.path)
        for cause, line in error_hits:
            frame = self._tr(_CONSOLE_FRAME_SOURCE).format(title=cause.title)
            piece = (
                f"{frame}\n"
                f"{self._tr(_ERROR_WHY_SOURCE)}{cause.why}\n"
                f"{self._tr(_ERROR_FIX_SOURCE)}{cause.fix}"
            )
            if cause.risk:
                piece = f"{piece}\n{self._tr(_ERROR_RISK_SOURCE)}{cause.risk}"
            if line:
                piece = f"{piece}\n{self._tr(_ERROR_MATCHED_SOURCE)}{line}"
            if used + len(piece) > self.max_answer_chars:
                break
            sections.append(piece)
            used += len(piece)
        answer = "\n\n".join(sections).strip()
        confidence = sum(score for _chunk, score in hits) / len(hits) if hits else 0.0
        return AssistantAnswer(
            question=question,
            answer=answer,
            sources=sources,
            confidence=confidence,
            complete=bool(answer),
            corrections=list(corrections),
        )
