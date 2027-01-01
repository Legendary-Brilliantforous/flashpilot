"""Import isolation guards for the GUI package.

Importing lightweight helpers (translations, theme tokens, flow metadata)
must not pull in ``qt_app``, the whole page tree, or optional Qt modules
such as ``QtMultimedia`` (which dlopens ``libpulse`` and other audio libs).
Likewise ``qt_app`` itself must import without requiring QtMultimedia;
only the advisor's voice-recording path loads it lazily.
"""
import subprocess
import sys
import textwrap


def _run_import_probe(code):
    proc = subprocess.run(
        [sys.executable, "-c", textwrap.dedent(code)],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert proc.returncode == 0, proc.stderr
    return proc.stdout


def test_lightweight_gui_imports_do_not_load_qt_app_or_multimedia():
    _run_import_probe(
        """
        import sys
        import python.gui
        import python.gui.i18n
        import python.gui.theme
        import python.gui.flow_meta
        assert "python.gui.qt_app" not in sys.modules
        assert "PyQt6.QtMultimedia" not in sys.modules
        """
    )


def test_qt_app_import_does_not_load_qtmultimedia():
    _run_import_probe(
        """
        import sys
        import python.gui.qt_app
        assert "PyQt6.QtMultimedia" not in sys.modules
        """
    )
