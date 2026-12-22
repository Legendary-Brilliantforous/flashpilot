"""Supported FlashPilot languages and deterministic chat control commands.

The interface manifest (``i18n/manifest.json``) is the source of truth for the
supported UI languages. This module mirrors it without importing Qt so the AI
core can enforce the selected answer language and parse language/quit commands
in plain unit tests.
"""

from __future__ import annotations

import re
import unicodedata
from dataclasses import dataclass


@dataclass(frozen=True)
class Language:
    """One supported interface/answer language."""

    code: str
    name: str
    english_name: str


LANGUAGES: tuple[Language, ...] = (
    Language("en", "English", "English"),
    Language("fr", "Français", "French"),
    Language("es", "Español", "Spanish"),
    Language("de", "Deutsch", "German"),
    Language("zh", "简体中文", "Chinese (Simplified)"),
    Language("ru", "Русский", "Russian"),
    Language("pt", "Português", "Portuguese"),
    Language("ja", "日本語", "Japanese"),
    Language("ar", "العربية", "Arabic"),
    Language("hi", "हिन्दी", "Hindi"),
    Language("tr", "Türkçe", "Turkish"),
)

_BY_CODE = {language.code: language for language in LANGUAGES}

# English names, native names, common exonyms and codes accepted after a
# language command. Keys are normalised by :func:`_normalise`.
_LANGUAGE_ALIASES = {
    # English names
    "english": "en",
    "日语": "ja",
    "日語": "ja",
    "русском": "ru",
    "английском": "en",
    "французском": "fr",
    "испанском": "es",
    "немецком": "de",
    "китайском": "zh",
    "португальском": "pt",
    "японском": "ja",
    "арабском": "ar",
    "турецком": "tr",
    "french": "fr",
    "spanish": "es",
    "german": "de",
    "chinese": "zh",
    "simplified chinese": "zh",
    "mandarin": "zh",
    "russian": "ru",
    "portuguese": "pt",
    "japanese": "ja",
    "arabic": "ar",
    "hindi": "hi",
    "turkish": "tr",
    # Native names
    "français": "fr",
    "francais": "fr",
    "español": "es",
    "espanol": "es",
    "deutsch": "de",
    "简体中文": "zh",
    "中文": "zh",
    "汉语": "zh",
    "русский": "ru",
    "português": "pt",
    "portugues": "pt",
    "日本語": "ja",
    "にほんご": "ja",
    "العربية": "ar",
    "हिन्दी": "hi",
    "türkçe": "tr",
    "turkce": "tr",
    # Common exonyms in the supported languages
    "anglais": "en",
    "inglés": "en",
    "ingles": "en",
    "englisch": "en",
    "inglês": "en",
    "английский": "en",
    "الإنجليزية": "en",
    "अंग्रेज़ी": "en",
    "अंग्रेजी": "en",
    "ingilizce": "en",
    "英語": "en",
    "英语": "en",
    "espagnol": "es",
    "alemán": "es",
    "aleman": "es",
    "espagnol": "es",
    "spanisch": "de",
    "espanhol": "pt",
    "испанский": "es",
    "الإسبانية": "es",
    "स्पेनिश": "es",
    "ispanyolca": "es",
    "スペイン語": "es",
    "西班牙语": "es",
    "allemand": "de",
    "alemão": "de",
    "alemao": "de",
    "немецкий": "de",
    "الألمانية": "de",
    "जर्मन": "de",
    "almanca": "de",
    "ドイツ語": "de",
    "德语": "de",
    "chinois": "zh",
    "chino": "zh",
    "chinesisch": "zh",
    "chinês": "zh",
    "китайский": "zh",
    "الصينية": "zh",
    "चीनी": "zh",
    "çince": "zh",
    "中国語": "zh",
    "russe": "ru",
    "ruso": "ru",
    "russisch": "ru",
    "russo": "ru",
    "русский": "ru",
    "الروسية": "ru",
    "रूसी": "ru",
    "rusça": "ru",
    "ロシア語": "ru",
    "俄语": "ru",
    "portugais": "pt",
    "portugués": "pt",
    "portugiesisch": "pt",
    "португальский": "pt",
    "البرتغالية": "pt",
    "पुर्तगाली": "pt",
    "portekizce": "pt",
    "ポルトガル語": "pt",
    "葡萄牙语": "pt",
    "japonais": "ja",
    "japonés": "ja",
    "japonês": "ja",
    "японский": "ja",
    "اليابانية": "ja",
    "जापानी": "ja",
    "japonca": "ja",
    "アラビア語": "ar",
    "arabe": "ar",
    "árabe": "ar",
    "arabisch": "ar",
    "арабский": "ar",
    "अरबी": "ar",
    "arapça": "ar",
    "阿拉伯语": "ar",
    "hindi": "hi",
    "हिंदी": "hi",
    "хинди": "hi",
    "الهندية": "hi",
    "hintçe": "hi",
    "ヒンディー語": "hi",
    "印地语": "hi",
    "turc": "tr",
    "turco": "tr",
    "türkisch": "tr",
    "turc": "tr",
    "турецкий": "tr",
    "التركية": "tr",
    "तुर्की": "tr",
    "トルコ語": "tr",
    "土耳其语": "tr",
    **{language.code: language.code for language in LANGUAGES},
}


