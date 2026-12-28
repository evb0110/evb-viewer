#!/bin/bash
# A private X display, D-Bus and accessibility bus for the installed reader.
set -euo pipefail
[[ $RUNNER_ENVIRONMENT == github-hosted && $RUNNER_OS == Linux && $EVB_INSTALLED_UPDATE_CHECK == true && $EUID != 0 ]]
sudo -n apt-get update -q
sudo -n apt-get install -yq xvfb xauth openbox dbus-x11 at-spi2-core python3-gi gir1.2-atspi-2.0 xdotool x11-utils \
    mesa-vulkan-drivers libglib2.0-bin xdg-desktop-portal xdg-desktop-portal-gtk pkexec policykit-1 libpng-dev libxcb1-dev
export XDG_RUNTIME_DIR
XDG_RUNTIME_DIR=$(mktemp -d "$RUNNER_TEMP/desktop-XXXXXXXX")
export XDG_SESSION_TYPE=x11
exec dbus-run-session -- xvfb-run -a -s '-screen 0 1440x960x24' bash -euc '
  dbus-send --session --print-reply --dest=org.a11y.Bus /org/a11y/bus org.freedesktop.DBus.Properties.Set string:org.a11y.Status string:IsEnabled variant:boolean:true
  openbox >"$XDG_RUNTIME_DIR/openbox.log" 2>&1 &
  exec "$@"
' bash "$@"
