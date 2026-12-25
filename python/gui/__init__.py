"""FlashPilot GUI package — 6-file split (app shell, pages, devices,
theme, animations, toast). Single entry: FlashPilotWindow.

Keep this module import-light: importing a submodule such as
``python.gui.i18n`` or ``python.gui.theme`` must not eagerly pull in
``qt_app``, the whole page tree, or optional Qt modules such as
``QtMultimedia``. ``FlashPilotWindow`` / ``FrpWindow`` are resolved lazily
when accessed.
"""
__all__ = ["FlashPilotWindow", "FrpWindow"]


def __getattr__(name):
    if name in __all__:
        from . import qt_app

        return getattr(qt_app, name)
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


def __dir__():
    return sorted(list(globals()) + __all__)
