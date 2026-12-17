# Dense-Otsu rescue fixtures

These line crops come from the 300-dpi bilevel page images of A. Ungnad,
*Syrische Grammatik mit Übungsbuch* (Munich, 1913, public domain), stored as
8-bit grayscale at their intrinsic resolution. They are crisp book print, so
binarization must reproduce each word's stroke weight.

- `line-01-mixed-stroke.png` (page 6: *mettol, mettul* „wegen"). [In
  Fremdwörtern dienen …) mixes italic with under-dots, roman, letter-spaced
  type and a Syriac letter. It pins the word-level stroke-neutrality oracle
  of the final CLI render and the archival-crop monochrome check.
- `line-02-body.png` (page 2: Syrische ist der ostaramäische Dialekt der
  Gegend) and `line-03-long-word.png` (page 6: griechische Vokalzeichen, die
  über oder unter den betr.) are the two line specimens used by the tracked
  stroke-weight oracle calibration manifest. `line-03-long-word.png` also
  feeds the Tesseract host-parity test.
