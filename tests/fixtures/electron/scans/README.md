# Real scanned pages

Small scans of real, public-domain books for tests that need what a scanner
produces: paper tone, a dark border, uneven ink and mixed scripts.

- `reckendorf-1895-scan-2-pages.pdf`: pages 18 and 19 of H. Reckendorf,
  *Die syntaktischen Verhältnisse des Arabischen* (Leiden, 1895). German text
  with Arabic quotations, RGB JPEG at 123 dpi. The original JPEG streams are
  kept byte for byte; the source PDF's hidden OCR layer is dropped so the file
  is a raw image-only scan.
- `reckendorf-1895-scan-1-page.pdf`: page 20 of the same book, built the same
  way.

Rebuild a page with `pdfimages -j` on the source page and
`img2pdf -s 123dpi page.jpg -o out.pdf`.
