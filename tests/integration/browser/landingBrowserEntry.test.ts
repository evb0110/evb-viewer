import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp, readFile, rm} from 'node:fs/promises';
import {createServer, type Server as HttpsServer} from 'node:https';
import type {AddressInfo} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {afterAll, beforeAll, expect, it, vi} from 'vitest';
import type {Browser} from 'playwright';
import {CHROME_WEB_STORE_URL} from '@landing/app/constants/chromeWebStoreUrl';
import {CLIENT_PROFILE_COOKIE_KEY} from '@landing/shared/clientProfileCookie';
import {buildNuxtDevServerEnv} from '@scripts/electron-run/electronRunLaunchConfig';
import {findFreePort, killProcessTree} from '@scripts/electron-run/electronRunProcessTree';
import {closeChromiumBrowser, connectOrLaunchChromium} from './browserIntegrationChromium';

const MOCK_GITHUB_RELEASE = {
    tag_name: 'v0.1.534',
    name: 'EVB Viewer v0.1.534',
    published_at: '2026-12-01T00:00:00Z',
    html_url: 'https://github.com/evb0110/evb-viewer/releases/tag/v0.1.534',
    draft: false,
    prerelease: false,
    assets: [
        {
            id: 1,
            name: 'EVB-Viewer-0.1.534-arm64.dmg',
            browser_download_url: 'https://github.com/evb0110/evb-viewer/releases/download/v0.1.534/EVB-Viewer-0.1.534-arm64.dmg',
            size: 100_000_000,
            updated_at: '2026-12-01T00:00:00Z',
            content_type: 'application/octet-stream',
        },
        {
            id: 2,
            name: 'EVB-Viewer-Setup-0.1.534-x64.exe',
            browser_download_url: 'https://github.com/evb0110/evb-viewer/releases/download/v0.1.534/EVB-Viewer-Setup-0.1.534-x64.exe',
            size: 110_000_000,
            updated_at: '2026-12-01T00:00:00Z',
            content_type: 'application/octet-stream',
        },
        {
            id: 3,
            name: 'EVB-Viewer-Setup-0.1.534-arm64.exe',
            browser_download_url: 'https://github.com/evb0110/evb-viewer/releases/download/v0.1.534/EVB-Viewer-Setup-0.1.534-arm64.exe',
            size: 108_000_000,
            updated_at: '2026-12-01T00:00:00Z',
            content_type: 'application/octet-stream',
        },
        {
            id: 4,
            name: 'EVB-Viewer-0.1.534-amd64.deb',
            browser_download_url: 'https://github.com/evb0110/evb-viewer/releases/download/v0.1.534/EVB-Viewer-0.1.534-amd64.deb',
            size: 95_000_000,
            updated_at: '2026-12-01T00:00:00Z',
            content_type: 'application/octet-stream',
        },
    ],
};

let server: ReturnType<typeof spawn>;
let mockGithubServer: HttpsServer;
let mockCertDir: string;
let browser: Browser;
let origin: string;
let output = '';

