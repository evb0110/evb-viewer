# Vercel Deployment

For the Russia mirror, use the separate [Yandex deployment command](yandex-deploy.md).

## Project

- Vercel project name: `evb-viewer-web`
- Runtime target: server-rendered Nuxt web app (`/`) with cookie-backed initial state and prerendered static pages (`/privacy`, `/robots.txt`, `/sitemap.xml`)
- Production browser domains: `web.evb-viewer.com` and
  `evb-viewer-web.vercel.app`. Both belong to this project and serve the same
  production deployment; keep the Vercel domain attached without a redirect.
- The landing's `/app` entry redirects Vercel-hosted landing pages to
  `https://evb-viewer-web.vercel.app` and other hosts to `NUXT_PUBLIC_WEB_APP_URL`
  (default `https://web.evb-viewer.com`). All localized home, feature and
  documentation pages use this relative entry, including prerendered pages.

## Repo Configuration

- Configure build and framework settings in the Vercel dashboard or API:
- Framework preset: `Nuxt.js`
- Build command: leave unset so Vercel uses the repo default `pnpm build`
- Output directory: leave unset
- Install command: leave unset unless Vercel auto-detection regresses; the default `pnpm install` is compatible with `pnpm-lock.yaml` and `pnpm-workspace.yaml`
- Development command: optional `pnpm dev:web`

## Notes

- This deploy path is for the browser app, not the Electron shell.
- The generated app serves the web workspace at `/`.
- Electron-only routes such as `/electron` are not part of the intended Vercel product surface.
- Keep `/` server-rendered at request time for production Vercel builds (with `Cache-Control: private, no-cache, max-age=0, must-revalidate` and `Vary: Cookie`). First-party state cookies (`i18n_redirected`, `nuxt-color-mode`, `evb_viewer_ui_scale`, `evb_viewer_browser_capabilities`, `evb_viewer_web_install_hint_dismissed`, and `evb_viewer_recent_files`) let the server paint the settled toolbar, theme, UI scale, install hint, and Recent Files on the first byte without hydration jumps. Do not remove these cookies or revert `/` to static prerendering on Vercel (static-only targets such as Yandex Object Storage opt into prerendering via `NUXT_PRERENDER_ROOT=1`).
- `nuxt.config.ts` writes Nitro output to `.vercel/output` for Vercel-hosted builds and local `vercel build`, which lets Vercel consume the Build Output API artifact while Electron and release flows keep using `nuxt-output/`.
- Browser Rust/WASM builds are not committed. `pnpm deploy:web` uploads the local `public/wasm/` files (run `pnpm build` or `node scripts/ensure-wasm-artifacts.mjs` first), and `pnpm build` verifies they are present in `.vercel/output/static/wasm/` during Vercel builds.
- Desktop release artifacts are intentionally written to `release/`, not `dist/`, so they cannot be mistaken for web output during Vercel deploys.
- Local Vercel link metadata lives in `.vercel/` and is gitignored.
- Vercel needs the root workspace package and the shared packages under `packages/`. The landing app is in the same workspace but remains excluded from this browser-app deploy source.
- `pnpm run check:static:assets` verifies the local deploy source stays below Vercel upload limits and that Electron, native, fixture, coverage, and other local-only paths remain excluded.

## Suggested Dashboard Settings

- Project name: `evb-viewer-web`
- Root directory: repository root
- Package manager: `pnpm`
- Production branch: `main`

## Local Verification

- `pnpm build`
- `EVB_APP_VERSION=<version> vercel build` (a hosted build refuses to start without the version that `pnpm run deploy:web` otherwise names from the release tag)

## Analytics

Both Vercel projects (browser viewer and landing) use Vercel Web Analytics. The data lives in Vercel; this repository stores none. The desktop app sends no analytics.

### Turning it on

1. In the Vercel dashboard, open each project, then Analytics, and select Enable. Vercel then serves the collector at `/_vercel/insights/*` on that project's domains. Ignore the dashboard's "Get Started" install steps: the package is already installed (a client plugin in the browser app, the Nuxt module on the landing site), and the page stays on those steps until the first visit is recorded.
2. Browser viewer only: add `NUXT_PUBLIC_ANALYTICS_ENABLED=1` to the project's Production environment variables, then redeploy with `pnpm run deploy:web:prod`. The flag is read at build time, so an existing deployment does not pick it up. Leave it unset for Preview so preview traffic is not counted.
3. The landing site needs no flag; its analytics module is always installed and starts reporting once step 1 is done.
4. Check it: open the production site in a normal browser window (ad blockers hide the request), and confirm a `POST` to a path ending in `/view` in the network panel. The script loads from a project-specific path such as `/<hash>/script.js`, not `/_vercel/insights/`. The visit appears in the dashboard within a minute or so. Automated browsers send nothing: the script skips tracking when `navigator.webdriver` is set or the user agent contains `Headless`.

