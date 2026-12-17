# Split and layout fixtures

`fixtures.json` lists the expected split decision, family, effective DPI and,
for spreads, the expected cutter position of every image here. Each image is a
downscaled page or spread from a public-domain printed book, or a page we
rendered from our own text.

## Sources

| Files | Source | License |
| --- | --- | --- |
| `hard-01-digital-rtl-wide.png`, `hard-05-digital-two-column.png`, `hard-06-digital-dict.png`, `hard-09-digital-list.png` | Rendered by Chromium from text written for this repository (pointed Hebrew from Genesis 1, invented dictionary and list entries) | Synthetic, project license |
| `hard-02-dict-bilingual.png` | J. W. Redhouse, *A Lexicon, English and Turkish* (London, 1884), one page | Public domain |
| `hard-03-dict-aramaic.png` | *A Dictionary of the Targumim, the Talmud Babli and Yerushalmi, and the Midrashic Literature* (London/New York, 1903), one page | Public domain |
| `hard-04-dict-two-column.png` | A. J. Maclean, *A Dictionary of the Dialects of Vernacular Syriac* (Oxford, 1901), one page | Public domain |
| `hard-07-grammar-dense.png` | G. W. Thatcher, *Arabic Grammar of the Written Language* (Heidelberg, 1922), one dense page of grammar text with Arabic examples | Public domain in the United States (published 1922) |
| `hard-08-sparse-word-lists.png` | E. B. Soane, *Grammar of the Kurmanji or Kurdish Language* (London, 1913), one page | Public domain |
| `hard-10-grammar-neo-aramaic.png` | Th. Nöldeke, *Grammatik der neusyrischen Sprache* (Leipzig, 1868), one page | Public domain |
| `spread-grammar-01.png`, `spread-grammar-02.png`, `spread-grammar-03.png`, `spread-grammar-04.png`, `spread-grammar-05.png`, `spread-grammar-06.png` | G. Bergsträsser, *Hebräische Grammatik*, Teil I (Leipzig, 1918) and Teil II (1929), six spreads | Public domain (author died 1933) |
| `spread-bilevel-edge-01.png`, `spread-bilevel-edge-02.png`, `spread-bilevel-edge-03.png`, `spread-bilevel-edge-04.png`, `spread-bilevel-edge-05.png`, `spread-bilevel-edge-06.png`, `spread-dict-01.png` | A. Ungnad, *Syrische Grammatik mit Übungsbuch* (Munich, 1913), bilevel spreads cropped to the paper plus a thin strip of the black scanner bed at the bottom and right edges; `spread-dict-01` is a glossary spread | Public domain |
| `spread-polyglot-01.png`, `spread-polyglot-02.png`, `spread-polyglot-03.png`, `spread-polyglot-04.png`, `spread-polyglot-05.png`, `spread-polyglot-06.png` | B. Walton (ed.), *Biblia Sacra Polyglotta*, vol. 3 (London, 1657), six spreads | Public domain |
| `spread-soft-gutter-01.png`, `spread-soft-gutter-02.png`, `spread-soft-gutter-03.png`, `spread-soft-gutter-04.png`, `spread-soft-gutter-sparse-leaf-01.png` | H. F. Whish, *Clavis Syriaca* (London, 1883), gray text spreads with a soft gutter (pages 10, 19, 22 and 89 of the scan), plus the title spread, whose nearly empty verso faces the printed title page | Public domain |

The spread cutter ratios in `fixtures.json` were measured as the brightness
edge of the physical fold, not taken from detector output.
