# ADR 0012: multi-language OCR reads each script in its own pass and fuses the readings

- Status: accepted and wired into the production OCR pipeline
  (`resolveTesseractLanguageConfig`, `recognizeOcrPages`, `runOcrJob`,
  `browserOcrJob`, and `ocrPageCheckpoints`) with `OCR_MAX_LANGUAGES_PER_PAGE = 4`
  and the Primary-aware multi-language picker in `OcrPopup.vue`.

## Context

One Tesseract run over several languages (`-l heb+eng`) loads every model into
one recognizer and lets it pick a reading word by word, and loses words a
single-script run reads cleanly. On synthetic pages rendered in Noto fonts and
read by the pinned `-r3` WASM engine, `-l heb+eng` read "This is" on a Hebrew
line as `58`, `-l eng+rus+grc` read `καὶ` as `kal` and a Latin `a` as Cyrillic
`а`, and `-l ara+eng` read `friend` as `240`. A pass over one script reads that
script and writes its own script, at low confidence, where the page holds
another: in those readings `eng` wrote Hebrew words as Latin junk and `heb` and
`ara` wrote English mostly as digits.

Previously, `resolveTesseractLanguageConfig` also ordered right-to-left
languages first, so a selection's layout direction came from its scripts rather
than from the language the user chose first.

## Decision

**Primary owns the layout.** The first selected language is Primary. Its pass's
blocks, paragraphs and lines are the skeleton of the fused page. They keep
their order and direction, which replaces the right-to-left-first ordering.

**One pass per script.** `planMultilingualScriptPasses` groups the selection by
the registry's `script`, Primary's script first, then the others in the order
they were first selected. A script with one selected language reads it alone,
with that language's recipe. Several languages of one script read together as
`-l a+b`, in selection order. A language whose model closure
(`withOcrModelSublanguages`) an earlier language of its script already mounts
is left out: `ell` loads `grc`, so `ell+grc` reads as `ell`.
`canReadEarlyPrintForSelection` allows the early-print rereads only for an
all-Latin selection.

**Stage 1 fusion has no weights.** `fuseMultilingualHocrPages` fuses the
`readHocrPages` trees page by page. It needs no per-language weights or priors.
Its one geometric rule: two stretches of one axis share ground when they
overlap by more than half the narrower one. Words that touch by a pixel, or
overhang a neighbour as kerning and italics do, stay apart; a word inside a
wider one shares it.

- Geometry is read along each line's writing direction: the baseline's slope
  tilts it, and a rotated block's `textangle` turns it (90 reads up the page,
  270 down). Spans, neighbours and order use positions along that direction,
  line matching uses the band across it.
- Each secondary word joins the skeleton line whose band across its direction
  it shares: the line whose span holds the word's centre, else the nearest line
  of the block whose column holds it. A word in another column matches no line
  there, so two columns never merge.
- Secondary lines that no skeleton line takes are first divided at the gutters
  between skeleton blocks that stand side by side without sharing a column, so
  a row Primary missed below two columns continues each column separately. A
  box that shares ground with both columns of a gutter is a misread of two
  rows, not a word of either, and is dropped. Each part is placed into the
  skeleton paragraph or block that holds it. Otherwise it forms a new block,
  one per column, where Primary's reading order puts it: columns in Primary's
  direction, top to bottom within a column, two blocks counting as one column
  only when their horizontal extents share ground. Placed lines join the
  skeleton for later passes.
- On a line, words of all passes linked by shared ground form one span. A wide
  misread in one pass and the several words another pass read under it are
  decided together, so neither swallows the other nor is duplicated.
- Only letters (`\p{L}`) are evidence of a script, read with Unicode
  `\p{Script=…}` for the registry's scripts. Digits, Arabic-Indic ones too,
  punctuation such as the Hebrew geresh, and combining marks are neutral; a
  mark stays with the letter before it. Letters in a script another selected
  pass owns are dropped from every other pass, on matched and placed lines
  alike. A token that mixes two owned scripts is split, each part taking a
  share of the word's box by its characters that take width, so combining
  marks add none. Consecutive kept parts of one direction where one stands
  where the other's token continued are joined again: when both passes read
  `β-decay` whole, it stays one word.
- A pass that reads its own script in a span takes it. When several do, each
  pass's score is the confidence weighted by characters that take width over
  its own-script pieces only (neutral digits and punctuation never inflate a
  script score), ties going to the earlier pass. Uncontested low-confidence
  edge slivers (`< 75`) overlapping at least a quarter of their width with a
  higher-confidence neighboring span from another pass are dropped. A symmetric
  1D Viterbi line pass then smooths script-decided spans along the line: passes
  that win at least one span at high confidence (`>= 75`) switch freely with
  zero penalty, while switching into, out of, or at the boundary of a weak pass
  pays a 20-point continuity penalty so isolated low-confidence cross-script
  hallucinations cannot interrupt a coherent line or flip an RTL line to LTR.
- Digits, punctuation and symbols belong to the run they sit in. A span of
  them joins the nearest script-decided span by edge distance along the line,
  a tie going to the line's own pass, then to the earlier span; that span's
  pass (or the other flanking script run at a script boundary) reads it when it
  read the span at all, and neutral tokens hallucinated solely by non-flanking
  passes on a letter-bearing line are dropped. On a line with no letters it
  goes to the line's own pass, Primary for its lines. Inheriting Primary
  everywhere lost text: the Arabic pass read `page 12` as `page 2`.