def _normalise(text: str) -> str:
    """NFKC + casefold + whitespace collapse, preserving script characters."""
    value = unicodedata.normalize("NFKC", str(text or "")).casefold()
    return re.sub(r"\s+", " ", value).strip(" \t\r\n.,!?;:\"'`")


def resolve_language(value: str) -> Language | None:
    """Resolve a language name, alias or code to a supported language."""
    code = str(value or "").strip().lower().replace("_", "-").split("-")[0]
    if code in _BY_CODE:
        return _BY_CODE[code]
    key = _normalise(value)
    if key in _LANGUAGE_ALIASES:
        return _BY_CODE[_LANGUAGE_ALIASES[key]]
    return None


def language_for(code: str) -> Language:
    """Return the supported language for *code*, defaulting to English."""
    return resolve_language(code) or _BY_CODE["en"]


def supported_names() -> str:
    """Native names of every supported language, comma-separated."""
    return ", ".join(language.name for language in LANGUAGES)


def answer_language_rule(language: str = "en") -> str:
    """Explicit answer-language rule for the advisor system prompt.

    The selected UI language is authoritative; the model must not auto-detect
    a language from the question, logs, history or retrieved notes.
    """
    chosen = language_for(language)
    return (
        "Selected answer language (set by the user in the FlashPilot "
        f"interface): {chosen.english_name} ({chosen.name}, code {chosen.code}).\n"
        f"Always write the entire final answer in {chosen.english_name} "
        f"({chosen.name}), even when the question, console tail, history or "
        "documents are written in another language. Do not auto-detect or "
        "switch the answer language. The application handles requests to change "
        "the selected language and to quit; after a language change, subsequent "
        "answers use the newly selected language."
    )


@dataclass(frozen=True)
class ControlCommand:
    """A deterministic chat housekeeping command (never a device action)."""

    kind: str  # "language" | "language_unsupported" | "language_missing" | "quit"
    value: str = ""


_LANGUAGE_LIST_RE = re.compile(
    r"^(?:please[,\s]+)?(?:"
    r"(?:what|which)\s+(?:interface\s+|ui\s+)?(?:languages?|langs?)\b.*"
    r"|(?:list|show)\s+(?:the\s+)?(?:supported\s+|available\s+)?languages?\b.*"
    r"|(?:supported|available)\s+languages?"
    r"|languages?"
    r"|(?:quelles?|quels?)\s+langues?\b.*"
    r"|(?:qué|que|cuales)\s+idiomas?\b.*"
    r"|welche\s+sprachen\b.*"
    r"|(?:quais|que)\s+idiomas?\b.*"
    r"|(?:какие|какой)\s+язык(?:и|ов)?\b.*"
    r"|(?:支持|哪些|什么).*语言.*"
    r"|(?:どの|どんな).*言語.*"
    r"|(?:ما|أي).*اللغات.*"
    r"|(?:कौन|किन).*भाषाएँ.*"
    r"|hangi\s+diller\b.*"
    r")\s*[?.!。！？]*$",
    re.IGNORECASE,
)

