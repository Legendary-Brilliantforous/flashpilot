"""Vendor / hub page-builder mixins for :class:`python.gui.qt_app.FlashPilotWindow`.

Split out mechanically from ``qt_app``: each mixin owns one page's builder
methods so the window class stays a thin shell. Bodies are unchanged.

``devices`` is re-exported here so the ``from . import devices`` local import
inside the moved Samsung builders keeps resolving against the package.
"""
from .. import devices  # noqa: F401
from .ai import AiPageMixin
from ._shared import FlowRenderMixin
from .firmware_hub import FirmwareHubPageMixin
from .general import GeneralPageMixin
from .mtk import MtkPageMixin
from .qc import QcPageMixin
from .quick import QuickPageMixin
from .samsung import SamsungPageMixin
from .settings import SettingsPageMixin
from .spd import SpdPageMixin

__all__ = [
    "AiPageMixin",
    "FlowRenderMixin",
    "FirmwareHubPageMixin",
    "GeneralPageMixin",
    "MtkPageMixin",
    "QcPageMixin",
    "QuickPageMixin",
    "SamsungPageMixin",
    "SettingsPageMixin",
    "SpdPageMixin",
]
