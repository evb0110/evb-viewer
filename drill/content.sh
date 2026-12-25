#!/bin/bash
# What was saved into the drill PDFs, read by qpdf and not by either app. content.sh DOCS Needs qpdf 11 or later: run it on the docs.tar of the artifact, Ubuntu 22.04 has 10.
cd "$1" || exit 1
want() { # FILE EXPECTED(jq regex over all PDF strings and values)
  qpdf --check "$1" >/dev/null 2>&1; local ok=$?
  if [ $ok -ne 0 ]; then echo "FAIL $1 does not pass qpdf --check ($ok)"; return; fi
  if qpdf --json --json-key=qpdf "$1" | tr -d '\n ' | grep -qE "$2"; then echo "ok $1 holds ${3:-$2}"; else echo "FAIL $1 lacks ${3:-$2}"; fi; }
want bookmarks.pdf '"/Title":"u:Drillbookmarkone"' 'the bookmark'
want edited.pdf 'Savedbeforetheupdate' 'the saved text box'
want edited.pdf 'Unsavedtextbox' 'the unsaved text box'
want comments.pdf 'Commentonthehighlight' 'the highlight comment'
want labels.pdf '"/P":"u:A-"' 'the page label prefix'
want opening.pdf '"/OpenAction"' 'the opening page'
want open-comment.pdf 'Commentstillopen' 'the comment left open'
page=$(qpdf --json --json-key=qpdf opening.pdf | grep -A1 '"/OpenAction"' | grep -o '[0-9]* 0 R'); qpdf --show-pages opening.pdf | grep -q "^page 3: $page" && echo "ok opening.pdf opens at page 3" || echo "FAIL opening.pdf opens at $page"