beforeAll(async () => {
    mockCertDir = await mkdtemp(join(tmpdir(), 'evb-landing-github-tls-'));
    const keyPath = join(mockCertDir, 'key.pem');
    const certPath = join(mockCertDir, 'cert.pem');
    execFileSync(
        'openssl',
        [
            'req',
            '-x509',
            '-newkey',
            'rsa:2048',
            '-nodes',
            '-keyout',
            keyPath,
            '-out',
            certPath,
            '-days',
            '1',
            '-subj',
            '/CN=127.0.0.1',
            '-addext',
            'subjectAltName=IP:127.0.0.1',
        ],
        {stdio: 'ignore'},
    );
    const [key, cert] = await Promise.all([readFile(keyPath), readFile(certPath)]);
    mockGithubServer = createServer({key, cert}, (req, res) => {
        if (req.url?.startsWith('/repos/evb0110/evb-viewer/releases')) {
            res.writeHead(200, {'content-type': 'application/json'});
            res.end(JSON.stringify([MOCK_GITHUB_RELEASE]));
            return;
        }
        res.writeHead(404, {'content-type': 'application/json'});
        res.end('{"message":"Not Found"}');
    });
    mockGithubServer.listen(0, '127.0.0.1');
    await once(mockGithubServer, 'listening');
    const mockGithubPort = (mockGithubServer.address() as AddressInfo).port;

    const port = await findFreePort();
    origin = `http://127.0.0.1:${port}`;
    const env = buildNuxtDevServerEnv(process.env, port, `landing-entry-${process.pid}`);
    const capture = (chunk: Buffer) => {
        output = `${output}${chunk.toString()}`.slice(-10_000);
    };
    server = spawn(process.execPath, [resolve('node_modules/nuxt/bin/nuxt.mjs'), 'build'], {
        cwd: resolve('landing'),
        env: {
            ...env,
            NITRO_PRESET: 'node-server',
        },
        stdio: ['ignore', 'pipe', 'pipe'],
    });
    server.stdout?.on('data', capture);
    server.stderr?.on('data', capture);
    const [buildStatus] = await once(server, 'close');
    expect(buildStatus, output).toBe(0);
    server = spawn(process.execPath, [resolve('landing/.output/server/index.mjs')], {
        cwd: resolve('landing'),
        env: {
            ...env,
            NITRO_HOST: '127.0.0.1',
            NITRO_PORT: String(port),
            NODE_EXTRA_CA_CERTS: certPath,
            NUXT_GITHUB_API_BASE: `https://127.0.0.1:${mockGithubPort}`,
            NUXT_RELEASE_MIRROR_BASE_URL: 'off',
        },
        stdio: ['ignore', 'pipe', 'pipe'],
    });
    server.stdout?.on('data', capture);
    server.stderr?.on('data', capture);
    await once(server, 'spawn');
    await vi.waitFor(
        async () => {
            if (server.exitCode !== null) {
                throw new Error(output);
            }
            const status = await fetch(`${origin}/`)
                .then((response) => response.status)
                .catch(() => 0);
            expect(status, output).toBe(200);
        },
        {timeout: 90_000},
    );
    browser = await connectOrLaunchChromium();
}, 180_000);

afterAll(async () => {
    try {
        await closeChromiumBrowser(browser);
    } finally {
        if (server?.pid) {
            await killProcessTree(server.pid);
        }
        if (mockGithubServer) {
            await new Promise<void>((resolveClose) => mockGithubServer.close(() => resolveClose()));
        }
        if (mockCertDir) {
            await rm(mockCertDir, {recursive: true, force: true});
        }
    }
});

