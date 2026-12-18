# Glyph-preservation fixtures

These crops pin small marks that B&W cleanup must keep (diacritics, dots) or
remove (isolated speckles). The harness and `bw.rs` tests check fixed marker
coordinates in each image.

| File | Source | License |
| --- | --- | --- |
| `pointed-diacritics-input.png` | G. Bergsträsser, *Neuaramäische Märchen und andere Texte aus Ma'lūla* (Leipzig, 1915), page 100 of the Internet Archive scan `neuaramischem00berguoft`, resampled to 300 dpi and cropped to 1000×300 at (150, 436). Transliteration with dots, macrons and carons over and under letters. | Public domain |
| `arabic-dots-input.png` | W. Wright, *A Grammar of the Arabic Language*, 3rd ed. (Cambridge, 1896), one crop. Arabic consonant dots. | Public domain |
| `toc-speckles-input.png` | A. Ungnad, *Syrische Grammatik mit Übungsbuch* (Munich, 1913), the start of the table of contents (PDF page 4, left leaf), taken from the 300-dpi bilevel page image, reduced 2× by block minimum to 150 dpi and cropped to 680×600. Dotted leaders, a library stamp and isolated scanner speckles. | Public domain |
| `antialiased-mixed-190dpi.png` | Synthetic 94×125 page at 190 dpi: off-white paper `(251, 244, 221)`, Pillow's default-font antialiased lines "Archival 3" at (6, 16) and "Paper sample" at (6, 38), and a blue rectangle `(18, 65)–(71, 79)`. Explicit Mixed must keep its text edges on a soft foreground. | CC0 (Pillow's default Aileron font is CC0) |
