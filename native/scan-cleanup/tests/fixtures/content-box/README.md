# Content-box detection fixtures

`right-leaf-speck-top.png` is the top 400 rows of the series title page of
G. Bergsträsser, *Neuaramäische Märchen und andere Texte aus Ma'lūla*
(Leipzig, 1915, public domain), page 5 of the Internet Archive scan
`neuaramischem00berguoft`, resampled from its measured ~420 dpi to 150 dpi
and cropped to 715×400 at (0, 250).

Its only mark above the title is a small dust speck at rows 56..59 that the
page cleanup itself discards. It pins that such a mark cannot set the crop
top: detection must report the title row (117), not the speck row. The faint
printed rule near the bottom edge is lighter than the text and stays outside
the content box.

`hollow-figure.png` is a synthetic 400×600 raster of an outlined figure whose
hollow center must stay inside the content crop.
