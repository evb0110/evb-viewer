# Full-workspace tutorials

Keep one layout, one action at a time, and a visible result. The complete workspace stays on screen. A small control gets a **second view of the same native source frame** in the player, not a replacement shot, an enlarged MP4 crop, a second recording or a fake button. No captions compete with the recording: each silent chapter has a localized instruction and numbered text that also works without Play.

## Current recordings

Mobile refresh, 2026-12-15: capture the browser and Android production builds from the same viewer source (commit `c0fc60b`). The catalog has 27 guides, 38 films and nine sets of written instructions. **Phone browser** is the compact web viewer, not the Android app. Only **Android app** uses the Android-target UI. These portrait films use the v4 prefix. The existing v3 computer films (web 0.1.592) and Copy region (installed macOS app 0.1.593) are unchanged. Follow the group recipe for fixtures, gestures and output checks:

| Task                                              | Recorder                                  | Variants                                                                                              |
| ------------------------------------------------- | ----------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| Extract pages                                     | [Extraction](../extract-pages/README.md)  | Computer and Phone, both with English and Russian UI                                                  |
| Scan cleanup                                      | [Scans](../scans/README.md)               | Computer and Phone, both with English and Russian UI. Also show the scissors in a wide-toolbar still. |
| Crop, OCR, reviewed text                          | [Scans](../scans/README.md)               | Computer; separate Phone for crop                                                                     |
| Reading tools                                     | [Reading](../reading/README.md)           | Computer; separate Phone for equal widths and facing pages                                            |
| Page operations, annotations, image export, print | [Documents](../documents-howto/README.md) | Computer                                                                                              |
| Convert, repair, copy region                      | [Conversions](../conversions/README.md)   | Computer, except Mac app for copy region                                                              |
| Update the app, share a PDF                       | [Android](#android-app)                   | Android app only, both with English and Russian UI                                                    |
| Optimize                                          | [Optimize](../optimize-pdf/README.md)     | Computer                                                                                              |

A new task starts with an outcome and a written walk-through. Use generated or redistributable files in an isolated profile. Record from the released app or the exact production candidate. Publish only once the corresponding controls are available. If the menu, layout breakpoint, gesture, label or file destination changes, repeat the task and the result check before updating this table. Never borrow a phone shot for a computer instruction. Put English UI labels next to translated guidance when only English footage exists.

## Mobile sample PDFs

The illustrations are local inputs to actual PDFs, not overlays or pictures of buttons. Before recording phone extraction, phone reading layouts or Android, use an installed `cpp-renderer` skill with C++17 and uv. Review [the scene](cutter.cpp) before compiling it.

```sh
S="${CPP_RENDERER:-$HOME/.agents/skills/cpp-renderer}"
mkdir -p .devkit/harbor
for pair in "0 -.067" "1 .055" "2 -.12"; do
  set -- $pair
  uv run --script "$S/scripts/render.py" landing/recorder/guides/cutter.cpp \
    --size 768x672 --grid 6 --jobs 4 --set color="$1" --set heel="$2" -o ".devkit/harbor/cutter-$1"
done
```

Check each proof on light and dark backgrounds. The JPEG-free PDF fixtures embed the transparent PNGs. Keep the skill itself, intermediate artwork, receipts and PDFs out of the deployed files. The scan lessons retain the public-domain scan instead.

## Android app

Use a separate production Android web bundle built with `node scripts/build-android-web.mjs`. Set `ANDROID_PUBLIC` if its public asset directory is not in the default location. Run in an isolated profile with no accounts or personal files.

```sh
node landing/recorder/extract-pages/atlas.mjs phone
node landing/recorder/guides/android.mjs
node landing/recorder/guides/render.mjs .devkit/tutorials/android-{updates,share-pdf}/android/{en,ru}/story.json
node landing/recorder/guides/verify.mjs android-updates android-share-pdf
```

The recorder runs the actual Android-target UI in touch Chromium at 360 × 640 CSS pixels, 4× density. Its isolated Capacitor transport supplies only the synthetic file and idle supported updater state. No external requests, update offers, chooser targets or installation outcomes are supplied. The internal checkout version hint is hidden without moving the controls. Both films stop on the real action button. The conditional next steps in the text are not recordings of a system chooser or an Android installation. Check native behavior separately before publication.

## Render

Run from the repository root with the workspace installed. The offline tool requires Node as pinned by the project, a C++17 compiler, pkg-config, libpng, libwebp, FFmpeg (libswscale, libavutil, libx264, ffprobe) and ImageMagick 7. Capture scripts write native 4× device-pixel PNGs and a story under the local scratch directory. Example:

    node landing/recorder/guides/render.mjs .devkit/tutorials/extract-pages/computer/{en,ru}/story.json
    node landing/recorder/guides/verify.mjs extract-pages

Pass the English story first, then Russian **in the same command or sequentially**. Do not write the same slug from parallel processes. The renderer compiles and caches the small C++ compositor locally. Time is rounded cumulatively to the 24 fps clock. It draws only the keyline and pointer/touch action, keeps every shot at the same scale and emits a silent fast-start H.264 film, a WebP poster, a lossless WebP strip of the detail regions and JSON geometry. Commit the capture script, written copy, public media and manifest, never the executable, profile, raw shots or private paths.

- A story has `slug`, `view` (computer, phone, android or mac), `lang` (en or ru), CSS viewport `width` and `height`, and ordered `steps`. Keep semantic `id` values stable; readers share them. Give the same ID to another layout only if the action really is the same. Within a layout, both languages must have the same size, IDs and timing, but may use different detail regions.
- Each step contains `shots` with a PNG `file` (relative to the story) and `seconds`. `focus` and `detail` are optional `[left, top, width, height]` in CSS pixels. Use `focus` for the target and `detail` for a legible region with context, usually 230–300 pixels wide. Keep the command, tooltip and neighboring landmark intact. `pointer` and `from` set the tip coordinates. Set `click: false` for a hover or result. Use `drag` with real intermediate states for continuous gestures.
- The generated manifest in `landing/app/tutorial-media` uses encoded dimensions for the movie, **native 4×** pixel coordinates and strip offsets for details, CSS pixels for gestures and seconds for timing. Edit the story, not these numbers. Keep the translated steps in `landing/app/tutorials` in matching order, with separate phone steps where applicable. Update the matching files in `landing/public/films` together. Change the versioned filename prefix if replacing incompatible timings in a later release.

## Close-up quality

A high-DPI capture is mandatory, not an encoder setting. The C++ compositor rejects any PNG that does not match the 4× viewport. It extracts each close-up from the native RGB frame **before** shrinking the workspace or encoding H.264. Each original shot, including a captured step of a drag, has its own row. The selected video alone requests its strip, on Play or seek. The player uses the decoded video frame number and the same gesture function as the recorder for the moving pointer and contact pulse. A missing strip leaves the main film and written steps usable, not a blurry fallback.

Verify the full initial and final frames, whole action labels and adjacent context. At 14 seconds in Computer → Extract, check that the checkbox, Select page tooltip and the 3 below the thumbnail are all sharp and intact. Check both 2× desktop and 3× phone screens, fast seeking, a paused seek while the strip is loading, and expanded playback. The strip must fit within WebP's 16,383-pixel edge limit.

## Before publishing

1. Run `node landing/recorder/guides/verify.mjs` for the complete catalog. It checks actual streams, duration, frame count, fast start, matching posters, lossless detail-strip geometry and missing or obsolete files. The site build validates chapter order, translations and regions. Run the landing browser integration test as well.
2. In the built page, watch from the first frame through the result. Try 320 and 390 px, landscape and desktop. Check every action with the controls present, pause, replay, expand, seek, switch languages and follow a copied step link. Test an unavailable view, missing media and a no-script session. A generated thumbnail or a successful build is not visual signoff.
3. Separately follow the instructions **without Play**. Verify the result, including original and output files where relevant. Do not claim a paste, write, print or app handoff the recording cannot demonstrate.
4. Measure the complete staged landing archive, including the unchanged home film. Target under 90 MB compressed, stop at 100 MB. Do not send source frames to production. Verify the exact approved deployment, aliases, media bytes, byte-range playback and representative shared links. If a take fails, remove that take and its metadata together while retaining verified written instructions; restore the prior landing deployment on a shared failure.