// Exercise the local landing server and its redirect with trusted clicks.
it.each(['evb-viewer.vercel.app', 'evb-viewer.com'])(
    'keeps browser entry links on the matching host for %s',
    async (hostname) => {
        const context = await browser.newContext();
        const page = await context.newPage();
        let closing = false;
        try {
            // Context routes also intercept the popup's initial /app request.
            await context.route(`https://${hostname}/**`, async (route) => {
                if (route.request().headers()['sec-purpose'] === 'prefetch') {
                    await route.abort().catch(() => {});
                    return;
                }
                const url = new URL(route.request().url());
                try {
                    const response = await route.fetch({
                        url: `${origin}${url.pathname}${url.search}`,
                        headers: {
                            ...route.request().headers(),
                            host: hostname,
                        },
                        maxRedirects: 0,
                    });
                    await route.fulfill({response});
                } catch (error) {
                    if (
                        !(closing || page.isClosed()) ||
                        !(
                            error instanceof Error &&
                            /ECONNRESET|ERR_ABORTED|Target page, context or browser has been closed/u.test(error.message)
                        )
                    ) {
                        throw error;
                    }
                }
            });
            for (const hostname of ['web.evb-viewer.com', 'evb-viewer-web.vercel.app']) {
                await context.route(`https://${hostname}/**`, (route) =>
                    route.fulfill({
                        contentType: 'text/html',
                        body: '<!doctype html><title>Navigation destination</title>',
                    }),
                );
            }
            await page.route('**/api/releases/latest', (route) =>
                route.fulfill({
                    status: 503,
                    contentType: 'application/json',
                    body: '{"statusMessage":"Release lookup is outside this navigation test"}',
                }),
            );
            const expectedHost = hostname.endsWith('.vercel.app') ? 'evb-viewer-web.vercel.app' : 'web.evb-viewer.com';
            for (const locale of ['', '/ru']) {
                for (const path of ['', '/features', '/docs']) {
                    const response = await page.goto(`https://${hostname}${locale}${path}`);
                    expect(response?.status(), await page.locator('body').innerText()).toBe(200);
                    const label = locale ? 'Использовать в браузере' : 'Use in browser';
                    const link = page.getByRole('link', {
                        name: label,
                        exact: true,
                    });
                    await expect.poll(() => link.isVisible(), {message: await page.locator('body').innerText()}).toBe(true);
                    const popupReady = context.waitForEvent('page');
                    await link.click();
                    const popup = await popupReady;
                    try {
                        await popup.waitForLoadState();
                        expect(new URL(popup.url()).hostname, `${hostname}${locale}${path}`).toBe(expectedHost);
                    } finally {
                        await popup.close();
                    }
                }
            }
        } finally {
            closing = true;
            try {
                await page.unrouteAll({behavior: 'wait'});
                await context.unrouteAll({behavior: 'wait'});
            } finally {
                await context.close();
            }
        }
    },
    120_000,
);

it('exposes Chrome Web Store links on the installer switcher, features, and docs pages', async () => {
    const context = await browser.newContext();
    try {
        const page = await context.newPage();

        for (const [localePrefix, buttonLabel, storeAriaLabel] of [
            ['', 'Chrome extension', 'Get EVB Viewer from Chrome Web Store'],
            ['/ru', 'Расширение Chrome', 'Установить EVB Viewer из Chrome Web Store'],
        ] as const) {
            for (const path of ['', '/features', '/docs']) {
                const response = await page.goto(`${origin}${localePrefix}${path}`);
                expect(response?.status(), `${localePrefix}${path}`).toBe(200);
                const link = page.getByRole('link', {
                    name: buttonLabel,
                    exact: true,
                });
                await expect.poll(() => link.isVisible(), {message: `${localePrefix}${path}`}).toBe(true);
                expect(await link.getAttribute('href'), `${localePrefix}${path}`).toBe(CHROME_WEB_STORE_URL);
            }

            await page.goto(`${origin}${localePrefix || '/'}`);
            const chromeTab = page.getByRole('button', {
                name: 'Chrome',
                exact: true,
            });
            await expect.poll(() => chromeTab.isVisible(), {message: `${localePrefix}/`}).toBe(true);
            await chromeTab.click();

            const storeCard = page.getByRole('link', {
                name: storeAriaLabel,
                exact: true,
            });
            await expect.poll(() => storeCard.isVisible(), {message: `${localePrefix}/`}).toBe(true);
            expect(await storeCard.getAttribute('href'), `${localePrefix}/`).toBe(CHROME_WEB_STORE_URL);
        }
    } finally {
        await context.close();
    }
});

