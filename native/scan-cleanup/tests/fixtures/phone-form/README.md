# Photographed synthetic paper form
These are generated, nonpersonal forms. No customer document, letters or
screenshots are included. Text is synthetic Armenian set in Noto Sans Armenian
with fine line rules and simulated blue curves. Soft capture is perspective
warped, shaded and blurred before an 8-bit RGB JPEG encode (quality 58, standard
chroma subsampling); the control is a sharp neutral grayscale form.

The 8-bit witness PNG is in source-image coordinates, not inferred from the
cleanup result. Values: 0 unscored, 1 solid printed glyph, 2 known open glyph
counter, 3 simulated pen core away from dark rules, 4 dark rule core. Sample
positions include distinct line sizes across multiple rows. The original binary
mask stood independent of the illumination, blur and compression stages.

This fixture checks the cases an ink-count-only test can miss: filled counters
make print less legible even while most solid pixels remain dark, and fixing
those counters by increasing a single global cutoff can erase faint handwriting.
Render the same JPEG pixels on both normal and nominal-72-DPI PDF grids.

Files: `photo-soft.jpg` is the soft photographed capture, `photo-soft-witness.png`
its witness mask, and `archival.jpg` the sharp grayscale control form.
