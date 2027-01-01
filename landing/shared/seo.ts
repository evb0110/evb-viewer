const DEFAULT_SITE_URL = 'https://evb-viewer.com';
const DEFAULT_WEB_APP_URL = 'https://web.evb-viewer.com';
const DEFAULT_GITHUB_OWNER = 'evb0110';
const DEFAULT_GITHUB_REPO = 'evb-viewer';
export const CHROME_WEB_STORE_URL = 'https://chromewebstore.google.com/detail/evb-viewer/emheppcmboellngecbpoclbkhoonkaem';
export const SEO_IMAGE_PATH = '/evb-viewer-og.png';
export const SEO_IMAGE_WIDTH = 1200;
export const SEO_IMAGE_HEIGHT = 630;

export interface ILandingLlmsTxtOptions {
    readonly siteUrl: string;
    readonly webAppUrl: string;
    readonly githubOwner?: string;
    readonly githubRepo?: string;
}

export function normalizeSiteUrl(siteUrl?: string): string {
    const trimmedSiteUrl = siteUrl?.trim() ?? '';
    const configured = trimmedSiteUrl.length > 0 ? trimmedSiteUrl : DEFAULT_SITE_URL;
    const withProtocol = /^https?:\/\//iu.test(configured) ? configured : `https://${configured}`;

    try {
        const normalized = new URL(withProtocol);
        if (normalized.protocol !== 'http:' && normalized.protocol !== 'https:') {
            return DEFAULT_SITE_URL;
        }
        normalized.hash = '';
        normalized.search = '';
        return normalized.toString().replace(/\/+$/u, '');
    } catch {
        return DEFAULT_SITE_URL;
    }
}

function normalizeCanonicalPath(path: string): string {
    if (!path || path === '/') {
        return '/';
    }

    return path.replace(/\/+$/, '');
}

export function buildAbsoluteUrl(siteUrl: string, path: string): string {
    const origin = normalizeSiteUrl(siteUrl);
    return new URL(normalizeCanonicalPath(path), `${origin}/`).toString();
}

export function buildLandingRobotsTxt(siteUrl: string): string {
    const lines = ['User-agent: *', 'Allow: /', 'Disallow: /api/', '', `Sitemap: ${buildAbsoluteUrl(siteUrl, '/sitemap.xml')}`];
    return `${lines.join('\n')}\n`;
}

export function buildLandingLlmsTxt(options: ILandingLlmsTxtOptions): string {
    const siteUrl = normalizeSiteUrl(options.siteUrl);
    const webAppUrl = normalizeSiteUrl(options.webAppUrl || DEFAULT_WEB_APP_URL);
    const githubOwner = options.githubOwner?.trim() || DEFAULT_GITHUB_OWNER;
    const githubRepo = options.githubRepo?.trim() || DEFAULT_GITHUB_REPO;
    const repoBaseUrl = `https://github.com/${githubOwner}/${githubRepo}`;
    const docsBlobBaseUrl = `${repoBaseUrl}/blob/main/docs/user`;

    const lines = [
        '# EVB Viewer',
        '',
        '> Local-first scanned-document workbench for PDF, DjVu, and image batches: native Rust scan cleanup (deskew, despeckle, binarize, crop, split spreads), offline Tesseract OCR in 36 languages including early printed books, full-text search, annotations saved in the PDF, page editing, and export to PDF, DOCX, PNG, JPG, and multi-page TIFF. Runs on macOS 14+ (Apple Silicon), Windows 10 1803+ and 11 (x64 and ARM64), Linux glibc 2.35+ .deb (x64 and ARM64), Android, and in the browser. Free and MIT licensed; documents stay on device.',
        '',
        '## Site pages',
        '',
        `- [Home and installers](${buildAbsoluteUrl(siteUrl, '/')}): Overview and platform downloads for macOS, Windows, Linux, Android, and browser.`,
        `- [Chrome extension](${CHROME_WEB_STORE_URL}): Open PDF and DjVu links from Chrome in EVB Viewer.`,
        `- [Web app](${webAppUrl}): Run the same PDF, DjVu, scan-cleanup, and OCR workspace in a browser tab with no install or account.`,
        `- [Features](${buildAbsoluteUrl(siteUrl, '/features')}): Scan cleanup, OCR, annotation, page editing, search, and export capabilities.`,
        `- [Documentation](${buildAbsoluteUrl(siteUrl, '/docs')}): Reference guide for workspace navigation, panels, OCR, exports, and shortcuts.`,
        `- [Tutorials](${buildAbsoluteUrl(siteUrl, '/tutorials')}): Short silent video and step-by-step guides for common PDF and scan workflows.`,
        `- [Privacy](${buildAbsoluteUrl(siteUrl, '/privacy')}): On-device document processing and website analytics details.`,
        '',
        '## User guides',
        '',
        `- [Project README](${repoBaseUrl}/blob/main/README.md): Platform requirements, install matrix, and architecture summary.`,
        `- [Formats, runtimes, and languages](${docsBlobBaseUrl}/formats-and-languages.md): Supported import/export formats, runtime differences, and all 36 OCR languages.`,
        `- [What scans work](${docsBlobBaseUrl}/what-scans-work.md): Scan cleanup pipeline and OCR guidance for book scans and early print.`,
        `- [In-app assistant](${docsBlobBaseUrl}/assistant.md): Optional desktop AI assistant (off by default) using your own provider account.`,
        `- [Connecting an MCP client](${docsBlobBaseUrl}/mcp-clients.md): How external MCP clients such as Claude Code or Cursor connect to the desktop app.`,
        '',
        '## Local MCP server',
        '',
        '- Available in the desktop app only; off by default and enabled in Settings under external MCP.',
        '- Binds to loopback only: `http://127.0.0.1:38671` for packaged builds (`evb_viewer`) and `http://127.0.0.1:38672` for development builds (`evb_viewer_dev`), or set `EVB_MCP_PORT`.',
        '- Requires `Authorization: Bearer <token>`; the token is stored in `agent-mcp/bearer-token` inside the app user data directory or overridden via `EVB_MCP_TOKEN`.',
        '- For stdio-only MCP clients, run the EVB Viewer executable with `--mcp-proxy` and set `EVB_MCP_URL` and `EVB_MCP_TOKEN` (older Electron proxy configs are recognized if they still point to the installed executable; otherwise reconnect with the setup guide).',
        '',
        '## Optional',
        '',
        `- [Sitemap](${buildAbsoluteUrl(siteUrl, '/sitemap.xml')}): Localized URLs across all supported landing-page languages.`,
        `- [GitHub repository](${repoBaseUrl}): MIT-licensed source code and issue tracker.`,
        `- [Latest releases](${repoBaseUrl}/releases/latest): Platform installers (signed and notarized on macOS, signed APK on Android), SHA256SUMS, and build provenance.`,
    ];

    return `${lines.join('\n')}\n`;
}
