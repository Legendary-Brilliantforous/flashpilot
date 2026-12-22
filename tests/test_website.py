"""Guard rails for the public website in `website/`.

The site is a static Vite/React build. These checks are cheap file-level
assertions — they never invoke npm, so they run inside the existing pytest
job on any machine with the repository checked out.
"""

from __future__ import annotations

import json
import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
WEBSITE = ROOT / "website"
SRC = WEBSITE / "src"


def _read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


COMMAND_PREFIXES = (
    "sudo ", "cargo ", "npm ", "npx ", "git ", "bash ", "sh ", "cd ", "make ",
    "python", "pip ", "./", "~/", ".venv/", "adb ", "fastboot ",
)


def _looks_like_a_command(value: str) -> bool:
    """Shell commands and paths are not prose and are never translated."""
    if value.startswith(COMMAND_PREFIXES):
        return True
    return " && " in value or "/bin/" in value or " --" in value


@pytest.mark.skipif(not WEBSITE.exists(), reason="website/ is not present")
class TestWebsiteLayout:
    def test_required_files_exist(self) -> None:
        expected = [
            WEBSITE / "package.json",
            WEBSITE / "package-lock.json",
            WEBSITE / "vite.config.ts",
            WEBSITE / "tsconfig.json",
            WEBSITE / "index.html",
            WEBSITE / "README.md",
            SRC / "main.tsx",
            SRC / "App.tsx",
            SRC / "styles" / "tokens.css",
            SRC / "styles" / "global.css",
            SRC / "data" / "site.ts",
            SRC / "data" / "protocols.ts",
        ]
        missing = [str(path.relative_to(ROOT)) for path in expected if not path.exists()]
        assert not missing, f"website is missing: {missing}"

    def test_build_scripts_are_wired(self) -> None:
        package = json.loads(_read(WEBSITE / "package.json"))
        scripts = package.get("scripts", {})
        assert "build" in scripts, "npm run build must exist for CI"
        assert "dev" in scripts
        for dep in ("react", "react-dom", "vite", "typescript", "@vitejs/plugin-react"):
            assert dep in package.get("dependencies", {}) or dep in package.get("devDependencies", {})

    def test_vite_output_is_relative(self) -> None:
        """`base: './'` keeps the build portable across Pages paths and domains."""
        config = _read(WEBSITE / "vite.config.ts")
        assert "base: './'" in config, "vite base must stay relative"

    def test_build_output_is_ignored(self) -> None:
        ignored = _read(ROOT / ".gitignore")
        assert "/website/node_modules/" in ignored
        assert "/website/dist/" in ignored


@pytest.mark.skipif(not WEBSITE.exists(), reason="website/ is not present")
class TestWebsiteContent:
    def test_every_referenced_image_exists(self) -> None:
        data = _read(SRC / "data" / "site.ts")
        referenced = set(re.findall(r"'(img/[^']+)'", data))
        assert referenced, "the site should reference its screenshots"
        for relative in referenced:
            assert (WEBSITE / "public" / relative).exists(), f"missing image {relative}"

    def test_gallery_ships_responsive_webp_variants(self) -> None:
        """The PNG originals are ~260-320 KB; the page must offer lighter
        variants instead of pushing full-size screenshots to phones."""
        data = _read(SRC / "data" / "site.ts")
        for relative in re.findall(r"'(img/[^']+\.png)'", data):
            stem = relative[:-4]
            for width in (640, 1280):
                variant = WEBSITE / "public" / f"{stem}-{width}.webp"
                assert variant.exists(), f"missing {variant.relative_to(ROOT)}"
                assert variant.stat().st_size < (WEBSITE / "public" / relative).stat().st_size / 2

    def test_screenshots_match_the_repo_copies(self) -> None:
        """The site must show the same screenshots the repository documents."""
        data = _read(SRC / "data" / "site.ts")
        for name in ("samsung", "mtk", "spd", "battery"):
            source = ROOT / "docs" / f"{name}.png"
            copy = WEBSITE / "public" / "img" / f"{name}.png"
            assert source.exists(), f"docs/{name}.png is missing"
            assert copy.exists(), f"website copy of {name}.png is missing"
            assert source.read_bytes() == copy.read_bytes(), f"{name}.png is stale"

    def test_site_does_not_claim_a_version(self) -> None:
        """The application version is not settled; the site must not advertise one."""
        data = _read(SRC / "data" / "site.ts")
        assert not re.search(r"\b\d+\.\d+\.\d+\b", data), "the site must not pin an app version"

    def test_protocol_codes_are_grounded_in_the_rust_core(self) -> None:
        """Every quoted packet code must exist in the Rust source it points at."""
        protocols = _read(SRC / "data" / "protocols.ts")
        for code in ("0x64 / 0x00", "0x65 / 0x01", "0x66 / 0x00", "0x67"):
            assert code in protocols, f"Odin code {code} disappeared from the panel"
        for code in ("a0 0a 50 05", "0xfc", "0xd0 and 0xd1", "0xd5"):
            assert code in protocols, f"MTK code {code} disappeared from the panel"
        for code in ("0x01 / 0x02", "0x0b", "0x11"):
            assert code in protocols, f"Sahara code {code} disappeared from the panel"
        for code in ("0x00 then 0x80 / 0x81", "0x07", "0x1a", "0x17"):
            assert code in protocols, f"BSL code {code} disappeared from the panel"

        # The codes must still be present in the Rust core they were taken from.
        rust = ROOT / "src"
        assert "CTRL_SESSION" in _read(rust / "sam_download.rs")
        assert "SYNC_BYTES" in _read(rust / "mtk.rs")
        assert "Hello = 0x1" in _read(rust / "qualcomm" / "sahara.rs")
        assert "BSL_CMD_CONNECT" in _read(rust / "spd.rs")

    def test_theme_tokens_match_the_app(self) -> None:
        """The site palette is the app palette — keep them in step."""
        theme = _read(ROOT / "python" / "gui" / "theme.py")
        tokens = _read(SRC / "styles" / "tokens.css")
        for token in ("bg", "panel", "card", "inset", "border", "text", "dim", "mute", "accent"):
            match = re.search(rf'"{token}":\s*"(#[0-9a-fA-F]+)"', theme)
            assert match, f"theme.py has no {token} token"
            assert match.group(1) in tokens, f"{token} {match.group(1)} is missing from the site"

    def test_crawler_files_are_shipped(self) -> None:
        robots = WEBSITE / "public" / "robots.txt"
        sitemap = WEBSITE / "public" / "sitemap.xml"
        assert robots.exists(), "robots.txt must ship with the site"
        assert sitemap.exists(), "sitemap.xml must ship with the site"
        text = _read(robots)
        assert "User-agent: *" in text
        assert "Allow: /" in text
        assert "Sitemap:" in text

    def test_page_carries_search_metadata(self) -> None:
        html = _read(WEBSITE / "index.html")
        assert '<meta charset="UTF-8" />' in html
        assert 'name="viewport"' in html
        assert 'name="description"' in html
        assert 'property="og:title"' in html
        assert 'property="og:image"' in html
        assert "<title>" in html


