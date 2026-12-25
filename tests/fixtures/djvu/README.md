# DjVu fidelity corpus

This directory contains the deterministic DjVu conversion fidelity corpus and
focused browser export fixtures. Goldens are rendered and compared at the
same physical page size (points derived from each page's own DPI), never at
equal raw pixel dimensions.

Run `node scripts/ensure-wasm-artifacts.mjs` then
`node scripts/generate-djvu-fidelity-corpus.mjs` to regenerate the corpus.
The source generator needs the external DjVuLibre fixture encoders. The
viewer’s Rust WASM decoder produces the seven scaled PPMs.

`native-rgb.sha256` records the historical 3.5.30-r2 viewer baseline, one
line per decodable page (fixture path, one-based page, width, height, SHA-256
of top-down native RGB24). It includes both indirect siblings, their index
and all 80 Eusebius pages. Keep this independent baseline when regenerating
scaled output. The truncated file is expected to fail to open.

The generated images use geometric patterns
and a deterministic pseudo-photo gradient, so no third-party artwork or fonts
enter the repository. `corpus-manifest.json` records SHA-256 hashes and CC0
provenance. Missing-tool and ENOSPC behavior is simulated around the checked-in
corrupt fixture by the contract tests.

`sources/browser-boundary-501-pages.djvu` is also the required default Electron
E2E viewer fixture, keeping DjVu smoke lanes independent of host generator tools.

`sources/indirect-300-pages.djvu` is not part of the corpus either. It is an
indirect index naming `p0001.djvu` to `p0300.djvu`, made with `djvm -c` and
`djvmcvt -i`; the engine test copies `sources/indirect/low-dpi.djvu` to each
of those names.

`search/regex-budget-text-layer.djvu` is not part of the corpus. It is
`sources/bitonal-faint-pencil.djvu` with page 1's text layer set to 12,000
`a` characters and a final `!`: `djvused -e 'select 1; set-txt FILE' -s` with
FILE holding `(page 0 0 512 512 "…")`. The browser DjVu search budget case
opens it and searches `a+.a+$`, which Chromium evaluates in quadratic time on
this text, to show that a catastrophic regular expression stops with the
budget error.

`sources/browser-tiff-5-pages.djvu` repeats the same 300-DPI bitonal page five
times for bounded TIFF grouping acceptance. The corpus generator recreates it
with `djvm`; tests need no host generator tools or 501-page document setup.

`sources/two-directions.djvu` is not part of the corpus. It is
`sources/search-marker.djvu` with `djvused` text of two lines, "old maps" and
two Hebrew words, each word with its own box. Conversion tests read the text
back from the PDF.

`limits/dense-jb2-records.djvu` is not part of the corpus. It is DjVuLibre
3.5.30 `cjb2 -dpi 300` of a 1500 by 1500 bitonal page with 3 by 3 dots on a
5-pixel pitch. Its single JB2 stream holds 90,001 records, more than the
65,536 the upstream decoder accepts, as dense 400 DPI scans do.

`limits/refined-jb2-symbols.djvu` is not part of the corpus either. It is a 9030
by 3000 bitonal page with three 3000-pixel frames, encoded with djvu-rs 0.46.0
(`encode_jb2_dict_with_blits_refined`, its own work limit lifted). Two frames are
refined from the first, 18 million refined pixels, more than the 16 million the
upstream decoder accepts, as large text pages with matched shapes have.