# Localised clear language-change phrases in the supported interface
# languages. Targets are still resolved through the alias table, so an
# ordinary device question containing a mode name never becomes a command
# unless its target is a supported language.
_LANGUAGE_COMMANDS_LOCALIZED: tuple[tuple[re.Pattern[str], bool], ...] = (
    # French
    (re.compile(
        r"^(?:change|changer|changez|modifie|modifier|modifiez|passe|passer|"
        r"passez|mets|mettre|mettez)\s+"
        r"(?:la\s+)?langue\s+(?:en|vers|à|a)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:change|changer|changez|passe|passer|passez|mets|mettre|mettez)\s+(?:en|vers)\s+"
        r"(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^(?:réponds|reponds|répondez|repondez|répondre|repondre|parle|parler|"
        r"parlez|écris|ecris|écrire|ecrire|écrivez|ecrivez)\s+(?:moi\s+)?"
        r"(?:en|dans)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:utilise|utiliser|utilisez)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^(?:la\s+)?langue\s*[:=]\s*(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    # Spanish
    (re.compile(
        r"^(?:cambia|cambiar|cambie|pon|poner|ponga|selecciona|seleccionar|"
        r"seleccione|ajusta|ajustar|ajuste)\s+"
        r"(?:el\s+|la\s+)?idioma\s+(?:a|en|hacia)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:cambia|cambiar|cambie)\s+(?:a|en)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^(?:responde|responder|responda|habla|hablar|hable|escribe|escribir|"
        r"escriba)\s+(?:en|usando)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:usa|usar|use)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^(?:el\s+)?idioma\s*[:=]\s*(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    # German
    (re.compile(
        r"^(?:ändere|andere|änder|aendere|ändert|wechsle|wechseln|wechselt|stelle|"
        r"stellen|stellt|setze|setzen|setzt)\s+"
        r"(?:die\s+)?sprache\s+(?:auf|zu|in)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:ändere|andere|ändert|wechsle|wechseln|wechselt|stelle|stellen|stellt)\s+"
        r"(?:auf|zu|in)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^(?:antworte|antworten|antwortet|sprich|sprechen|sprecht|schreibe|"
        r"schreiben|schreibt)\s+(?:auf|in)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:benutze|benutzen|benutzt|verwende|verwenden|verwendet|nutze|nutzen)\s+"
        r"(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^(?:die\s+)?sprache\s*[:=]\s*(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    # Portuguese
    (re.compile(
        r"^(?:muda|mudar|mude|troca|trocar|troque|altera|alterar|altere|"
        r"seleciona|selecionar|selecione)\s+"
        r"(?:o\s+)?idioma\s+(?:para|em|a)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:muda|mudar|mude|troca|trocar|troque)\s+(?:para|em)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^(?:responde|responder|responda|fala|falar|fale|escreve|escrever|"
        r"escreva)\s+(?:em|usando)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:usa|usar|use|utiliza|utilizar|utilize)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^(?:o\s+)?idioma\s*[:=]\s*(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    # Russian
    (re.compile(
        r"^(?:измени|изменить|измените|смени|сменить|смените|переключи|"
        r"переключить|переключите|выбери|выбрать|выберите)\s+"
        r"язык\s+(?:на|в)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:переключи|переключить|переключите|смени|сменить|смените)\s+(?:на|в)\s+"
        r"(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^(?:отвечай|отвечайте|ответить|говори|говорите|говорить|пиши|пишите|"
        r"писать)\s+(?:на|в)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:используй|используйте|использовать)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^язык\s*[:=]\s*(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    # Chinese
    (re.compile(
        r"^(?:把|将)?语言(?:切换|改|设置|调整)?(?:成|为|到)\s*"
        r"(?P<target>.+?)\s*[?.!。！？]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:用|使用)(?P<target>.+?)(?:回答|回复|交流)\s*[?.!。！？]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^语言\s*[:：=]\s*(?P<target>.+?)\s*[?.!。！？]*$",
        re.IGNORECASE,
    ), True),
    # Japanese
    (re.compile(
        r"^言語を\s*(?P<target>.+?)\s*に(?:変更|切り替え|変えて|して).*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?P<target>.+?)\s*で(?:答えて|回答して|話して).*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^言語\s*[:：=]\s*(?P<target>.+?)\s*$",
        re.IGNORECASE,
    ), True),
    # Arabic
    (re.compile(
        r"^(?:غير|غيّر|تغيير|بدّل|بدل)\s+اللغة\s+(?:إلى|الى|ل)\s*"
        r"(?P<target>.+?)\s*[?.!،]*$",
    ), True),
    (re.compile(
        r"^(?:أجب|اجب|تحدث|تحدثي|اكتب|اكتبي)\s+"
        r"(?:باللغة|بـ|ب)\s*(?P<target>.+?)\s*[?.!،]*$",
    ), True),
    (re.compile(
        r"^(?:استخدم|استعملي|استعمل)\s+(?P<target>.+?)\s*[?.!،]*$",
    ), False),
    (re.compile(
        r"^اللغة\s*[:：=]\s*(?P<target>.+?)\s*[?.!،]*$",
    ), True),
    # Hindi
    (re.compile(
        r"^भाषा\s+(?P<target>.+?)\s+(?:में\s+)?(?:बदलें|बदलो|करें|करो|सेट\s+करें)\s*[?.!।]*$",
    ), True),
    (re.compile(
        r"^(?P<target>.+?)\s+में\s+(?:जवाब\s+दें|उत्तर\s+दें|बात\s+करें)\s*[?.!।]*$",
    ), True),
    (re.compile(
        r"^(?:उपयोग\s+करें|इस्तेमाल\s+करें)\s+(?P<target>.+?)\s*[?.!।]*$",
    ), False),
    (re.compile(
        r"^भाषा\s*[:：=]\s*(?P<target>.+?)\s*[?.!।]*$",
    ), True),
    # Turkish
    (re.compile(
        r"^(?:dili|dilini)\s+(?P<target>.+?)\s*(?:olarak\s+)?(?:değiştir|değiştirin|yap|yapın|ayarla|ayarlayın)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?P<target>.+?)\s+dilinde\s+(?:cevap\s+ver|cevapla|yanıtla|konuş)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
    (re.compile(
        r"^(?:kullan|kullanın)\s+(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), False),
    (re.compile(
        r"^dil\s*[:=]\s*(?P<target>.+?)\s*[?.!]*$",
        re.IGNORECASE,
    ), True),
)

# (pattern, strict): strict patterns explicitly mention language/answer
# language, so an unknown target gets an honest "unsupported language" reply.
# Loose patterns ("switch to X", "use X") are only commands when X resolves to
# a supported language, so ordinary device questions are never hijacked.
_LANGUAGE_COMMANDS: tuple[tuple[re.Pattern[str], bool], ...] = (
    (
        re.compile(
            r"^(?:please[,\s]+)?(?:can\s+you\s+|could\s+you\s+|would\s+you\s+)?"
            r"(?:change|switch|set|select)\s+(?:the\s+)?"
            r"(?:(?:app|application|ui|interface|flashpilot|assistant|advisor|"
            r"answer|reply|response)\s+)?language\b\s*"
            r"(?:to|into|as|to\s+be|=|:)?\s*(?P<target>.*?)\s*[?.!]*$",
            re.IGNORECASE,
        ),
        True,
    ),
    (
        re.compile(
            r"^(?:please[,\s]+)?(?:can\s+you\s+|could\s+you\s+|would\s+you\s+)?"
            r"(?:change|switch|set|select)\s+(?:the\s+)?"
            r"(?:(?:app|application|ui|interface|language)\s+)?"
            r"(?:to|into)\s+(?P<target>.+?)\s*[?.!]*$",
            re.IGNORECASE,
        ),
        False,
    ),
    (
        re.compile(
            r"^(?:please[,\s]+)?(?:can\s+you\s+|could\s+you\s+|would\s+you\s+)?"
            r"(?:answer|reply|respond|speak|talk|write|continue)\s+"
            r"(?:to\s+me\s+)?(?:in|using)\s+(?P<target>.+?)\s*[?.!]*$",
            re.IGNORECASE,
        ),
        True,
    ),
    (
        re.compile(
            r"^(?:please[,\s]+)?(?:can\s+you\s+|could\s+you\s+)?"
            r"(?:use|speak|write\s+in)\s+(?P<target>.+?)\s*[?.!]*$",
            re.IGNORECASE,
        ),
        False,
    ),
    (
        re.compile(
            r"^(?:please[,\s]+)?(?:language|lang)\s*[:=]\s*(?P<target>.+?)\s*[?.!]*$",
            re.IGNORECASE,
        ),
        True,
    ),
) + _LANGUAGE_COMMANDS_LOCALIZED

_QUIT_RE = re.compile(
    r"^(?:please[,\s]+)?(?:(?:can\s+you|could\s+you|would\s+you)\s+)?(?:"
    r"(?:quit|exit)(?:\s+(?:the\s+)?(?:flashpilot"
    r"(?:\s+app(?:lication)?)?|app(?:lication)?|program|window))?"
    r"|(?:close|shut\s*down|terminate|kill)\s+(?:the\s+)?(?:flashpilot"
    r"(?:\s+app(?:lication)?)?|app(?:lication)?|program|window)"
    r")(?:\s+(?:now|please))?\s*[?.!]*$",
    re.IGNORECASE,
)

# Clear quit phrases in the supported languages (exact normalised matches).
_QUIT_PHRASES = frozenset(
    _normalise(phrase)
    for phrase in (
        "quit",
        "exit",
        "close app",
        "close the app",
        "close flashpilot",
        "close the application",
        "quitter",
        "fermer l'application",
        "quitter flashpilot",
        "salir",
        "cerrar la aplicación",
        "cerrar la aplicacion",
        "salir de flashpilot",
        "beenden",
        "anwendung schließen",
        "flashpilot beenden",
        "sair",
        "fechar o aplicativo",
        "fechar o aplicativo",
        "fechar flashpilot",
        "выход",
        "выйти",
        "закрыть приложение",
        "закрыть flashpilot",
        "خروج",
        "إنهاء",
        "إغلاق التطبيق",
        "बाहर निकलें",
        "ऐप बंद करें",
        "退出",
        "关闭应用",
        "关闭 flashpilot",
        "終了",
        "アプリを終了",
        "終了して",
        "çık",
        "çıkış",
        "uygulamayı kapat",
        "flashpilot'u kapat",
    )
)


def _clean_target(target: str) -> str:
    """Strip filler words around a language target ("the Arabic language")."""
    value = str(target or "").strip(" \t\r\n.,!?;:\"'`،。！？।")
    previous = None
    while value != previous:
        previous = value
        value = re.sub(r"^(?:please[,\s]+)", "", value, flags=re.IGNORECASE)
        value = re.sub(
            r"^(?:the\s+|le\s+|la\s+|les\s+|l'|el\s+|la\s+|los\s+|las\s+|"
            r"die\s+|der\s+|das\s+|o\s+|a\s+|os\s+|as\s+|"
            r"اللغة\s+|باللغة\s+|भाषा\s+)",
            "",
            value,
            flags=re.IGNORECASE,
        )
        value = re.sub(r"\s+(?:please|now)$", "", value, flags=re.IGNORECASE)
        value = re.sub(
            r"\s+(?:language|lang|langue|idioma|sprache|язык|语言|言語|اللغة|भाषा|dil)$",
            "",
            value,
            flags=re.IGNORECASE,
        )
        value = value.strip(" \t\r\n.,!?;:\"'`،。！？।")
    return value


def _is_quit_command(text: str) -> bool:
    if _QUIT_RE.match(text):
        return True
    normalised = _normalise(text)
    if normalised.startswith("please "):
        normalised = normalised[len("please ") :].strip()
    return normalised in _QUIT_PHRASES


def parse_control_command(text: str) -> ControlCommand | None:
    """Parse a language-change or quit command from a chat turn.

    Returns ``None`` for everything else (including device questions that
    merely mention languages or closing things).
    """
    raw = str(text or "").strip()
    if not raw:
        return None
    if _is_quit_command(raw):
        return ControlCommand("quit")
    if _LANGUAGE_LIST_RE.match(raw):
        return ControlCommand("language_missing")

    for pattern, strict in _LANGUAGE_COMMANDS:
        match = pattern.match(raw)
        if match is None:
            continue
        raw_target = match.group("target") or ""
        target = _clean_target(raw_target)
        if not target:
            if strict:
                return ControlCommand("language_missing")
            continue
        language = resolve_language(target)
        if language is not None:
            return ControlCommand("language", language.code)
        if strict:
            # "change the language of my phone" is a phone question, not a
            # request to change FlashPilot's own interface language.
            if re.match(r"^(?:of|on|in)\b", target, re.IGNORECASE):
                return None
            safe = re.sub(r"\s+", " ", target)[:80]
            return ControlCommand("language_unsupported", safe)
        return None
    return None
