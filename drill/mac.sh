#!/bin/bash
# The macOS drill on a disposable hosted runner. mac.sh SCENARIO...
# Needs: $OLD_DMG, $NEW_DIR (zip, dmg, latest-mac.yml of $NEW_VERSION), $OUT, $TLS (from tls.sh, already trusted), redirected hosts.
set -uo pipefail
[ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] && [ "$(uname)" = Darwin ] || { echo "only on a hosted Mac"; exit 1; }
APP='/Applications/EVB Viewer.app'; DOCS=$HOME/drill-docs; SNAP=$HOME/drill-snap; SUPPORT="$HOME/Library/Application Support"
CTL=$OUT/control.json; mkdir -p "$OUT" "$SNAP"; echo '{}' > "$CTL"; S=$OUT
say() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*" | tee -a "$OUT/summary.txt"; }
ctl() { echo "$1" > "$CTL"; }
version() { defaults read "$APP/Contents/Info" CFBundleShortVersionString 2>/dev/null || echo none; }
pid_of() { pgrep -f "^$APP/Contents/MacOS/" | head -1; }
stop() { pkill -9 -f "^$APP/" ; pkill -9 -x ShipIt; launchctl remove com.evb.viewer.ShipIt 2>/dev/null; sleep 1; } 2>/dev/null
install_dmg() { hdiutil attach -nobrowse -readonly -mountpoint /tmp/dmg "$1" >/dev/null && rm -rf "$APP" && ditto "/tmp/dmg/EVB Viewer.app" "$APP"; hdiutil detach /tmp/dmg >/dev/null; }
install_old() { # a person drags the app from the disk image to Applications and replaces what is there
  hdiutil attach -nobrowse -readonly -mountpoint /tmp/old-dmg "$OLD_DMG" >/dev/null && rm -rf "$APP" && ditto "/tmp/old-dmg/EVB Viewer.app" "$APP"; hdiutil detach /tmp/old-dmg >/dev/null; }
start_old() {
  local ca=(--env NODE_EXTRA_CA_CERTS="$TLS/ca.pem"); [ "${FEED:-}" = public ] && ca=() # the real feed: the app as its user starts it
  open -a "$APP" ${ca[@]+"${ca[@]}"} --env EVB_USAGE_PING_DISABLED=1 --args --remote-debugging-address=127.0.0.1 --remote-debugging-port=9333
  for _ in $(seq 160); do curl -s 127.0.0.1:9333/json/list | grep -q 'evb-viewer://' && return 0; sleep .25; done; say "FAIL 0.1.637 did not open a window"; screencapture -x "$S/no-window.png"; return 1; }
old() { node --import tsx drill/old.ts "$1" "$S" "$DOCS" 2>&1 | tee -a "$S/old.txt"; return "${PIPESTATUS[0]}"; }
ui() { "$OUT/../ui" "$(pid_of)" "$@" 2>&1 | tee -a "$S/ui.txt"; }
snapshot() { rm -rf "$SNAP"; mkdir -p "$SNAP"; node drill/facts.mjs save "$SNAP/facts.json" "$SUPPORT/EVB Viewer" "$SUPPORT/evb-viewer-state" "$DOCS"; cp -cRp "$SUPPORT/EVB Viewer" "$SNAP/profile"; cp -cRp "$SUPPORT/evb-viewer-state" "$SNAP/store"; cp -cRp "$DOCS" "$SNAP/docs"; }
restore() { stop; rm -rf "$SUPPORT/EVB Viewer" "$SUPPORT/evb-viewer-state" "$DOCS" "$HOME/Library/Caches/com.evb.viewer.ShipIt" "$HOME/Library/Caches/evb-viewer-updater"
  cp -cRp "$SNAP/profile" "$SUPPORT/EVB Viewer"; cp -cRp "$SNAP/store" "$SUPPORT/evb-viewer-state"; cp -cRp "$SNAP/docs" "$DOCS"; node drill/facts.mjs rebind "$SNAP/facts.json" "$SUPPORT/evb-viewer-state"; install_old; ctl '{}'; }
