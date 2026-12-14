# Reading guides

From the project root, with Chromium installed for Playwright, FFmpeg, uv, Poppler
and cpp-renderer installed in the default skills directory:

```sh
node landing/recorder/reading/capture.mjs
node landing/recorder/reading/resume.mjs
sh landing/recorder/reading/art.sh
uv run --script landing/recorder/reading/film.py
```

The script opens generated PDFs in the public browser app (override with
`VIEWER_ORIGIN`) and measures the real mixed-width pages and facing layout in
desktop and touch viewports. Coast and Tides use the same artwork, but every
other page in Tides is scaled by half. The small sheets beside the footage use
the same PDF page textures and the extraction guide's C++ surface renderer in
an isolated staging area. No user files or settings are used.

The UI captures are English; localized instructions and timed tracks use each
locale's product terminology. To render one guide, pass its slug to film.py.
Inspect the encoded MP4 at each cue before publication: fixed framing and
pointer targets depend on the current UI. The final assets contain no audio.

The desktop split-view example scrolls only the right pane and checks that
the left page never moved. The sidebar search runs again after enabling W:
BAY matches six pages before filtering, but only 2, 4 and 6 afterward.
The bookmark demonstration uses page 2. The script opens the downloaded
copy and checks the saved outline's name and exact page reference. The
compact browser test checks the editing controls and menu; it does not
exercise native file pickers.

Run `node landing/recorder/reading/resume.mjs` after capture.mjs and before
film.py for the resume-reading guide. The test uses a clean browser context,
enables the reading preference, jumps to page 4, closes the tab, reloads and
reopens the synthetic PDF from Recent Files. It checks the returned page
rather than relying on a saved setting alone.
