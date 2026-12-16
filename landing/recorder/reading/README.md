# Reading guides

Run from the project root after installing the app dependencies, Chrome and the
shared guide renderer prerequisites. For a phone recording, first render the
[sample PDF artwork](../guides/README.md#mobile-sample-pdfs). For example:

```sh
slug=equalize-widths
view=phone
node landing/recorder/reading/capture.mjs "$slug" "$view"
node landing/recorder/guides/render.mjs ".devkit/tutorials/$slug/$view/en/story.json"
```

Use `computer` for all six guides. Use `phone` only for **equalize-widths** and
**facing-pages**. These are independent compact web captures with touch gestures,
not native Android recordings. Open More tools, swipe up and select View.
No browser profile or personal documents are
needed. The default origin is the public web viewer; set `VIEWER_ORIGIN` for a
local instance or `CHROME_CHANNEL` to select another Playwright Chromium channel.

Each capture opens a fresh profile and generates a six-page PDF. It records
English controls at 4× pixel density without changing the CSS viewport.
The nine localized guides in `landing/app/tutorials` have matching chapter IDs
and separate phone instructions where applicable.
Check the full shot, the action detail at narrow playback widths and the last
frame before replacing the published assets.

## What the recorder checks

- **equalize-widths**: alternate pages in Tides are half-size. Their displayed
  widths match after enabling the option and differ again after disabling it.
- **facing-pages**: the cover stays above the spread of pages 2 and 3.
- **split-view**: scrolling in the right pane moves only the right page.
- **find-text**: BAY initially matches all six pages including BAYVIEW. After
  enabling W and searching again, three hits remain. Selecting the first goes
  to page 2.
- **bookmarks**: the downloaded PDF contains a Lagoon outline entry targeting
  page 2. Reopening the saved copy and clicking Lagoon returns to that page.
- **resume-reading**: after enabling the setting, reading page 4, closing the
  tab and reloading, opening Coast.pdf from Recent Files returns to page 4.