logs() { mkdir -p "$S/logs"; cp -R "$HOME/Library/Caches/com.evb.viewer.ShipIt/"*.{log,plist} "$S/logs/" 2>/dev/null; ditto "$SUPPORT/EVB Viewer/logs" "$S/logs/app" 2>/dev/null; ditto "$HOME/Library/Logs/EVB Viewer" "$S/logs/native" 2>/dev/null; cp "$HOME/Library/Logs/DiagnosticReports/"*[Ee][Vv][Bb]* "$S/logs/" 2>/dev/null; cp "$SUPPORT/EVB Viewer/update-health.json" "$S/logs/" 2>/dev/null; true; }
scenario() { S=$OUT/$1; mkdir -p "$S"; say "== $1"; }
wait_native() { for _ in $(seq "$1"); do [ "$(version)" = "$NEW_VERSION" ] && [ -n "$(pid_of)" ] && ! pgrep -x ShipIt >/dev/null && return 0; sleep .5; done; return 1; }
health() { # what is installed now, and does the system accept it
  say "installed: $(version); signature $(codesign --verify --deep --strict "$APP" 2>&1 | tail -1 | grep . || echo valid); gatekeeper $(spctl --assess --type execute -vv "$APP" 2>&1 | tr '\n' ' ')"; }
works() { # start whatever is installed the way a user does and see that it lives and knows the documents
  [ "$(version)" = none ] && { say "FAIL no app in Applications"; ls -la /Applications | tee -a "$S/apps.txt"; return 1; }
  if [ "$(version)" = 0.1.637 ]; then start_old && old look | tail -1 | cut -c1-1200 | tee -a "$OUT/summary.txt"
  else [ -n "$(pid_of)" ] || open -a "$APP"; sleep 7; [ -n "$(pid_of)" ] || { say "FAIL native is not running"; screencapture -x "$S/not-running.png"; return 1; }; ui tabs shot "$S/works.png" | tee -a "$OUT/summary.txt"; fi; }
quit_app() { pkill -TERM -f "^$APP/Contents/MacOS/"; sleep 3; stop; }
same_work() { quit_app; python3 -I drill/drafts.py "$SNAP/store" "$SUPPORT/evb-viewer-state" 2>&1 | tee -a "$OUT/summary.txt"; bash drill/evidence.sh "end" "$S" "$DOCS" >/dev/null; }
docs_same() { (cd "$SNAP/docs" && find . -type f -exec shasum -a 256 {} + | sort) > /tmp/a; (cd "$DOCS" && find . -type f -exec shasum -a 256 {} + | sort) > /tmp/b; cmp -s /tmp/a /tmp/b && say "original PDFs unchanged" || { say "FAIL original PDFs changed"; diff /tmp/a /tmp/b | tee -a "$OUT/summary.txt"; }; same_work; }
left() { if [ "${LEFT:-}" = none ]; then python3 -I drill/drafts.py left "$SUPPORT/evb-viewer-state"; else python3 -I drill/drafts.py left "$SUPPORT/evb-viewer-state" '(new document)'; fi | tee -a "$OUT/summary.txt"; }
reached() { say "MAIN $*"; }

SAVED=
for what in "$@"; do case $what in
build) scenario build; stop; rm -rf "$SUPPORT/EVB Viewer" "$SUPPORT/evb-viewer-state"; node --import tsx drill/fixtures.ts "$DOCS"; install_old; health
  start_old && { old build && say "profile built" || say "FAIL profile build"; }
  sleep 3; pkill -9 -f "^$APP/"; sleep 1; snapshot; bash drill/evidence.sh before "$S" "$DOCS" ; logs;;
