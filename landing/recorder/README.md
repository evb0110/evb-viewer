# Landing film recorder

These scripts capture and render the landing page's films and tutorial videos. The recorder is its own pnpm install root, outside the repository workspace. A normal `pnpm install` therefore never downloads Remotion, React, webpack, Rspack or the Remotion compositor binaries.

## Install

Install the repository first, then the recorder's own packages from its lockfile:

```sh
pnpm install
pnpm --dir landing/recorder install --frozen-lockfile
```

The second install is needed for:

- `record.mjs`: Electron capture through `playwright-core`, with `dom-to-svg` bundled into the page.
- `render.mjs`: the Remotion renderer that turns captures into the landing films.
- `recordViewerWeb.mjs`: capture of the released web app through `playwright-core`.

The tutorial recipes in `guides/`, `scans/`, `reading/`, `documents-howto/`, `conversions/`, `extract-pages/` and `optimize-pdf/`, and `film/finish.mjs`, use the repository's Playwright, pdf-lib, Prettier, Valibot, esbuild and `@napi-rs/canvas`. They run after the repository install alone. Each folder's README gives its steps.

## Landing films

Record on Linux inside a private X server with a packaged build, then render. The example records and renders one variant:

```sh
xvfb-run -a -s '-screen 0 1600x1000x24' node landing/recorder/record.mjs viewer --app '/opt/EVB Viewer/evb-viewer' --locale en --theme light
node landing/recorder/render.mjs viewer --locale en --theme light
```

Omit `--locale` and `--theme` to record every pair. Captures go to `.devkit/films/capture`. The viewer flow's renders go to `.devkit/films/takes/landing` for the final pass in `film/finish.mjs`. Other flows write `landing/public/films/<flow>/` and `landing/app/films/<flow>.json`.

## Updating dependencies

Edit `package.json` and run `pnpm --dir landing/recorder install`. `pnpm-workspace.yaml` applies the repository's seven-day release hold. `package.json` repeats the repository's `ws`, `zod` and `semver` security pins, the only ones that match a recorder package. Run `pnpm --dir landing/recorder audit` after a change.