@pytest.mark.skipif(not WEBSITE.exists(), reason="website/ is not present")
class TestPagesWorkflow:
    def test_workflow_exists_and_publishes_the_build(self) -> None:
        workflow = ROOT / ".github" / "workflows" / "pages.yml"
        assert workflow.exists(), "the Pages workflow is missing"
        text = _read(workflow)
        assert "actions/upload-pages-artifact" in text
        assert "actions/deploy-pages" in text
        assert "website/dist" in text
        assert "permissions:" in text and "pages: write" in text


@pytest.mark.skipif(not WEBSITE.exists(), reason="website/ is not present")
class TestWebsiteStyling:
    """Unstyled markup used to ship silently: the releases section had no CSS
    at all, so the release date and download size rendered as one run-on
    string. These checks make a missing rule a test failure instead."""

    @staticmethod
    def _css() -> str:
        return "\n".join(
            _read(path)
            for path in (SRC / "styles").glob("*.css")
        )

    @staticmethod
    def _class_names() -> dict[str, list[str]]:
        """className literals per component, static parts only."""
        found: dict[str, list[str]] = {}
        literal = re.compile(r'className\s*=\s*"([^"]*)"')
        template = re.compile(r"className\s*=\s*\{`([^`]*)`\}")
        for path in sorted(SRC.rglob("*.tsx")):
            names: set[str] = set()
            text = _read(path)
            for match in literal.finditer(text):
                names.update(match.group(1).split())
            for match in template.finditer(text):
                # Keep only the static segments of a template literal.
                static = re.sub(r"\$\{[^}]*\}", " ", match.group(1))
                names.update(static.split())
            if names:
                found[str(path.relative_to(WEBSITE))] = sorted(names)
        return found

    def test_every_component_class_has_a_css_rule(self) -> None:
        css = self._css()
        missing: list[str] = []
        for component, names in self._class_names().items():
            for name in names:
                if not name or not re.match(r"^[A-Za-z][\w-]*$", name):
                    continue
                if f".{name}" not in css:
                    missing.append(f"{component}: .{name}")
        assert not missing, "classes without any CSS rule:\n" + "\n".join(missing)

    def test_no_undefined_css_custom_properties(self) -> None:
        css = self._css()
        defined = set(re.findall(r"(--[A-Za-z][\w-]*)\s*:", css))
        # Custom properties may also be set inline from components.
        for path in SRC.rglob("*.tsx"):
            defined.update(re.findall(r"(--[A-Za-z][\w-]*)\s*:", _read(path)))
        used = set(re.findall(r"var\(\s*(--[A-Za-z][\w-]*)", css))
        missing = sorted(used - defined)
        assert not missing, f"undefined custom properties: {missing}"


