#!/bin/bash
# The public EVB Viewer Next moves to the public EVB Viewer on a disposable hosted Mac, by its own update dialog.
# After the click that begins the move nothing here touches either app, so whatever starts Next again is not this script.
set -uo pipefail
[ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] && [ "$(uname)" = Darwin ] || { echo "only on a hosted Mac"; exit 1; }
NEXT_TAG=next-v0.1.638-nightly.20261225.5; NEXT_VERSION=${NEXT_TAG#next-v}; STABLE_VERSION=0.2.0
NEXT='/Applications/EVB Viewer Next.app'; STABLE='/Applications/EVB Viewer.app'; SUPPORT="$HOME/Library/Application Support"; DOCS=$HOME/drill-docs
mkdir -p "$OUT" "$DOCS" /tmp/dl
say() { printf '%s %s\n' "$(date -u +%H:%M:%S)" "$*" | tee -a "$OUT/summary.txt"; }
pid_of() { pgrep -f "^$1/Contents/MacOS/" | head -1; }
ui() { local app=$1; shift; "$OUT/../ui" "$(pid_of "$app")" "$@" 2>&1 | tee -a "$OUT/ui.txt"; }
profiles() { (cd "$SUPPORT" && for p in "EVB Viewer Next"*; do [ -d "$p" ] && echo "[$p] $(ls -a "$p" | tail -n +3 | tr '\n' ' ')"; done); for r in "$SUPPORT/EVB Viewer/native-migration/"next-*.json; do [ -f "$r" ] && { echo "$r"; cat "$r"; echo; }; done; }
dmg() { hdiutil attach -nobrowse -readonly -mountpoint /tmp/dmg "$1" >/dev/null && ditto "/tmp/dmg/$2" "/Applications/$2"; hdiutil detach /tmp/dmg >/dev/null; }
watch() { # SECONDS: every change of the processes of both apps, with the parent
  local end=$((SECONDS + $1)) was= now
  while [ $SECONDS -lt $end ]; do now=$(ps -axo pid=,ppid=,lstart=,command= | grep -E '/EVB Viewer( Next)?\.app/Contents|evb-update-helper' | grep -v grep | sed 's/^ *//' | cut -c1-200)
    [ "$now" = "$was" ] || { say "processes:"; echo "$now" | tee -a "$OUT/summary.txt"; was=$now; }; sleep .5; done; }
swiftc -O drill/ui.swift -o "$OUT/../ui" || exit 1
gh release download "$NEXT_TAG" -R "$GITHUB_REPOSITORY" -D /tmp/dl -p '*arm64.dmg'
gh release download "v$STABLE_VERSION" -R "$GITHUB_REPOSITORY" -D /tmp/dl -p '*arm64.dmg'
launchctl setenv EVB_USAGE_PING_DISABLED 1
for n in one two three; do cat > "$DOCS/$n.pdf" <<P
%PDF-1.4
1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj
2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj
3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 400 300]>>endobj
trailer<</Root 1 0 R>>
P
done
dmg "/tmp/dl/EVB-Viewer-Next-$NEXT_VERSION-arm64.dmg" "EVB Viewer Next.app"
dmg "/tmp/dl/EVB-Viewer-$STABLE_VERSION-arm64.dmg" "EVB Viewer.app"
say "== both apps are open, as on the reader's Mac"
open -a "$STABLE" "$DOCS/three.pdf"; sleep 8
open -a "$NEXT" "$DOCS/one.pdf"; sleep 6; open -a "$NEXT" "$DOCS/two.pdf"; sleep 4
ui "$STABLE" tabs; ui "$NEXT" tabs shot "$OUT/01-both.png"; profiles | tee "$OUT/profiles-before.txt" >/dev/null
ui "$NEXT" menu 'Check for Updates' wait 12 tree "$OUT/offer.txt" shot "$OUT/02-offer.png"
ui "$NEXT" press Download until 'Install and restart|Restart now|opens with all your work' 240 tree "$OUT/ready.txt" shot "$OUT/03-ready.png"
ui "$NEXT" press 'Install and restart' wait 6 tree "$OUT/occupied.txt" shot "$OUT/04-stable-open.png"
say "== EVB Viewer is closed by its reader, then the move"
ui "$STABLE" key cmd+q; sleep 4; say "EVB Viewer runs: '$(pid_of "$STABLE")'"; ui "$NEXT" shot "$OUT/05-closed.png" tree "$OUT/closed.txt"
START=$(date '+%Y-%m-%d %H:%M:%S'); say "Next is $(pid_of "$NEXT")"
ui "$NEXT" press 'Install and restart' || ui "$NEXT" menu 'Check for Updates' wait 12 shot "$OUT/06-again.png" press 'Install and restart'
watch 150
screencapture -x "$OUT/07-after.png"; say "Next runs: '$(pid_of "$NEXT")', EVB Viewer runs: '$(pid_of "$STABLE")'"
profiles | tee "$OUT/profiles-moved.txt"; ui "$STABLE" tabs shot "$OUT/08-stable.png"
log show --start "$START" --info --predicate '(process == "launchservicesd" OR process == "runningboardd" OR process == "Dock" OR process == "loginwindow" OR process == "open") AND eventMessage CONTAINS[c] "evb"' > "$OUT/launches.log" 2>&1; grep -c . "$OUT/launches.log"
ls "$HOME/Library/Logs/"*EVB* 2>/dev/null
echo "== Next is opened again by its reader, then EVB Viewer starts twice more" | tee -a "$OUT/summary.txt"
quit() { ui "$1" key cmd+q; sleep 5; pkill -TERM -f "^$1/Contents/MacOS/"; sleep 2; }
open -a "$NEXT"; sleep 8; ui "$NEXT" tabs shot "$OUT/09-next-again.png" tree "$OUT/next-again.txt"; profiles > "$OUT/profiles-next-again.txt"; quit "$NEXT"; quit "$STABLE"
for start in 1 2 3; do
  open -a "$STABLE"; sleep 12; say "start $start: tabs"; ui "$STABLE" tabs shot "$OUT/1$start-start.png" tree "$OUT/start-$start.txt" | tee -a "$OUT/summary.txt"
  [ -d "$NEXT" ] && say "Next is still installed" || say "Next is gone"; profiles > "$OUT/profiles-start-$start.txt"; quit "$STABLE"
  # Ten minutes pass between the starts.
  for r in "$SUPPORT/EVB Viewer/native-migration/"next-*.json; do python3 -I - "$r" <<'P'
import json,sys
p=sys.argv[1]; d=json.load(open(p)); d['movedAt']-=700; json.dump(d,open(p,'w'))
P
  done
done
grep -rn . "$SUPPORT/EVB Viewer/native-migration" 2>/dev/null | cut -c1-600 > "$OUT/receipts.txt"
mkdir -p "$OUT/logs"; for d in "$HOME/Library/Logs/EVB Viewer" "$HOME/Library/Logs/EVB Viewer Next" "$SUPPORT/EVB Viewer/logs"; do [ -d "$d" ] && ditto "$d" "$OUT/logs/$(basename "$d")"; done
true
