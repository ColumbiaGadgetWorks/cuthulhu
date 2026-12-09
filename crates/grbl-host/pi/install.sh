#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Installs cuthulhu-grbld as a service. Run from a folder holding the cuthulhu-grbld binary built
# for this Pi, next to this script's other files. Run it again to upgrade: an existing
# /etc/cuthulhu/grbld.toml is kept.
#
#   sudo ./install.sh
#
# cuthulhu-web is stopped and disabled: only one process can hold the cutter's USB interface.
set -eu
[ "$(id -u)" -eq 0 ] || { echo "Run this with sudo: sudo ./install.sh" >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)

bin="$here/cuthulhu-grbld"
[ -x "$bin" ] || { echo "No cuthulhu-grbld binary next to this script ($bin)." >&2; exit 1; }

# The udev rule is cuthulhu-web's own, shared so both services reach the cutter as the same
# group. Taken from beside this script in a release folder, or from apps/web/pi in a checkout.
rules=""
for candidate in "$here/60-cuthulhu-web.rules" "$here/../../../apps/web/pi/60-cuthulhu-web.rules"; do
  if [ -f "$candidate" ]; then rules="$candidate"; break; fi
done

id cuthulhu >/dev/null 2>&1 || useradd --system --no-create-home --shell /usr/sbin/nologin cuthulhu

if systemctl list-unit-files cuthulhu-web.service >/dev/null 2>&1 &&
   systemctl list-unit-files cuthulhu-web.service | grep -q cuthulhu-web; then
  echo "Stopping and disabling cuthulhu-web (it would hold the cutter's USB)."
  systemctl disable --now cuthulhu-web.service >/dev/null 2>&1 || true
  systemctl disable --now cuthulhu-web-update.path >/dev/null 2>&1 || true
fi

install -m 0755 "$bin" /usr/local/bin/cuthulhu-grbld
install -d -m 0755 /etc/cuthulhu
if [ ! -f /etc/cuthulhu/grbld.toml ]; then
  install -m 0644 "$here/grbld.toml" /etc/cuthulhu/grbld.toml
fi

if [ -n "$rules" ]; then
  install -m 0644 "$rules" /etc/udev/rules.d/60-cuthulhu-web.rules
  udevadm control --reload-rules && udevadm trigger
elif [ ! -f /etc/udev/rules.d/60-cuthulhu-web.rules ]; then
  echo "Warning: 60-cuthulhu-web.rules not found and not installed; the service cannot open the cutter." >&2
fi

install -m 0644 "$here/cuthulhu-grbld.service" /etc/systemd/system/cuthulhu-grbld.service
systemctl daemon-reload
systemctl enable cuthulhu-grbld >/dev/null 2>&1
systemctl restart cuthulhu-grbld

# `restart` returns once the process is spawned; a daemon that exits at once (port taken, bad
# config) shows as not active a moment later.
sleep 3
if ! systemctl is-active --quiet cuthulhu-grbld; then
  echo "cuthulhu-grbld did not stay running. Its log:" >&2
  journalctl -u cuthulhu-grbld -n 20 --no-pager >&2
  exit 1
fi

addr=$(hostname -I 2>/dev/null | awk '{print $1}')
echo
echo "cuthulhu-grbld is running. In LightBurn add a GRBL device, Ethernet/TCP, address ${addr:-<pi-address>}, port 23."
echo "Unplug and replug the cutter if it was already connected."
