#!/bin/bash
# Copies and hashes the profile, the document store and the documents. Usage: evidence.sh NAME OUT DOCS
set -euo pipefail
name=$1 out=$2 docs=$3
if [ "$(uname)" = Darwin ]; then
  support="$HOME/Library/Application Support"; profile="$support/EVB Viewer"; store="$support/evb-viewer-state"; sum="shasum -a 256"
else
  profile="${XDG_CONFIG_HOME:-$HOME/.config}/EVB Viewer"; store="${XDG_STATE_HOME:-$HOME/.local/state}/evb-viewer-state"; sum=sha256sum
fi
mkdir -p "$out/$name"
for part in "profile=$profile" "store=$store" "docs=$docs"; do
  dir=${part#*=}; key=${part%%=*}
  [ -d "$dir" ] || { echo "missing $dir" > "$out/$name/$key.sha256"; continue; }
  (cd "$dir"; find . -type f ! -path '*Cache*' ! -path '*/Crashpad/*' -print0 | sort -z | xargs -0 $sum 2>/dev/null) > "$out/$name/$key.sha256" || true
  tar -C "$dir" --exclude '*Cache*' --exclude 'Singleton*' -cf "$out/$name/$key.tar" . 2>/dev/null || true
done
wc -l "$out/$name"/*.sha256
