# Unseen library scans, 28 December 2026

Selection fixed before conversion. Seed 20261228. Search Internet Archive texts
from library collections (Toronto, American Libraries, European Libraries,
Google library scans and microfilm), publication through 1895 with public
domain marking or library rights confirmation. Exclude modern reprints,
restricted items, duplicate works and known Viewer fixtures. Use original
scans or image PDFs, 16 pages minimum, up to 300 MB each. Within each
language rank the first 200 identifier-sorted candidates by SHA256 of
seed + identifier. Prefer documented raw, uncropped and facing scans over
processed copies. Replace inaccessible or ineligible items in rank order,
never on cleanup quality. Log shortfalls. One request at a time, generic
LibraryScanStudy client, no cookies or account.

Take 12 Latin script books and 8 each Cyrillic, Greek, Hebrew, Arabic,
Syriac and CJK. Pilot takes two per group except one each Syriac and CJK.
Target at least 12 spreads and 12 singles, four each photocopy, flatbed,
overhead and microfilm, four each colour, gray, bilevel and DjVu converted
to PDF, four mixed-size and four already clean. Seek 100 to 600 dpi and
at least two books each with titles, sparse pages, plates, tables, marginal
notes, stamps and handwriting. Verify from sources, leave undocumented
capture methods unknown. Assign one open slot per consecutive three by
private seeded draw on Kubuntu, retain draw and sealed manifest there.

Use all pages up to 40, otherwise first 12, last four and 24 evenly spaced
interior pages. Alternate engine order by book. Pair defaults with one
remembered choice on the same input, cycling 1%, 3%, 5% right of a
verified fold and clockwise quarter turn. Use turns for singles. Review
100 passing source/output pairs sampled without replacement with seed
20261228 from OPEN only to keep sealed pages private.

## Reproduction

Use a private directory containing manifest (one JSON object per line with
slot, group, url, sha256 and pages) and numbered PDFs named by slot.
For a documented spread supply fold with one-based sample page, normalized
x and offset (0.01, 0.03 or 0.05). Start a fresh directory for new builds.
Run from the repository with its dependencies, Poppler, Python, NumPy and OpenCV.

```sh
python3 scripts/diagnostics/test_scan_unseen.py
node --import tsx scripts/diagnostics/scan-unseen.mjs "$root" "$stable" "$main" 0 12
python3 scripts/diagnostics/scan_unseen.py "$root"/{open,sealed}/[0-9]*
```

The last two runner arguments are inclusive and exclusive slot bounds.
Times include CLI startup, detection, conversion and PDF writing.
Only rendered pixels and source choices enter the judges. Never share a
sealed path, manifest, screenshot, output summary or exception log.

## Supplemental spread search

Before any engine output, all 18 initial files checked had zero landscape
pages. Search IA public-domain library manuscripts, microfilm and double-page
descriptions under the same publication cutoff, seed and checksum rules.
Screen the first 200 per search for predominantly landscape images and
confirm paired leaves on source scans. Aim for twelve additional books,
four per offset, one open in three. Keep this stratum separate from the
original language draw. Catalogue language alone does not establish script.

## How to read the counts

For each spread, include a folds object keyed by one-based sample position,
with the actual source fold fraction for each facing scan. Leave single
pages out. The chosen fold must agree with that source annotation.
For singles, the second sample page receives a remembered 90-degree turn.
The optional final argument stable or main permits separate reservations.
The pilot ran Stable first because main was still compiling. The later
batch alternates engine order. Use the same CPU allowance for both.

Run `python3 scripts/diagnostics/scan_unseen_report.py "$root" 60` after
the audits. Each cell counts affected source pages / distinct affected
books. A failed conversion contributes refused for its entire sample.
Times divide successful wall time by successful source pages. Multiple
categories on one page count once in the union. The report excludes
unfinished jobs by stopping with an error. Only the OPEN manifest is
published in [scan-unseen-open.jsonl](scan-unseen-open.jsonl).

The judges compare grayscale Poppler renders. ORB matches register print,
connected components estimate lost marks, and the outer band measures
remaining dirt. Adjacent rendered sheets provide scale and margin references.
Midtone patches check tonal damage. Ordered thumbnail alignment localizes
missing leaves. These are screening signals. Sparse, repetitive or
unregisterable images can be inconclusive, small marks can be missed and
grayscale cannot detect a purely chromatic change. Inspect OPEN pairs
before interpreting a category as a confirmed defect.

## Visual review and severity

The first visual check drew 40 flagged and 20 passing OPEN sheets from
the first six available successful main/default books and shuffled them
before reading the labels. On those 60 pairs the original screen had
16 visibly clean pairs among the 40 flagged and five visible faults among
the 20 passing. The revised screen produced the same totals on different
sheets. Freeze it as a way to select pages for inspection. Its totals
are not release criteria. Review fresh random source/output pairs before
reading labels. Keep targeted checks separate from random estimates.

The summary uses one highest severity per sheet. Serious includes refusal,
lost print, blank output, wrong leaves, picture damage or order. Uncertain
means an unmeasured check without a serious flag. Cosmetic covers the
remaining dirt, size and placement flags. Individual kinds overlap. A
refusal is counted as serious for every affected sheet, separately from
unknown. A rendered comparison is impossible for a refused job.

A supplemental [Jepson field book](https://archive.org/download/cabeujh_000052/cabeujh_000052_access.pdf)
(SHA256 04212bb65a4e17d2aa4e0ce01a2b18474bc40c92b20f43ffe913e5aa7e2129a6)
has 100 source sheets. All 40 sampled sheets show facing leaves. With
sample sheet 6 as the remembered choice, use x = 0.50 and offsets 0.01,
0.03 and 0.05 in separate runs. Count output pages independently of
split diagnostics. This volume is outside the locked 60.

## Additional photographed notebooks

The separate six-volume replication expanded the library search through
1929 for explicitly public-domain Jepson field books in the University of
California collection. Rank by the original seed, exclude earlier files,
check the source spreads by eye and use one private draw per triple.
Two OPEN volumes follow. Each has 40 sampled facing sheets, with the
remembered cut on sample 6 to the right of the approximate central fold.

- [105 sheets, 3% offset](https://archive.org/download/cabeujh_000039/cabeujh_000039_access.pdf)
  SHA256 `55752897dbd83873260bd21ca55c8523446dc0fb639ac7dd3816e2f0d233cf18`
- [100 sheets, 5% offset](https://archive.org/download/cabeujh_000053/cabeujh_000053_access.pdf)
  SHA256 `1b968476f79dd3d1b51072472749998906c9a015c06418ed97eab2c4ba39d9c5`

For a rotation control, save sample page 2 with a relative PDF rotation of
−90° in OPEN slots 11, 21, 32 and the first supplemental field book. Compare
the untouched file with a +90° remembered correction on that page. Keep
the opposite direction (turning an upright original sideways) separate.

The primary blind review drew 240 sheets without replacement using
Python random.Random(20261229).sample on the ordered book and sample
page pairs after excluding the 60 calibration sheets. Review source
beside main/default before reading flags. Keep refusals in the service
denominator and out of the rendered-pair denominator. A thumbnail review
can miss individual strokes. Report Wilson intervals as descriptions
of this draw only. Keep the targeted checks outside the estimate.