update) scenario update; # in place: the profile exactly as the killed 0.1.637 left it
  codesign -d -r- "$APP" 2>&1 | tail -1 | tee -a "$S/identity.txt"; start_old; old look >/dev/null
  old update-check && old update-download && old update-install || say "FAIL the updater of 0.1.637, see update/old.txt"
  if wait_native 180; then reached "update"; say "native $NEW_VERSION started by itself"; else say "FAIL native did not start by itself; installed $(version), running '$(pid_of)'"; screencapture -x "$S/no-native.png"; fi
  sleep 8; screencapture -x "$S/first-start.png"; health; xcrun stapler validate "$APP" 2>&1 | tail -1 | tee -a "$OUT/summary.txt"
  say "quarantine: $(xattr -r "$APP" 2>/dev/null | grep -c quarantine) files; name $(defaults read "$APP/Contents/Info" CFBundleName); id $(defaults read "$APP/Contents/Info" CFBundleIdentifier); apps: $(ls -d /Applications/EVB* "$HOME"/Applications/EVB* 2>/dev/null | tr '\n' ';')"
  codesign -d -r- "$APP" 2>&1 | tail -1 | tee -a "$S/identity.txt"; "$OUT/../assoc" "$DOCS/reading.pdf" | tee -a "$OUT/summary.txt"
  sips -s format png "$APP/Contents/Resources/$(defaults read "$APP/Contents/Info" CFBundleIconFile | sed 's/\.icns$//').icns" --out "$S/icon.png" >/dev/null 2>&1
  ui tree "$S/tree.txt" tabs tour "$S/tour" | tee -a "$OUT/summary.txt"; docs_same; python3 -I drill/kept.py "$SNAP/profile" "$SUPPORT/EVB Viewer" 2>&1 | tee -a "$OUT/summary.txt"; logs; grep -q "MAIN update" "$OUT/summary.txt" || { say "FAIL stopped here: without the plain update the other cases prove nothing"; exit 1; };;
feed-native) scenario feed-native; [ "$(version)" = "$NEW_VERSION" ] || { say "FAIL native $NEW_VERSION is not installed"; continue; } # the installed native app asks the real feed and is the newest
  [ -n "$(pid_of)" ] || open -a "$APP"; sleep 7; ui tabs menu 'Nach Updates suchen' until 'neuesten Stand|neueste Version' 60 shot "$S/newest.png" | tee -a "$OUT/summary.txt"
  grep -q "^seen: .*neueste Version ($NEW_VERSION)" "$S/ui.txt" && say "ok native $NEW_VERSION says that it is the newest" || say "FAIL native $NEW_VERSION does not say that it is the newest"; quit_app; logs;;
from) scenario from; install_dmg "$FROM_DMG"; [ "$(version)" = "$FROM_VERSION" ] || say "FAIL $FROM_VERSION is not installed"; health; works; reached "from"; quit_app; logs;; # the native version the update starts from, over the profile of 0.1.637
native-update) scenario native-update; [ "$(version)" = "$FROM_VERSION" ] || { say "FAIL $FROM_VERSION is not installed"; continue; }
  quit_app; rm -rf "$S/was"; mkdir -p "$S/was"; cp -cRp "$DOCS" "$S/was/docs"; cp -cRp "$SUPPORT/evb-viewer-state" "$S/was/store"; cp -cRp "$SUPPORT/EVB Viewer" "$S/was/profile"; open -a "$APP"; sleep 7
  ui tabs menu 'Nach Updates suchen' until "Version ${NEW_VERSION//./[.]} ist verfügbar" 60 shot "$S/offer.png" press Herunterladen until 'Installieren und neu starten' 240 shot "$S/ready.png" press 'Installieren und neu starten' | tee -a "$OUT/summary.txt"
  if wait_native 240; then reached "native-update"; say "native $NEW_VERSION started by itself"; else say "FAIL $NEW_VERSION did not start by itself; installed $(version), running '$(pid_of)'"; screencapture -x "$S/no-update.png"; fi
  sleep 8; screencapture -x "$S/first-start.png"; health; say "apps: $(ls -d /Applications/EVB* "$HOME"/Applications/EVB* 2>/dev/null | tr '\n' ';')"; ui tree "$S/tree.txt" tabs | tee -a "$OUT/summary.txt"; quit_app
  diff -r "$S/was/docs" "$DOCS" >/dev/null && say "ok PDFs unchanged by the update" || say "FAIL PDFs changed by the update"
  [ "$SAVED" ] && left || python3 -I drill/drafts.py "$SNAP/store" "$SUPPORT/evb-viewer-state" 2>&1 | tee -a "$OUT/summary.txt"
  python3 -I drill/kept.py "$S/was/profile" "$SUPPORT/EVB Viewer" 2>&1 | tee -a "$OUT/summary.txt"; rm -rf "$S/was"; logs;;
