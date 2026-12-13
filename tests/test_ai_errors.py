"""Known-cause catalogue grounded in real bridge/ADB error strings."""

from __future__ import annotations

from python.core.ai import errors


def test_matches_the_real_error_strings():
    log = "\n".join(
        [
            "[step] opening USB session",
            "USB error: LIBUSB_ERROR_ACCESS",
            "error: not authorized",
            "checksum mismatch on userdata",
        ]
    )
    hits = errors.match(log, limit=3)
    titles = [cause.title for cause, _line in hits]
    assert "ADB is not authorised on the device" in titles
    assert "Read-back verification did not match" in titles
    assert len(hits) == 3


def test_newest_line_wins():
    log = "\n".join(
        [
            "error: not authorized",
            "[retry] adb authorized",
            "USB error: LIBUSB_ERROR_NO_DEVICE",
        ]
    )
    hits = errors.match(log, limit=1)
    assert hits[0][0].title == "The device was unplugged or reset mid-operation"
    assert "LIBUSB_ERROR_NO_DEVICE" in hits[0][1]


def test_limit_is_respected_and_no_duplicates():
    log = "\n".join(["not authorized"] * 5 + ["checksum mismatch"] * 2)
    hits = errors.match(log, limit=2)
    assert len(hits) == 2
    assert len({cause.title for cause, _ in hits}) == 2


def test_render_includes_why_fix_and_the_matched_line():
    rendered = errors.render("error: checksum mismatch on boot_a")
    assert "Known failure causes" in rendered
    assert "Why:" in rendered and "Fix:" in rendered
    assert "Matched line: error: checksum mismatch on boot_a" in rendered


def test_unmatched_log_renders_nothing():
    assert errors.match("all steps completed") == []
    assert errors.render("all steps completed") == ""


def test_wrong_mode_and_handshake_are_distinct_causes():
    wrong = errors.match("Not in download mode")[0][0].title
    handshake = errors.match("Handshake failed: timeout")[0][0].title
    assert wrong != handshake


def test_unknown_flow_key_is_a_known_cause():
    hits = errors.match("error: unknown flow: frp_adb", limit=5)
    titles = [cause.title for cause, _line in hits]
    assert "The command or flow key does not exist" in titles


def test_firmware_mismatch_is_a_known_cause():
    hits = errors.match("firmware mismatch for SM-S928", limit=5)
    titles = [cause.title for cause, _line in hits]
    assert "The firmware package does not match this device" in titles


def test_frp_screen_lock_cause_is_recognised():
    hits = errors.match("frp is still active", limit=5)
    titles = [cause.title for cause, _line in hits]
    assert "The device screen is locked / FRP protection is active" in titles


def test_usb_permission_cause_is_recognised():
    hits = errors.match("LIBUSB_ERROR_ACCESS: permission denied", limit=5)
    titles = [cause.title for cause, _line in hits]
    assert "The USB device is not accessible (permissions / udev)" in titles


def test_low_power_cause_is_recognised():
    hits = errors.match("battery low voltage during write", limit=5)
    titles = [cause.title for cause, _line in hits]
    assert "Insufficient power for a write" in titles


def test_detection_open_error_permission_denied_is_recognised():
    # The exact line the GUI descriptor dump prints for an unopenable device.
    log = "  Access       : permission denied — no udev rule or plugdev membership for this user"
    hits = errors.match(log, limit=5)
    titles = [cause.title for cause, _line in hits]
    assert "The USB device is not accessible (permissions / udev)" in titles


def test_detection_open_error_busy_is_recognised():
    log = "  Access       : held by another driver (cdc_acm / ModemManager) — try `sudo systemctl stop ModemManager`"
    hits = errors.match(log, limit=5)
    titles = [cause.title for cause, _line in hits]
    assert "Another process (or the kernel driver) holds the USB interface" in titles


def test_setup_check_report_lines_are_recognised():
    # Lines the Rust setup-check report (and the no-device coach) print.
    setup_log = "\n".join(
        [
            "[setup] a device may be connected but not accessible to this user:",
            "- No udev rule for MediaTek devices (VID 0e8d) - BROM/preloader/DA access needs sudo.",
            "The udev rules use GROUP=\"plugdev\" but your user is not in the plugdev group",
        ]
    )
    hits = errors.match(setup_log, limit=3)
    titles = [cause.title for cause, _line in hits]
    assert "The USB device is not accessible (permissions / udev)" in titles


def test_usbmuxd_absent_is_recognised():
    hits = errors.match("usbmuxd-absent: usbmuxd is not running - Apple device detection cannot work", limit=5)
    titles = [cause.title for cause, _line in hits]
    assert "usbmuxd is not running (Apple device support)" in titles


def test_unknown_exploit_type_is_recognised():
    hits = errors.match(
        "unknown exploit type 'dump-preloader': expected mtk_bypass | kamakiri2 | custom | dump_preloader | patch_da",
        limit=5,
    )
    titles = [cause.title for cause, _line in hits]
    assert "The mtk-exploit type name is not one FlashPilot implements" in titles


def test_protected_brom_dump_failure_is_recognised():
    hits = errors.match(
        "no preloader signature found in RAM at 0x200000 (protected BROM refuses the reads)",
        limit=5,
    )
    titles = [cause.title for cause, _line in hits]
    assert "The preloader dump found nothing in RAM" in titles