it('renders release, platform installer, and theme poster on SSR with zero hydration layout shift', async () => {
    const macUa = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36';
    const ssrResponse = await fetch(`${origin}/`, {
        headers: {
            'user-agent': macUa,
            'sec-ch-ua-platform': '"macOS"',
            'sec-ch-ua-arch': '"arm"',
        },
    });
    expect(ssrResponse.status).toBe(200);
    expect(ssrResponse.headers.get('cache-control')).toBe('private, no-store, max-age=0');
    expect(ssrResponse.headers.get('accept-ch')).toContain('Sec-CH-UA-Platform');
    expect(ssrResponse.headers.get('accept-ch')).toContain('Sec-CH-Prefers-Color-Scheme');
    const setCookies = ssrResponse.headers.getSetCookie?.() ?? [];
    expect(setCookies.some((cookie) => cookie.includes('evb_release_cohort=') && cookie.includes('Path=/'))).toBe(true);

    const ssrHtml = await ssrResponse.text();
    expect(ssrHtml).toContain('v0.1.534');
    expect(ssrHtml).toContain('Apple Silicon');
    expect(ssrHtml).toContain('Recommended');
    expect(ssrHtml).toContain('/films/viewer/en-light-poster.jpg');
    expect(ssrHtml).not.toContain('Loading latest release links...');

    const darkSsrResponse = await fetch(`${origin}/`, {
        headers: {
            'user-agent': macUa,
            cookie: `nuxt-color-mode=dark; ${CLIENT_PROFILE_COOKIE_KEY}=macos-arm64`,
        },
    });
    expect(darkSsrResponse.status).toBe(200);
    const darkSsrHtml = await darkSsrResponse.text();
    expect(darkSsrHtml).toContain('/films/viewer/en-dark-poster.jpg');
    expect(darkSsrHtml).toContain('data-theme="dark"');
    expect(darkSsrHtml).toContain('Apple Silicon');

    const fontResponse = await fetch(`${origin}/fonts/space-grotesk-latin.woff2`);
    expect(fontResponse.status).toBe(200);
    expect(fontResponse.headers.get('cache-control')).toBe('public, max-age=86400, stale-while-revalidate=604800');

    const context = await browser.newContext({
        viewport: {width: 1440, height: 900},
    });
    try {
        await context.addInitScript(() => {
            (window as Window & {__clsTotal?: number}).__clsTotal = 0;
            new PerformanceObserver((list) => {
                for (const entry of list.getEntries() as Array<PerformanceEntry & {hadRecentInput?: boolean; value?: number}>) {
                    if (!entry.hadRecentInput && typeof entry.value === 'number') {
                        (window as Window & {__clsTotal?: number}).__clsTotal =
                            ((window as Window & {__clsTotal?: number}).__clsTotal ?? 0) + entry.value;
                    }
                }
            }).observe({type: 'layout-shift', buffered: true});
        });

        const page = await context.newPage();
        const hydrationMessages: string[] = [];
        page.on('console', (message) => {
            const text = message.text();
            if (/hydration/iu.test(text)) {
                hydrationMessages.push(text);
            }
        });

        await page.goto(`${origin}/`, {waitUntil: 'load'});
        await page.evaluate(async () => {
            await document.fonts.ready;
            await new Promise((resolveFrame) => requestAnimationFrame(() => requestAnimationFrame(resolveFrame)));
        });

        await expect
            .poll(async () => {
                const cookies = await context.cookies(origin);
                return cookies.find((cookie) => cookie.name === CLIENT_PROFILE_COOKIE_KEY)?.value ?? '';
            })
            .toMatch(/^(macos|windows|linux)-(arm64|x64|universal|unknown)$/u);

        const initialCls = await page.evaluate(() => (window as Window & {__clsTotal?: number}).__clsTotal ?? -1);
        expect(initialCls).toBe(0);
        expect(hydrationMessages).toEqual([]);

        // Reloading with persisted cookies (including dark theme) keeps CLS at 0 and renders dark immediately.
        await context.addCookies([
            {
                name: 'nuxt-color-mode',
                value: 'dark',
                url: origin,
            },
        ]);
        await page.goto(`${origin}/`, {waitUntil: 'load'});
        await page.evaluate(async () => {
            await document.fonts.ready;
            await new Promise((resolveFrame) => requestAnimationFrame(() => requestAnimationFrame(resolveFrame)));
        });

        const darkCls = await page.evaluate(() => (window as Window & {__clsTotal?: number}).__clsTotal ?? -1);
        expect(darkCls).toBe(0);
        expect(await page.evaluate(() => document.documentElement.classList.contains('dark'))).toBe(true);
        expect(hydrationMessages).toEqual([]);
    } finally {
        await context.close();
    }
});