feed-check) scenario feed-check; restore; start_old; old update-none && say "ok 0.1.637 reaches the feed, nothing newer" || say "FAIL see feed-check/old.txt"; grep update: "$S/old.txt" | tail -2 | tee -a "$OUT/summary.txt"; works; docs_same; python3 -I drill/kept.py "$SNAP/profile" "$SUPPORT/EVB Viewer" 2>&1 | tee -a "$OUT/summary.txt"; logs;;
save) scenario save; [ "$(version)" = "$NEW_VERSION" ] || { say "FAIL native is not installed, nothing to save in"; continue; }; [ -n "$(pid_of)" ] || { open -a "$APP"; sleep 7; }; for t in edited comments open-comment Whiteboard labels opening bookmarks structured; do ui tab $t key cmd+s wait 1 shot "$S/saved-$t.png"; done; ui tabs | tee -a "$OUT/summary.txt"
  cp "$DOCS/recent-one.pdf" "$DOCS/from finder.pdf"; open -a "$APP" "$DOCS/from finder.pdf"; sleep 3; ui tabs shot "$S/from-finder.png" | tee -a "$OUT/summary.txt"; say "processes: $(pgrep -f "^$APP/Contents/MacOS/" | wc -l)"
  ui key cmd+q; sleep 4; screencapture -x "$S/quit.png"; say "still running after quit: '$(pid_of)'"; stop; open -a "$APP"; sleep 7; ui tabs shot "$S/second-start.png" | tee -a "$OUT/summary.txt"; quit_app
  left; bash drill/content.sh "$DOCS" | tee -a "$OUT/summary.txt"; bash drill/evidence.sh saved "$S" "$DOCS"; reached "save"; SAVED=1; logs;;
new|new-documents) scenario "$what"; [ "$(version)" = "$NEW_VERSION" ] || { say "FAIL native is not installed, nothing to save in"; continue; }; open -a "$APP"; sleep 7; touch /tmp/new.mark; sleep 1 # the document that was never saved, under the name the dialog suggests
  ui tab new-document key cmd+s wait 3 shot "$S/dialog.png"; printf %s "$DOCS" | pbcopy # the dialog opens at / (fault 20) up to run 51902627494, so "new" goes to the folder; "new-documents" takes the folder the dialog proposes
  if [ "$what" = new ]; then ui key cmd+shift+g wait 2 key cmd+v wait 1 shot "$S/folder.png" key return wait 2 shot "$S/chosen.png" key return wait 4 shot "$S/after.png"; else ui key return wait 4 shot "$S/after.png"; fi; ui tabs | tee -a "$OUT/summary.txt"; quit_app
  f=$(find "$HOME" -name 'new-document*.pdf' -newer /tmp/new.mark -not -path '*/evb-viewer-state/*' 2>/dev/null | head -1); [ -n "$f" ] || say "FAIL the new document was not saved under its suggested name"
  [ -z "$f" ] || { say "new document saved: $f"; cp "$f" "$S/"; qpdf --check "$f" >/dev/null 2>&1 && qpdf --json --json-key=qpdf "$f" | tr -d '\n ' | grep -q 'Inanewdocument' && { say "ok the new document holds its text box"; LEFT=none; } || say "FAIL the saved new document lacks its text box"; }
  [ "$what" = new ] || { [ "${f%/*}" = "$HOME/Documents" ] && say "ok saved in Documents, the folder the dialog proposed" || say "FAIL the dialog did not propose Documents: ${f:-no file}"; }
  left; logs;;
back-unsaved) scenario back-unsaved; restore; start_old; old update-check && old update-download && old update-install; wait_native 180 && say "second plain update: native started by itself" || say "FAIL no update; installed $(version)"; sleep 8; quit_app; install_old; health; works; docs_same; logs;;
back) scenario back; [ "$(version)" = "$NEW_VERSION" ] || { say "FAIL native is not installed, no way back to check"; continue; }; stop; install_old; health; works && reached "back"; quit_app; left; bash drill/content.sh "$DOCS" | tee -a "$OUT/summary.txt"; bash drill/evidence.sh back "$S" "$DOCS"; logs;;
network) scenario network; restore; start_old; ctl '{"cutAfter":8000000}'; old update-check; ctl '{"cutAfter":8000000}'; old update-download-fails && say "0.1.637 reports the broken download"; health; ctl '{}'
  old look | tail -1 | cut -c1-600; node --import tsx drill/old.ts update-download "$S" "$DOCS" | tee -a "$S/old.txt" | tail -1; stop; works; docs_same; logs;;
