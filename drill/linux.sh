#!/bin/bash
# The Linux drill on a disposable machine with sudo. linux.sh SCENARIO...   Needs $OLD_DEB, $NEW_DEB, $OUT.
# 0.1.637 has no updater on Linux, so the user's step is installing the new package by hand.
set -uo pipefail
[ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] || [ -f /.dockerenv ] || { echo "only on a disposable machine"; exit 1; }
export HOME=${DRILL_HOME:-$HOME/drill-home}; mkdir -p "$HOME/.config" "$HOME/.local/state" "$OUT"
export EVB_USAGE_PING_DISABLED=1; unset XDG_CONFIG_HOME XDG_STATE_HOME; HERE=$PWD
DOCS=$HOME/docs; SNAP=$HOME/snap; PROFILE="$HOME/.config/EVB Viewer"; STORE=$HOME/.local/state/evb-viewer-state; S=$OUT
desk() { "$HERE/drill/desk.sh" "$@" 2> >(grep -v -e dbind-WARNING -e '^$' >&2); }
say() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*" | tee -a "$OUT/summary.txt"; }
version() { dpkg-query -W -f '${Version} ${Status}' evb-viewer 2>/dev/null || echo none; }
stop() { pkill -9 -f '/opt/EVB Viewer/'; pkill -9 -x evb-viewer; sleep 1; }
install() { sudo DEBIAN_FRONTEND=noninteractive apt-get install -y --allow-downgrades "$1" >"$S/apt.log" 2>&1 || sudo dpkg -i "$1" >>"$S/apt.log" 2>&1; }
start_old() { (cd "$HOME"; desk evb-viewer --remote-debugging-address=127.0.0.1 --remote-debugging-port=9333 >>"$S/app.log" 2>&1 &); for _ in $(seq 100); do curl -s 127.0.0.1:9333/json/list | grep -q 'evb-viewer://' && { sleep 5; return 0; }; sleep .3; done; say "FAIL 0.1.637 did not open a window"; return 1; }
start_native() { (cd "$HOME"; desk evb-viewer >>"$S/app.log" 2>&1 &); for _ in $(seq 60); do desk wmctrl -l 2>/dev/null | grep -q . && break; sleep .3; done; sleep 6; desk wmctrl -l | grep -q . || { say "FAIL native shows no window"; return 1; }; }
old() { desk node --import tsx drill/old.ts "$1" "$S" "$DOCS" 2>&1 | tee -a "$S/old.txt"; return "${PIPESTATUS[0]}"; }
native() { desk python3 -I drill/native.py "$S" "$DOCS" "$@" 2>&1 | tee -a "$S/native.txt"; }
snapshot() { rm -rf "$SNAP"; mkdir -p "$SNAP"; node drill/facts.mjs save "$SNAP/facts.json" "$PROFILE" "$STORE" "$DOCS"; cp -a "$PROFILE" "$SNAP/profile"; cp -a "$STORE" "$SNAP/store"; cp -a "$DOCS" "$SNAP/docs"; }
restore() { stop; rm -rf "$PROFILE" "$STORE" "$DOCS"; cp -a "$SNAP/profile" "$PROFILE"; cp -a "$SNAP/store" "$STORE"; cp -a "$SNAP/docs" "$DOCS"; node drill/facts.mjs rebind "$SNAP/facts.json" "$STORE"; }
sums() { (cd "$1" && find . -type f -exec sha256sum {} + | sort); }
docs_same() { diff <(sums "$SNAP/docs") <(sums "$DOCS") >"$S/docs.diff" && say "original PDFs unchanged" || { say "FAIL original PDFs changed"; cat "$S/docs.diff"; }; }
health() { say "package: $(version); audit '$(dpkg --audit | tr '\n' ' ')'; verify '$(dpkg -V evb-viewer 2>&1 | tr '\n' ' ')'; files $(ls '/opt/EVB Viewer' | tr '\n' ' '| cut -c1-200); entries $(ls /usr/share/applications | grep -i evb | tr '\n' ' '); command $(readlink -f /usr/bin/evb-viewer)"; }
logs() { mkdir -p "$S/logs"; cp "$PROFILE"/logs/* "$S/logs/" 2>/dev/null; true; }
scenario() { S=$OUT/$1; mkdir -p "$S"; say "== $1"; }
for what in "$@"; do case $what in
build) scenario build; stop; rm -rf "$PROFILE" "$STORE" "$DOCS"; desk node --import tsx drill/fixtures.ts "$DOCS"; install "$OLD_DEB"; health; start_old && { old build && say "profile built" || say "FAIL profile build"; }; sleep 3; stop; snapshot; bash drill/evidence.sh before "$S" "$DOCS"; logs;;
update) scenario update; install "$NEW_DEB"; health; start_native; native hashes tabs shot first tour | tee -a "$OUT/summary.txt"; docs_same; bash drill/evidence.sh after "$S" "$DOCS"
  python3 -I - "$SNAP/profile/settings.json" "$PROFILE/settings.json" <<'P' | tee -a "$OUT/summary.txt"
import json, sys
a, b = (json.load(open(p)) for p in sys.argv[1:]); lost = {k: (v, b.get(k)) for k, v in a.items() if b.get(k) != v}
print('settings kept' if not lost else f'FAIL settings differ {lost}')
P
  logs;;
save) scenario save; for t in edited comments open-comment Whiteboard labels opening bookmarks; do native tab $t key ctrl+s; done; native shot saved tabs | tee -a "$OUT/summary.txt"
  cp "$DOCS/recent-one.pdf" "$DOCS/from files.pdf"; desk gio launch /usr/share/applications/evb-viewer.desktop "$DOCS/from files.pdf"; sleep 3; native tabs shot from-files | tee -a "$OUT/summary.txt"; say "processes: $(pgrep -xc evb-viewer)"; bash drill/content.sh "$DOCS" | tee -a "$OUT/summary.txt"; bash drill/evidence.sh saved "$S" "$DOCS"; logs;;
second) scenario second; stop; start_native; native tabs shot second | tee -a "$OUT/summary.txt"; logs;;
back) scenario back; stop; install "$OLD_DEB"; health; start_old; old look | tee -a "$OUT/summary.txt"; bash drill/evidence.sh back "$S" "$DOCS"; logs; stop;;
back-unsaved) scenario back-unsaved; restore; install "$NEW_DEB"; start_native; stop; install "$OLD_DEB"; health; start_old; old look | tee -a "$OUT/summary.txt"; docs_same; logs; stop;;
cut) for ms in ${MOMENTS:-0.3 1 2 2.7 3.2 3.8}; do scenario "cut-$ms"; restore; install "$OLD_DEB"; sudo setsid dpkg -i "$NEW_DEB" >"$S/dpkg.log" 2>&1 & sleep "$ms"; sudo pkill -9 -x dpkg; sleep .5
  say "cut after $ms s: $(version), program $(stat -Lc %s /usr/bin/evb-viewer) bytes"; if [ "$(stat -Lc %s /usr/bin/evb-viewer)" -gt 150000000 ]; then start_old && old look | tail -1 | tee -a "$OUT/summary.txt"; else start_native && native tabs shot cut | tee -a "$OUT/summary.txt"; fi; stop; docs_same
  sudo dpkg --configure -a >/dev/null 2>&1; install "$NEW_DEB"; say "installed again: $(version)"; done;;
*) say "unknown scenario $what";; esac; done
grep -c FAIL "$OUT/summary.txt"; exit 0
