#!/usr/bin/env bash
set -euo pipefail
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Install every bundled vendor rule (Samsung, MediaTek, UNISOC, Rockchip).
for rule in "$DIR"/60-*.rules; do
  sudo install -m 0644 "$rule" "/etc/udev/rules.d/$(basename "$rule")"
done
sudo udevadm control --reload-rules
sudo udevadm trigger
echo "USB rules installed. Replug the phone in Download Mode."