@pytest.mark.skipif(not WEBSITE.exists(), reason="website/ is not present")
class TestWebsiteI18n:
    CATALOG_DIR = SRC / "i18n"

    def _catalogs(self) -> dict[str, dict]:
        catalogs = {}
        for path in sorted(self.CATALOG_DIR.glob("*.json")):
            pairs = json.loads(_read(path), object_pairs_hook=list)
            keys = [key for key, _ in pairs]
            assert len(keys) == len(set(keys)), f"duplicate keys in {path.name}"
            catalogs[path.stem] = dict(pairs)
        assert catalogs, "no locale catalogs found"
        return catalogs

    def test_catalogs_have_identical_key_sets(self) -> None:
        catalogs = self._catalogs()
        reference = set(catalogs["en"])
        for code, catalog in catalogs.items():
            missing = sorted(reference - set(catalog))
            extra = sorted(set(catalog) - reference)
            assert not missing and not extra, (
                f"{code}: missing {missing[:5]} extra {extra[:5]}"
            )

    def test_literal_translation_keys_exist_in_english(self) -> None:
        english = self._catalogs()["en"]
        used: set[str] = set()
        for path in SRC.rglob("*.tsx"):
            used.update(re.findall(r"\bt\('([^']+)'\)", _read(path)))
        assert used, "no literal t() calls found"
        missing = sorted(key for key in used if key not in english)
        assert not missing, f"t() keys missing from en.json: {missing}"

    def test_language_controls_translate_the_page_not_a_readme(self) -> None:
        """A language control must stay on the site. The footer used to list
        language names that opened docs/<code>/README.md on GitHub, so anyone
        trying to translate the page was thrown out to a README."""
        footer = _read(SRC / "components" / "Footer.tsx")
        block = footer.split('className="footer__langs"', 1)
        assert len(block) == 2, "footer language block not found"
        body = block[1].split("</div>", 1)[0]
        assert "README" not in body, "a language link points at a README"
        assert "LOCALES" in body, "language links must come from LOCALES"
        assert "localeHref" in body, "language links must use the page locale helper"
        assert "DOC_LANGUAGES" not in footer, "DOC_LANGUAGES is not a page switcher"
        # README translations stay reachable, but only as documentation.
        assert "Translated READMEs" in footer

    def test_language_links_keep_the_current_section(self) -> None:
        i18n = _read(SRC / "i18n.ts")
        assert "localeHref" in i18n
        assert "window.location.hash" in i18n, "switching language loses the section"

    def test_content_strings_are_translatable(self) -> None:
        """Prose in site.ts is rendered through t(); if it is not a catalog key
        it silently stays English in every locale."""
        english = self._catalogs()["en"]
        data = _read(SRC / "data" / "site.ts")
        literals = re.findall(r"'([^'\\]*(?:\\.[^'\\]*)*)'", data)
        prose = {
            value
            for value in literals
            if len(value) >= 20
            and len(value.split()) >= 3
            and " " in value
            and not _looks_like_a_command(value)
        }
        missing = sorted(value for value in prose if value not in english)
        assert not missing, "content strings missing from en.json:\n" + "\n".join(
            missing[:10]
        )

    def test_non_english_catalogs_actually_translate(self) -> None:
        """A catalog whose values are all English is not a translation."""
        catalogs = self._catalogs()
        english = catalogs["en"]
        for code, catalog in catalogs.items():
            if code == "en":
                continue
            # Single-word brand/protocol names legitimately stay identical
            # (FlashPilot, GitHub, Sahara, NVRAM, ...). Prose of three words or
            # more must actually be translated.
            untranslated = [
                key
                for key, value in catalog.items()
                if value == english.get(key)
                and len(value.split()) >= 3
                and not _looks_like_a_command(value)
            ]
            assert not untranslated, (
                f"{code}: {len(untranslated)} prose values are still English, "
                f"e.g. {untranslated[:5]}"
            )


@pytest.mark.skipif(not WEBSITE.exists(), reason="website/ is not present")
class TestWebsiteResilience:
    def test_page_has_a_noscript_fallback(self) -> None:
        html = _read(WEBSITE / "index.html")
        assert "<noscript>" in html, "the page is blank without JavaScript"

    def test_commands_are_isolated_from_rtl(self) -> None:
        """In the Arabic build a leading './' would otherwise be flipped to the
        end of the command by the bidi algorithm."""
        for component in ("QuickStart.tsx", "Contribute.tsx", "Releases.tsx"):
            text = _read(SRC / "components" / component)
            for line in text.splitlines():
                if "<code" in line:
                    assert 'dir="ltr"' in line, f"{component}: command without LTR isolation"

    def test_releases_come_from_the_api_with_a_bundled_fallback(self) -> None:
        script = WEBSITE / "scripts" / "fetch-releases.mjs"
        assert script.exists(), "build-time release fetch is missing"
        assert "fetch-releases" in _read(WEBSITE / "scripts" / "build-all.mjs"), (
            "build-all.mjs must refresh release data before building"
        )
        data = _read(SRC / "data" / "site.ts")
        assert "releases.generated.json" in data
        assert "BUNDLED_RELEASES" in data, "offline fallback data was removed"
        # The fetch must never break an offline build.
        assert "exit 0" in _read(script) or "exitCode = 0" in _read(script) or (
            "process.exit(0)" in _read(script)
        ), "fetch-releases must exit 0 on failure"
