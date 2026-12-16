# Scan lessons

The source is the four-page public-domain Nöldeke scan from the landing film. All commands run from the repository root. The default is the released web app; set VIEWER_ORIGIN to use a staging build. The scripts create temporary browser contexts with the native file pickers disabled to exercise browser downloads. They use no customer documents or credentials.

## Scan cleanup

Use workspace dependencies, Google Chrome, Poppler, ImageMagick and the shared guides renderer.

```sh
node landing/recorder/scans/cleanup.mjs computer-en computer-ru phone-en phone-ru wide-en wide-ru
node landing/recorder/scans/cleanup-story.mjs computer-en computer-ru phone-en phone-ru
node landing/recorder/guides/render.mjs .devkit/scans-v2/clean-scans/{computer-en,computer-ru,phone-en,phone-ru}/story.json
```

The computer and phone films come from separate browser sessions at 1056 × 762 and 360 × 640 CSS pixels (4× captures). Phone uses Chrome touch emulation, not native Android. Select Scan cleanup directly from More tools. After comparing the two previews, open Controls to check the input and output counts, then use the back arrow to return to the preview. The 2× wide variants show just the optional direct toolbar shortcut as a still alongside the instructions; they are never spliced into a film.

Review the captures under .devkit/scans-v2/clean-scans in each language. Waits are condensed. Check that the preview has loaded, page counts have settled and the result message is visible. The script checks that the new copy has four pages and a different name and hash, verifies the source hash hasn't changed and reopens each PDF in a fresh browser context. Compare input/first.png and input/last.png against their result counterparts for missing edge text before approving a new render.

## Crop, OCR and DOCX

Use the same dependencies plus unzip and LibreOffice (soffice). Chrome needs network access for the German OCR model. Run the commands in order: the downloadable PDF saved after OCR is the input for both the search and Text Review.

```sh
node landing/recorder/scans/crop.mjs computer phone
node landing/recorder/scans/ocr.mjs recognize find review preview
node landing/recorder/scans/lessons.mjs crop-pages searchable-pdf review-to-docx
node landing/recorder/guides/render.mjs .devkit/scans-v2/{crop-pages/{computer,phone}-en,searchable-pdf/computer-en,review-to-docx/computer-en}/story.json
```

To refresh just the compact crop walkthrough, use `node landing/recorder/scans/crop.mjs phone`, `GUIDE_VIEW=phone node landing/recorder/scans/lessons.mjs crop-pages` and render the phone story alone.

All full-window frames, including the exported preview, are captured at 4× device density. The focus boxes are measured in CSS pixels. These films show the English web interface, with localized written instructions and English action labels supplied by the player. The capture uses real mouse and touch input. Timings are editorial: the scripts preserve intermediate frames for drags and scrolling but shorten waits for processing.

Review the following before accepting new output:

- **Crop:** the computer route fits the page height before drawing; the phone route needs scroll gestures in the tools menu and the scope dialog. Both verify the four-page download with pdfinfo, checking the first page’s CropBox has shrunk while its MediaBox and both boxes on the next page are unchanged. Compare the left and right edges in the saved page against the source. A crop hides margins; it does not erase their contents.
- **Search:** the real progress chip should show a page count, followed by completion. The downloaded file is named searchable.pdf for this recording. The script checks the downloaded text layer with pdftotext, reopens the file, finds two hits for Edessa and selects the first. Recheck its highlight in the scan.
- **Review:** the script changes the second occurrence of jacobitische, where OCR read the initial letter as a parenthesis and a space. It checks the corrected phrase in the exported DOCX XML. The final frame is a preview of that actual document, converted to HTML with a fresh, isolated LibreOffice profile and rendered in Chrome. It is not a mock Word window or a claim that the PDF was edited.

The scripts write session evidence and story.json below .devkit/scans-v2/<slug>/<view>-en. Review measured coordinates and localized copy again if the layout or recognition results change. Do not publish source frames, downloaded files or scratch profiles.
