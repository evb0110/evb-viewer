# Checking OCR language profiles

From a prepared checkout, run:

```sh
node scripts/test-ocr-language-detection-corpus.mjs
node scripts/test-ocr-language-detection-corpus.mjs --probes
```

The first command is offline and needs no OCR models. The second uses the
native EVB engine and local `eng` and `fra` models, **not** the system
Tesseract installation. Use `--models /path/to/tessdata` to test a clean
model directory. No models are downloaded by these checks. Rebuild profiles
with `pnpm run generate:build-artifacts`; changing the corpus also requires
reviewing the source licenses and split in [NOTICE.md](NOTICE.md).

## What the public controls establish

The text test scores the same non-overlapping windows separately before and
after accent folding. At 50 words each it checks at least 99% overall and
95% within each confusable group. At 150 words the group minimum is 98%.
Danish/Norwegian margins and abstentions are reported separately. At least
one window per language is mandatory. The OCR comparison renders three
different 150-word synthetic samples per Latin language using the checked-in Noto fonts.
Words are permuted inside each held-out window, not original prose.
Both probes use the balanced quality profile with model dictionaries enabled
and automatic page segmentation, each
at 200 and 300 DPI on the same material. Unreadable or incomplete synthetic pages fail the comparison, as do pooled
scores under 98%. Each sample permits at most one word edit per ten rendered words after accent folding.
The check counts missing, extra and substituted words separately from language identification. Each model and resolution reports per-language scores.
If both models tie across all
languages, prefer the model already installed; do not enlarge the desktop
installer just to seed a second probe. The smaller French model makes sense
for a browser with neither model cached.

These are in-domain tests on a small corpus. They are **not** a claim of
accuracy on unseen books, multilingual document selection, or mobile timing.

## Optional private book check

Run this only on an authorized local computer. The checker refuses CI,
doesn't send any data, and prints only aggregate counts. Keep both input
and output outside source control. It needs the external Poppler test tools
`pdfinfo` and `pdftoppm`, the native engine and the three pinned
`eng`, `fra` and `rus` models. It never reads the user's library or scans
directories to discover books.

1. Reserve 24 distinct books **before** training or tuning. Don't use a
   second scan, translation excerpt, chapter, or crop from a training book.
   A human records the primary language and any substantive secondary body
   language **before seeing predictions**. Exclude marginalia and stray quotes.
2. Supply only six representative pages per book, as one small, anonymized
   PDF each, `B01.pdf` through `B24.pdf`. No full books required. Use original
   page order and scale, no text substitutions. For a scope of at least 20
   pages trim the first max(2, floor(5%)) and last floor(8%), split the
   remainder into six equal index intervals and take each interval's center.
   Do not cherry-pick clear pages. Include scans, plates, difficult fonts and
   mixed layouts as sampled. Remove metadata and unrelated attachments.
   Limit a PDF to 64 MiB and each page to six megapixels at 200 DPI.
3. In the same private folder, save `manifest.json` with the following
   structure. Replace the illustrative row with all 24 rows and real
   lowercase SHA-256 digests of the six-page PDFs. `secondary` is optional.

```json
{
  "version": 1,
  "manualLabels": true,
  "heldOut": true,
  "books": [
    { "id": "B01", "sha256": "<64 lower-case hex digits>", "primary": "deu", "secondary": "fra" }
  ]
}
```

```sh
node scripts/test-ocr-language-detection-corpus.mjs --check-books /private/manifest.json
node scripts/test-ocr-language-detection-corpus.mjs --books /private/manifest.json --models /private/tessdata
```

The first command verifies count, IDs, labels, distinct sample hashes and
page counts. Each rendering uses exactly the hashed bytes over stdin, not
a later reopening of the same path. The second runs all three probes on the same pages, independent
of the labels, then scores each probe only on books whose human label belongs
to its script. `primaryMatches` counts books where the labelled language
received the most confidently identified letters. `secondaryObserved` means
at least one paragraph for the annotated second language, **not** correct
selection of a second OCR model. Abstentions remain in the denominator.
This isolates the probe baseline. It does not test the final application's
automatic script routing, orientation, page targeting, or Undo behavior.

## Native scorer parity

From the repository root, with pipe failure propagation enabled, run

```sh
set -o pipefail
node scripts/test-ocr-language-detection-corpus.mjs --parity | cargo run --locked --manifest-path native/Cargo.toml -p evb-ocr-policy --example language
node scripts/test-ocr-language-detection-corpus.mjs --pages path/to/latin-text-pages
```

The first command compares the winner, early-print and plausibility flags,
likelihood, margin and relative confidence on every complete 50- and 150-word
window, with and without accents. Both implementations read the same generated
`native/ocr-policy/src/profiles.tsv` (grams, words, marks, code in catalogue order).
The second counts pilot winners and implausible readings for UTF-8 `.txt` files
directly in the folder, one Latin OCR reading per file, ignoring accent bonuses.
These are page scores only. They do not determine whether to suggest a language.