- A line's spans are ordered along its writing direction, reversed in an
  `rtl` line: upright, by left edge or by right edge. Consecutive spans one
  pass won keep that pass's logical word order, so an LTR run inside an RTL
  line reads in its own order.
- Each word with letters in a selected script takes the direction of its
  script's pass and keeps the language the engine gave it when any model the
  pass mounts reads that language (`ell` mounts `grc`, so `grc` stays), else
  takes the pass's first language. Digits and punctuation take those of the
  letters nearest them in the same span that chose their reading. Words in a
  script no selected pass owns keep the engine's direction and language. A line
  or paragraph keeps its own direction and language while its pass still wrote
  letters in it, else takes those of the pass that wrote most of it. Boxes are
  rebuilt with loops, baselines are moved with them, and empty lines,
  paragraphs and blocks are dropped.
- A page that only one pass read, holding no letters another pass owns, comes
  back exactly as that pass read it.

**Stage 2 is deferred.** Word-level fusion between languages of one script
(`eng` against `fra`) needs dictionary or character-choice evidence, and its
gains are smaller than Stage 1's. One `-l a+b` pass per script already lets
Tesseract choose among those languages. It stays off the critical path until
real documents show same-script errors that Stage 1 leaves.

**Barrier-free per-page streaming and single fused checkpoint.**
`recognizeOcrPages` runs single-script selections (one pass) directly with zero
fusion overhead. For multi-script selections, each lane restores checkpointed
pages without rasterizing them and otherwise streams one page at a time without
cross-page chunk barriers: render the page once, run each planned script pass
over that page's raster in warm-engine ping-pong order (continuing from the
lane's last warm `initKey` across consecutive pages, with odd lanes staggering
their initial direction so half the pool warms each script immediately), fuse
the per-script `IHocrPage[]` readings in canonical Primary-first order, build
and validate one `OcrStructuredPageLayer` (applying Greek-only `µ -> μ` and the
16 MiB byte limit), persist only that single fused checkpoint via `acceptPage`,
release the page's raster, and report progress immediately. Canceling during
recognition discards only the in-flight page(s) without persisting partial
readings and releases every held raster, while completed desktop fused
checkpoints already accepted remain resumable. Checkpoints record the
planned Primary-first passes and `MULTILINGUAL_FUSION_RECIPE_REVISION` so
changing language order (`['eng', 'heb']` vs `['heb', 'eng']`) or fusion logic
invalidates stale checkpoints.

## Consequences

- A page costs one recognition per selected script instead of one in total.
  Streaming pages per lane in warm-engine ping-pong order keeps all lanes busy
  with zero cross-page barrier stalls, bounds simultaneously held rasters to at
  most one per lane, and reports page progress continuously.
- `tests/unit/electron/multilingualFusion.test.ts` renders five pages and
  scores each reading by character error rate against the page's words in
  visual order: row by row, left to right as they stand on the page. That score
  measures what was recognized, not the order a mixed line is read in. Fused,
  all five pages score 0. The one `-l` pass scores above 0 on three of them,
  with the `58`, `kal`, Cyrillic `а` and `240` above, and 0 on the other two
  (English with Hebrew words, and two columns).
- On the five `MLOCR-03` mixed cohorts run through `runProductionOcrQualityCase`
  (clean plus all 15 degradation profiles, default recognition options), Stage 1
  fusion versus single-pass `-l` reduced overall clean CER/WER from
  `15.54% / 18.26%` to `15.22% / 16.42%` (`mixed-latin-cyrillic-greek` clean
  `0.79% / 4.88% -> 0.00% / 0.00%`, `mixed-rtl-scripts` clean
  `6.35% / 17.39% -> 5.56% / 13.04%`), reduced overall 15-profile degraded
  CER/WER from `11.87% / 14.16%` to `11.71% / 13.72%` (`mixed-rtl-scripts`
  degraded `5.29% / 13.91% -> 4.29% / 11.88%`), added zero missing lines,
  duplicate lines or reading-order failures across all 80 runs, and ran
  `mixed-same-script-latin` (`eng+fra`) as a single pass with zero fusion
  overhead.
- The fused page's logical reading order is Primary's, which is not the `-l`
  pass's: a line reads in its Primary paragraph's direction, each pass's run in
  its own order. A Hebrew Primary line holding an English run reads right to
  left with the English words in their order, and English column lines that
  Primary's right-to-left paragraph took read right to left while they hold
  its Hebrew words. The test checks each fused page's lines word for word in
  logical order.
- Confidence decides only between passes that each read their own script in
  one span. Look-alike scripts read at similar confidence (Latin `and`, 92,
  against Cyrillic `апа`, 90) are the narrowest margin.
- When Primary's pass and its secondaries all join two columns' rows into one
  line, fusion keeps that layout: it corrects the words, not Tesseract's line
  finding.
- Primary's paragraph over another script's column keeps Primary's direction
  while it still holds Primary's letters, as Primary laid it out.

## Revisit when

Real documents show same-script errors that one `-l a+b` pass leaves, or
look-alike scripts lose spans to the wrong pass's confidence.