kill-download) scenario kill-download; restore; start_old; ctl '{"rate":3000000}'; old update-check; old update-download-start; pkill -9 -f "^$APP/"; sleep 1; ctl '{}'; health; works
  old update-check && old update-download && old update-install; wait_native 180 && say "the update after the kill works" || say "FAIL no update after the kill; installed $(version)"; works; docs_same; logs;;
kill-install) for ms in ${MOMENTS:-0 0.3 0.8 1.5 3}; do scenario "kill-install-$ms"; restore; start_old && old update-check >/dev/null && old update-download >/dev/null; (old update-install >/dev/null) &
  for _ in $(seq 1200); do pgrep -x ShipIt >/dev/null && break; sleep .05; done; pgrep -x ShipIt >/dev/null || say "ShipIt was not seen"; sleep "$ms"; pkill -9 -x ShipIt && say "ShipIt killed"; pkill -9 -f "^$APP/"; sleep 4
  say "after the kill: $(version), ShipIt '$(pgrep -x ShipIt)', app '$(pid_of)'"; sleep 12; say "16 s later: $(version), ShipIt '$(pgrep -x ShipIt)', app '$(pid_of)'"; ls -la /Applications | grep -i evb | tee -a "$S/apps.txt"; health; works; docs_same; logs; done;;
disk-full) scenario disk-full-download; restore; start_old; old update-check; python3 -I drill/fill.py "$HOME/fill" 15 | tee -a "$OUT/summary.txt"; [ "${PIPESTATUS[0]}" = 0 ] || say "FAIL the disk is not full"; df -m /System/Volumes/Data | tail -1; old update-download-fails && say "0.1.637 reports the failed download: $(grep "update:" "$S/driver.log" | tail -1 | cut -c1-500)" || say "FAIL no word about the failed download"; rm -f "$HOME/fill" "$HOME/fill.more"; sleep 1; health; stop; works; docs_same; logs
  scenario disk-full-install; restore; start_old; old update-check; old update-download; python3 -I drill/fill.py "$HOME/fill" 15 | tee -a "$OUT/summary.txt"; [ "${PIPESTATUS[0]}" = 0 ] || say "FAIL the disk is not full"; old update-install; sleep 25; say "with the full disk: $(version), app '$(pid_of)'"; rm -f "$HOME/fill" "$HOME/fill.more"; sleep 10; health; works; docs_same; logs;;
disk-small) scenario disk-small; restore; C="$HOME/Library/Caches/evb-viewer-updater"; mkdir -p "$C"; rm -f /tmp/small.dmg # the updater's download folder on a disk of 25 MB, the download needs 41
  hdiutil create -size 25m -fs HFS+ -volname small /tmp/small.dmg >/dev/null; hdiutil attach -nobrowse -mountpoint "$C" /tmp/small.dmg >/dev/null; df -m "$C" | tail -1 | tee -a "$OUT/summary.txt"; mount | grep -q evb-viewer-updater || say "FAIL the small disk is not mounted"
  start_old; old update-check; old update-download-fails && say "0.1.637 says: $(grep "update:" "$S/driver.log" | tail -1 | cut -c1-600)" || say "FAIL no word about the failed download"; find "$C" -type f -exec ls -la {} + | tee -a "$OUT/summary.txt"; screencapture -x "$S/full.png"; health; works; docs_same
  hdiutil detach -force "$C" >/dev/null; start_old; old update-check && old update-download && old update-install; wait_native 180 && say "the update after making space works" || say "FAIL no update after making space; installed $(version)"; works; docs_same; logs;;
*) say "unknown scenario $what";; esac; done
for main in update save back from native-update; do [[ " $* " != *" $main "* ]] || grep -q "MAIN $main" "$OUT/summary.txt" || say "FAIL the main case $main was not reached"; done
! grep FAIL "$OUT/summary.txt"
