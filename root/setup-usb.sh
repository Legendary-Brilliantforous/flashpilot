#!/usr/bin/env bash
set -euo pipefail
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Install every bundled vendor rule (Samsung, MediaTek, UNISOC, Qualcomm, Rockchip).
for rule in "$DIR"/60-*.rules; do
  sudo install -m 0644 "$rule" "/etc/udev/rules.d/$(basename "$rule")"
done
sudo udevadm control --reload-rules
sudo udevadm trigger
echo "USB rules installed. Replug the phone in Download Mode."

# Kernel serial drivers: qcserial/option attach the ttyUSB ports (and
# cdc_acm the ttyACM port) that `flashpilot-bridge serial-list` reports.
# A missing driver means no serial rows for that device family.
for drv in qcserial option cdc_acm; do
  if lsmod | grep -qw "$drv"; then
    echo "kernel driver loaded: $drv"
  elif grep -qw "$drv" "/proc/modules" 2>/dev/null; then
    echo "kernel driver loaded: $drv"
  else
    # Built-in drivers never appear in lsmod; only nag when it is modular
    # and absent, which we cannot distinguish here — so keep this advisory.
    echo "NOTE: kernel driver '$drv' not in lsmod (fine if built-in; otherwise: sudo modprobe $drv)"
  fi
done

# ModemManager grabs CDC-ACM/option ports as candidate modems and holds
# them busy for its probe window. The installed rules already tag every
# FlashPilot VID with ID_MM_DEVICE_IGNORE / ID_MM_PORT_IGNORE, so MM should
# leave those ports alone. This check is ADVICE ONLY: system services are
# never stopped or masked without the explicit --allow-mm-mask opt-in.
if systemctl is-active ModemManager >/dev/null 2>&1; then
  echo "WARNING: ModemManager is running; it may hold serial ports busy for its probe window."
  echo "         The installed rules tag FlashPilot VIDs with ID_MM_*_IGNORE, which normally prevents this."
  echo "         If a port is still stolen: sudo systemctl stop ModemManager (temporary, until reboot)."
  if [[ "${1:-}" == "--allow-mm-mask" ]]; then
    sudo systemctl stop ModemManager
    sudo systemctl mask ModemManager
    echo "ModemManager stopped and masked (--allow-mm-mask). Re-enable with: sudo systemctl unmask ModemManager"
  else
    echo "         To disable it permanently, re-run with --allow-mm-mask (explicit opt-in)."
  fi
fi
