# Chrome extension

The extension makes EVB Viewer Chrome's viewer for PDF and DjVu documents. It
packages the browser workspace as an extension page, so every browser feature
(annotations, page editing, OCR, scan cleanup, DjVu conversion) works on a
document opened from a link, without visiting the website.

## Build and load

```sh
pnpm run build:chrome-extension
```

The default build uses attested WASM from successful CI on a clean checkout. For local development, pass `--local-wasm`.

This writes `dist-chrome-extension/unpacked/` and a zip of it for the Chrome Web
Store. `--skip-app-build` repackages the last workspace build when only files in
this package changed.

The build names its version from the newest release tag on origin, as
`pnpm run deploy:web` does (`scripts/lib/release-version.mjs`); `package.json`
holds the real version only inside release builds. A build past the tag adds
the commits since it as Chrome's fourth number (`0.1.530.26`, shown as
`0.1.530+<commit>`), so each later upload outranks the last in the Chrome Web
Store. `EVB_APP_VERSION` overrides it.

To try it, open `chrome://extensions`, turn on Developer mode, choose **Load
unpacked** and select `dist-chrome-extension/unpacked`. To open local files,
turn on **Allow access to file URLs** in the extension's details; to use it in
Incognito windows (configured as `"incognito": "split"`), turn on **Allow in
Incognito**. Chrome gives no extension either access by itself.

## How a document reaches the viewer

1. The service worker (`src/serviceWorker.ts`) installs redirect rules
   (`src/documentRedirectRules.ts`) that match a top-level GET response by its
   headers: `application/pdf`, a DjVu type, or a generic binary type on a URL
   ending in `.pdf`, `.djvu` or `.djv`. A response sent as an attachment stays
   a download, and a form's POST stays with Chrome, because it cannot be
   fetched again.
2. A matching response is redirected to `open.html` with the document URL as
   its raw query. The open page (`src/openPage.ts`) moves it into the viewer
   page's encoded `file` parameter (`packages/contracts/browserExtensionLaunch.ts`).
3. The viewer page is the workspace build (`EVB_BROWSER_EXTENSION_BUILD=1` in
   `nuxt.config.ts`). While downloading, the startup tab shows the file's name,
   transfer progress and ETA (when an identity-encoded `Content-Length` is
   available), with **Open in Chrome** and **Cancel** actions.
   `app/platform/browser-api/openBrowserExtensionDocument.ts` fetches the document
   with the site's cookies, checks its signature from the response's first
   bytes, streams the rest into the document store as it downloads, a bounded
   batch at a time, and opens it once stored. A cancelled or failed download
   leaves no stored document. The `file` parameter stays readable in the address
   bar, so it shows where the document came from and a bookmark opens it again.
   Once the document opens, the page's history entry remembers the stored copy
   so a reload shows it again without fetching it; a window opened from the
   workspace drops the `file` parameter.
4. When the response is not a PDF or DjVu document, cannot be fetched, or the
   user clicks **Open in Chrome**, the viewer asks the service worker to let
   Chrome open that URL in the tab. One-time, single-use, or referer-restricted
   download links cannot be refetched after Chrome's redirect discards the first
   response.

Local files never reach the network rules: the service worker sends a `file:`
navigation to the viewer page when the user allowed file access.

A stored document has no user-selected filesystem folder, so the status bar's folder button
saves it to the Downloads folder through Chrome's downloads and shows it there
(`app/platform/browser-api/showBrowserDocumentInDownloads.ts`). Each revision
is saved once; a later click shows the same download.

## Document storage

The extension uses the browser's document store
on its own origin: one OPFS directory per document, with a Web Lock held by its
window. Revision bytes and drafts commit through the manifest. File handles
stay in IndexedDB; downloads acknowledge the dispatched bytes. All viewer pages
on the extension origin share this store.

## Permissions

| Permission | Why |
| --- | --- |
| `declarativeNetRequestWithHostAccess`, host access to all sites | Redirect PDF and DjVu responses from any site, and fetch them again with the site's cookies. |
| `downloads` | Save a document to the Downloads folder and show it there when the status bar's folder button is clicked. |
| `webNavigation` | Send local PDF and DjVu files to the viewer, and end a tab's hand-back to Chrome when it navigates on. |
| `storage` | Remember, for the browser session, which tabs Chrome opens itself. |
| `unlimitedStorage` | Keep opened documents, OCR models and recovery data, as the website does. |

## Extension page rules

Extension pages run only script files packaged with the extension and refuse
any file or folder in the package root whose name starts with `_`. The build
therefore places Nuxt's output under `assets/`, moves each inline script of
`index.html` into its own file, leaves out the import map and the inline head
scripts the client would add again, and fails if either rule is broken.

The manifest's `cross_origin_opener_policy` and `cross_origin_embedder_policy`
make extension pages cross-origin isolated, as the hosted app is, so scan
cleanup runs its threaded engine there. Documents still open from any site and
from `file://`: the extension reads them with its host permissions, which do
not need the site to send CORS or `Cross-Origin-Resource-Policy` headers.
