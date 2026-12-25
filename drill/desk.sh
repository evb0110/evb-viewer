#!/bin/bash
# A disposable desktop session: own D-Bus, accessibility bus and Xvfb. Usage: desk.sh COMMAND...
set -euo pipefail
export DISPLAY=${DRILL_DISPLAY:-:77} XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/tmp/xdg-$(id -u)} XDG_SESSION_TYPE=x11
mkdir -p "$XDG_RUNTIME_DIR"; chmod 700 "$XDG_RUNTIME_DIR"
if ! xdpyinfo >/dev/null 2>&1; then
  setsid Xvfb "$DISPLAY" -screen 0 1440x960x24 >/tmp/xvfb.log 2>&1 &
  for _ in $(seq 50); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.1; done
fi
if [ ! -s "$XDG_RUNTIME_DIR/drill-bus" ] || ! DBUS_SESSION_BUS_ADDRESS=$(cat "$XDG_RUNTIME_DIR/drill-bus") dbus-send --session --dest=org.freedesktop.DBus / org.freedesktop.DBus.Peer.Ping 2>/dev/null; then
  dbus-daemon --session --fork --print-address=1 > "$XDG_RUNTIME_DIR/drill-bus"
  export DBUS_SESSION_BUS_ADDRESS=$(cat "$XDG_RUNTIME_DIR/drill-bus")
  dbus-send --session --print-reply --dest=org.a11y.Bus /org/a11y/bus org.freedesktop.DBus.Properties.Set string:org.a11y.Status string:IsEnabled variant:boolean:true >/dev/null || echo 'no accessibility bus' >&2
  setsid openbox >/tmp/openbox.log 2>&1 &
fi
export DBUS_SESSION_BUS_ADDRESS=$(cat "$XDG_RUNTIME_DIR/drill-bus")
exec "$@"