### What is collected

- Page views, with query strings and fragments stripped before sending. The browser app never loads the script inside Electron.
- Browser app custom events: `document_opened` (document kind and open method) and `browser_install_hint_interacted`.
- Landing custom event: `download` for GitHub and mirror installer links.
- Custom events need a Vercel Pro or Enterprise plan. The projects are on Hobby, so the dashboard shows page views only; upgrading makes the events visible without code changes.

### Reading it

Open the project in Vercel, then Analytics. Filter by path, country, device or referrer; custom events are under Events. For questions such as "how many downloads per platform last week", open the `download` event and break it down by its properties.

### Adding an event

Call `trackWebEvent(name, properties)` from `app/utils/trackWebEvent.ts` in the browser app, or `track` from `@vercel/analytics` on the landing site. Properties must not contain file names, paths, document text or other personal data. List the new event in this section and in the privacy text (`packages/i18n-core/privacyMessages.ts` and the landing privacy page).

## Private Email CLI Deploys

- Keep Git commits authored with the GitHub no-reply address to avoid leaking a personal email in public repositories.
- Never invoke `vercel`, `vercel deploy`, or `vercel --prod` directly from this checkout. Use `pnpm run deploy:web:prod` for the browser viewer, `pnpm run deploy:landing:prod` for the landing app, or their non-`:prod` counterparts for previews.
- The repository-owned deploy command copies the source tree into a temporary directory without `.git`, preserves `.vercel/project.json`, and runs a normal remote `vercel deploy` from that clean source tree.
- It passes `--archive=tgz` by default so Vercel receives a tarball upload instead of counting each source file against the direct upload item limit.
- Its temporary source copy omits local-only directories and environment files before upload, preserves `packages/`, removes the excluded landing app from the copied workspace manifest, and removes `.vercelignore` entries that point at omitted paths. This keeps the pruned workspace installable and avoids Vercel archive-mode `ENOENT` failures.
- The copied `package.json` drops the root `prepare` hook for both targets. It stages desktop runtime binaries into `resources/`, which the deploy excludes; `pnpm build` generates the web build artifacts itself.
- This avoids sending the commit author email in Vercel CLI Git metadata, which prevents Vercel from treating the GitHub no-reply address as a separate team collaborator. The CLI's Git discovery is also bounded by `GIT_CEILING_DIRECTORIES` set to the temporary directory, so a checkout that contains `TMPDIR` (agent sessions use `.devkit/`) is not picked up either.
- Production deploys require macOS or Linux and `python3` with `fcntl` for the inherited flock. Windows supports previews. Production deploys stage with `vercel deploy --prod --skip-domain`, preserving Production build variables without assigning domains. The CLI's own stdout URL is inspected for its immutable deployment ID. Every Vercel child inherits the per-project flock, keeping production locked if its parent dies. While holding it, the command checks that production still serves the recorded predecessor, then runs `vercel promote <id>`. If another publisher won during the build, it stops and reports the deployment holding production.
- Acceptance paths run against that immutable deployment's URL, including `EVB_DEPLOY_ACCEPTANCE_URL` paths. They use `vercel curl` with the CLI's existing authentication, including automatic Deployment Protection access, and accept only HTTP 2xx without following redirects. An optional `EVB_DEPLOY_ACCEPTANCE_COMMAND` receives that URL as `EVB_DEPLOYMENT_URL`. On failure, the predecessor is promoted only if a fresh production read still names this run's ID.
- Vercel has no conditional promote. A publisher on another host can change production between the final authority read and Vercel applying either promotion or rollback. Staging removes the remote build from that window but cannot eliminate the read-to-promote race. Avoid simultaneous production commands across hosts; all production publishers must use this procedure.
- The format-2 cutover retires PID/hostname interpretation at the new lock path. A pre-format-2 record is overwritten only after acquiring the free flock. Before the first deploy with this version, the owner must make sure no deploy started from an older checkout is still running on any host. Deploys are run by hand by the owner. Older versions used session-specific TMPDIR locks, so this command cannot detect or serialize them; do not run an older checkout after cutover. Previews retain their normal alias behavior.
- If an upload fails due to a transient network error, rerun the same package command.

The landing target keeps the root workspace manifests and shared `packages/`,
includes `landing/`, and substitutes `landing/.vercel/project.json` into the
sanitized source root. The Vercel project must keep `landing` configured as its
Root Directory.
