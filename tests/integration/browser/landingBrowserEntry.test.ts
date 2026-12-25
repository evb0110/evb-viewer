import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { existsSync } from 'node:fs';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer, type Server as HttpsServer } from 'node:https';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterAll, beforeAll, expect, it, vi } from 'vitest';
import type { Browser, Page } from 'playwright';
import { buildNuxtDevServerEnv } from '@scripts/electron-run/electronRunLaunchConfig';
import { findFreePort, killProcessTree } from '@scripts/electron-run/electronRunProcessTree';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';

const apkName = 'EVB-Viewer-0.1.534-android-arm64.apk';
const apkDigest = 'b'.repeat(64);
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
        { stdio: 'ignore' },
    );
    const [key, cert] = await Promise.all([readFile(keyPath), readFile(certPath)]);
    let mockGithubPort = 0;
    mockGithubServer = createServer({ key, cert }, (req, res) => {
        if (req.url === `/evb0110/evb-viewer/releases/download/v0.1.534/${apkName}`) {
            res.writeHead(302, {
                location: `https://127.0.0.1:${mockGithubPort}/signed-cdn/${apkName}`,
            });
            res.end();
            return;
        }
        if (req.url === `/signed-cdn/${apkName}`) {
            res.writeHead(200, {
                'content-disposition': `attachment; filename="${apkName}"`,
                'content-type': 'application/vnd.android.package-archive',
            });
            res.end('PKmockapk');
            return;
        }
        if (req.url === '/SHA256SUMS') {
            res.writeHead(200, { 'content-type': 'text/plain' });
            res.end(apkDigest + '  ' + apkName + '\n' + apkDigest + '  EVB-Viewer-0.1.534-arm64.dmg\n');
            return;
        }
        if (req.url?.startsWith('/repos/evb0110/evb-viewer/releases')) {
            res.writeHead(200, { 'content-type': 'application/json' });
            res.end(JSON.stringify([MOCK_GITHUB_RELEASE]));
            return;
        }
        res.writeHead(404, { 'content-type': 'application/json' });
        res.end('{"message":"Not Found"}');
    });
    mockGithubServer.listen(0, '127.0.0.1');
    await once(mockGithubServer, 'listening');
    mockGithubPort = (mockGithubServer.address() as AddressInfo).port;

    MOCK_GITHUB_RELEASE.assets.push(
        {
            id: 5,
            name: apkName,
            browser_download_url: 'https://github.com/evb0110/evb-viewer/releases/download/v0.1.534/' + apkName,
            size: 100_000,
            updated_at: '2026-12-01T00:00:00Z',
            content_type: 'application/vnd.android.package-archive',
        },
        {
            id: 6,
            name: 'SHA256SUMS',
            browser_download_url: 'https://127.0.0.1:' + mockGithubPort + '/SHA256SUMS',
            size: 100_000,
            updated_at: '2026-12-01T00:00:00Z',
            content_type: 'application/octet-stream',
        },
    );

    const port = await findFreePort();
    origin = `http://127.0.0.1:${port}`;
    const env = buildNuxtDevServerEnv(process.env, port, `landing-entry-${process.pid}`);
    const capture = (chunk: Buffer) => {
        output = `${output}${chunk.toString()}`.slice(-10_000);
    };
    const serverEntryPath = resolve('landing/.output/server/index.mjs');
    const reuseBuild = process.env.EVB_LANDING_REUSE_BUILD === '1' && existsSync(serverEntryPath);
    if (!reuseBuild) {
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
    }
    server = spawn(process.execPath, [serverEntryPath], {
        cwd: resolve('landing'),
        env: {
            ...env,
            NITRO_HOST: '127.0.0.1',
            NITRO_PORT: String(port),
            NODE_EXTRA_CA_CERTS: certPath,
            NUXT_GITHUB_API_BASE: `https://127.0.0.1:${mockGithubPort}`,
            NUXT_GITHUB_DOWNLOAD_BASE: `https://127.0.0.1:${mockGithubPort}`,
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
        { timeout: 90_000 },
    );
    browser = await connectOrLaunchChromium();
});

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
            await rm(mockCertDir, { recursive: true, force: true });
        }
    }
});

// Exercise the local landing server and its redirect with trusted clicks.
it.each(['evb-viewer.vercel.app', 'evb-viewer.com'])('keeps browser entry links on the matching host for %s', async (hostname) => {
    const context = await browser.newContext();
    const page = await context.newPage();
    let closing = false;
    try {
        // Context routes also intercept the popup's initial /app request.
        await context.route(`https://${hostname}/**`, async (route) => {
            if (closing || page.isClosed()) {
                return;
            }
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
                if (closing || page.isClosed()) {
                    return;
                }
                await route.fulfill({ response });
            } catch (error) {
                if (
                    !(closing || page.isClosed()) ||
                    !(
                        error instanceof Error &&
                        /ECONNRESET|ERR_ABORTED|Route is already handled|Target page, context or browser has been closed/u.test(
                            error.message,
                        )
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
                await expect.poll(() => link.isVisible(), { message: await page.locator('body').innerText() }).toBe(true);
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
            await page.unrouteAll({ behavior: 'ignoreErrors' });
            await context.unrouteAll({ behavior: 'ignoreErrors' });
        } finally {
            await context.close();
        }
    }
});

it.each([
    ['Android', 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/130.0.0.0 Mobile Safari/537.36'],
    ['iOS', 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148 Safari/604.1'],
    ['ChromeOS', 'Mozilla/5.0 (X11; CrOS x86_64 15662.0.0) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36'],
])('offers the right installation path on %s', async (platform, userAgent) => {
    const context = await browser.newContext({ userAgent, viewport: { width: 390, height: 844 }, isMobile: platform !== 'ChromeOS' });
    try {
        const page = await context.newPage();
        await page.goto(origin);
        const installers = page.locator('#installers');
        await installers.getByRole('button', { name: 'Android' }).waitFor();
        if (platform === 'Android') {
            const download = installers.getByRole('link', { name: 'Download for Android' });
            expect(await download.getAttribute('href')).toBe('/api/releases/download/v0.1.534/' + apkName);
            expect(await download.getAttribute('download')).toBe(apkName);
            expect(await download.innerText()).toContain('Download for Android');
            expect(await download.innerText()).toMatch(/recommended/iu);
            await installers.getByText('Install and verify the APK').click();
            await installers.getByText(apkDigest).waitFor();
            expect(await installers.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
            await installers.getByRole('button', { name: 'Linux' }).click();
            await installers.locator('a[href$=".deb"]').waitFor();
            expect(await installers.getByText(apkDigest).count()).toBe(0);
            await page.goto(origin + '/features');
            await page.getByText('Signed APK, in-app updates').waitFor();
            await page.goto(origin + '/docs');
            await page.getByText('Installing on Android').waitFor();
        } else if (platform === 'iOS') {
            expect(await installers.getByRole('link', { name: 'On iPhone or iPad, use the web app.' }).getAttribute('href')).toBe('/app');
        } else {
            await installers.getByRole('link', { name: 'Get EVB Viewer from Chrome Web Store' }).waitFor();
        }
    } finally {
        await context.close();
    }
});

it('keeps the Russian Mac installer and browse link in place while release data loads', async () => {
    const context = await browser.newContext({
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/18.0 Safari/605.1.15',
        viewport: { width: 1440, height: 960 },
    });
    const release = Promise.withResolvers<void>();
    try {
        const page = await context.newPage();
        await page.route('**/api/releases/latest', async (route) => {
            await release.promise;
            await route.continue();
        });
        const request = page.waitForRequest('**/api/releases/latest');
        await page.goto(origin + '/ru', { waitUntil: 'domcontentloaded' });
        await request;
        await page.evaluate(() => document.fonts.ready.then(() => true));
        const panel = page.locator('#installers');
        const positions = () =>
            panel.evaluate((element) => {
                const top = element.getBoundingClientRect().top;
                return ['.installer-platforms', '.installer-list', '.installer-browse'].map((selector) => {
                    const box = element.querySelector(selector)?.getBoundingClientRect();
                    return box && [box.top - top, box.height];
                });
            });
        const pending = await positions();
        expect(await panel.locator('a[download]').count()).toBe(0);
        release.resolve();
        await panel.locator('a[download$=".dmg"]').waitFor();
        expect(pending).toEqual(await positions());
    } finally {
        release.resolve();
        await context.close();
    }
});

it('keeps the Russian version and system requirement painted through a reload', async () => {
    const context = await browser.newContext({
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/18.0 Safari/605.1.15',
        viewport: { width: 1440, height: 960 },
    });
    const hydration = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    try {
        const page = await context.newPage();
        await page.goto(origin + '/ru');
        await page.locator('a[download$=".dmg"]').waitFor();
        const labels = () =>
            page.evaluate(async () => {
                await document.fonts.ready;
                return ['.home-version', '.installer-hint'].map((selector) => {
                    const el = document.querySelector<HTMLElement>(selector);
                    if (!el) {
                        return null;
                    }
                    const box = el.getBoundingClientRect();
                    const text = el.innerText || getComputedStyle(el, '::before').content.replace(/^"|"$/gu, '');
                    return [text, getComputedStyle(el).visibility, box.x, box.y, box.height];
                });
            });
        const ready = await labels();
        expect(ready[0]?.[0]).toBe('v0.1.534');
        expect(ready[1]?.[0]).toContain('macOS 14');
        await page.route('**/_nuxt/*.js*', async (route) => {
            await hydration.promise;
            await route.continue();
        });
        await page.route('**/api/releases/latest', async (route) => {
            await release.promise;
            const response = await route.fetch();
            const json = await response.json();
            json.release.tag = 'v0.1.535';
            await route.fulfill({ response, json });
        });
        const request = page.waitForRequest('**/api/releases/latest');
        await page.reload({ waitUntil: 'commit' });
        await page.locator('#features-title').waitFor();
        const initial = await labels();
        hydration.resolve();
        await request;
        const pending = await labels();
        expect(await page.locator('a[download]').count()).toBe(0);
        release.resolve();
        await page.getByText('v0.1.535', { exact: true }).waitFor();
        expect(initial).toEqual(ready);
        expect(pending).toEqual(ready);
        expect((await labels())[1]).toEqual(ready[1]);
    } finally {
        hydration.resolve();
        release.resolve();
        await context.close();
    }
});

it('downloads the Android APK through the same-origin redirect without shifting the mobile viewport', async () => {
    const context = await browser.newContext({
        userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/130.0.0.0 Mobile Safari/537.36',
        viewport: { width: 360, height: 792 },
        deviceScaleFactor: 3,
        isMobile: true,
        hasTouch: true,
        acceptDownloads: true,
        ignoreHTTPSErrors: true,
    });
    try {
        const redirectResponse = await fetch(`${origin}/api/releases/download/v0.1.534/${apkName}`, {
            redirect: 'manual',
        });
        expect(redirectResponse.status).toBe(302);
        expect(redirectResponse.headers.get('location')).toMatch(new RegExp(`/signed-cdn/${apkName}$`, 'u'));

        const page = await context.newPage();
        await page.goto(origin);
        const downloadLink = page.locator('#installers').getByRole('link', { name: 'Download for Android' });
        await downloadLink.waitFor();

        const [download] = await Promise.all([page.waitForEvent('download'), downloadLink.tap()]);
        expect(download.suggestedFilename()).toBe(apkName);
        expect(new URL(page.url()).origin).toBe(origin);
        expect(
            await page.evaluate(() => ({
                innerWidth: window.innerWidth,
                scrollWidth: document.documentElement.scrollWidth,
                scale: window.visualViewport?.scale ?? 1,
            })),
        ).toEqual({
            innerWidth: 360,
            scrollWidth: 360,
            scale: 1,
        });
    } finally {
        await context.close();
    }
});

it.each([
    { width: 360, platform: 'Android', extension: '.apk' },
    { width: 1440, platform: 'macOS', extension: '.dmg' },
])('exposes current Nightly builds only on demand at $width px', async ({ width, platform, extension }) => {
    const context = await browser.newContext({
        ...(width === 360
            ? { userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/130.0.0.0 Mobile Safari/537.36' }
            : {}),
        viewport: { width, height: 850 },
        isMobile: width === 360,
        hasTouch: width === 360,
    });
    try {
        const page = await context.newPage();
        const tag = 'v0.1.535-nightly.20261202.1';
        const repo = 'https://github.com/evb0110/evb-viewer';
        const releaseUrl = repo + '/releases/tag/' + tag;
        const assets = [
            { id: 101, platform: 'android', extension: 'apk', file: 'android-arm64.apk' },
            { id: 102, platform: 'macos', extension: 'dmg', file: 'arm64.dmg' },
        ].map(({ file, ...asset }) => {
            const name = 'EVB-Viewer-' + tag.slice(1) + '-' + file;
            return { ...asset, name, arch: 'arm64', size: 1_000_000, downloadUrl: repo + '/releases/download/' + tag + '/' + name };
        });
        let requests = 0;
        await page.route('**/api/releases/latest?channel=nightly', async (route) => {
            requests++;
            if (requests === 1) {
                await route.fulfill({ status: 503, body: 'No active Nightly' });
            } else {
                await route.fulfill({ json: { release: { tag, htmlUrl: releaseUrl }, assets } });
            }
        });
        await page.goto(width === 360 ? origin + '/ru' : origin);
        const panel = page.locator('#installers');
        const platformButton = panel.getByRole('button', { name: platform, exact: true });
        if (width === 360) {
            await panel.getByRole('link', { name: 'Скачать для Android', exact: true }).waitFor();
            expect(await platformButton.getAttribute('aria-pressed')).toBe('true');
        } else {
            await platformButton.click();
        }
        const stable = panel.locator('.installer-list a[download]').first();
        const stableHref = await stable.getAttribute('href');
        expect(stableHref).toContain('/v0.1.534/');
        const details = panel.locator('.nightly-downloads');
        const summary = details.locator('summary');
        const github = panel.getByRole('link', { name: width === 360 ? 'Стабильная версия на GitHub' : 'Stable release on GitHub' });
        expect(await github.getAttribute('href')).toContain('/releases/tag/v0.1.534');
        expect(await summary.textContent()).toBe(width === 360 ? 'Ночные сборки' : 'Nightly downloads');
        expect(
            await summary.evaluate(
                (element) =>
                    element.compareDocumentPosition(document.querySelector('.installer-browse')!) & Node.DOCUMENT_POSITION_FOLLOWING,
            ),
        ).toBeTruthy();
        expect(await details.getAttribute('open')).toBeNull();
        expect(requests).toBe(0);

        if (width === 360) {
            await summary.tap();
        } else {
            await summary.focus();
            await page.keyboard.press('Enter');
        }
        const retry = details.getByRole('button', { name: width === 360 ? 'Повторить' : 'Retry' });
        await retry.waitFor();
        expect(await details.getByRole('link').count()).toBe(0);
        await retry.click();
        const installer = details.locator('a[download]');
        await installer.waitFor();
        expect(await installer.getAttribute('href')).toMatch(new RegExp('/api/releases/download/' + tag + '/[^/]+$'));
        expect((await installer.getAttribute('href'))?.endsWith(extension)).toBe(true);
        expect(await details.getByRole('link', { name: /GitHub/u }).getAttribute('href')).toBe(releaseUrl);
        await page.route('**/api/releases/download/' + tag + '/**', (route) =>
            route.fulfill({ contentType: 'application/octet-stream', body: 'nightly fixture' }),
        );
        const [file] = await Promise.all([page.waitForEvent('download'), width === 360 ? installer.tap() : installer.click()]);
        expect(file.suggestedFilename()).toBe(await installer.getAttribute('download'));
        expect(new URL(page.url()).origin).toBe(origin);
        expect(await stable.getAttribute('href')).toBe(stableHref);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);

        await panel.getByRole('button', { name: 'Chrome', exact: true }).click();
        expect(await details.locator('a[download]').count()).toBe(0);
        expect(await details.getByRole('link', { name: /GitHub/u }).getAttribute('href')).toBe(releaseUrl);
        expect(requests).toBe(2);
    } finally {
        await context.close();
    }
});

it('offers EVB Viewer Next as a separate opt-in preview', async () => {
    const context = await browser.newContext({ viewport: { width: 1440, height: 850 } });
    try {
        const page = await context.newPage();
        const nextRequests: string[] = [];
        page.on('request', (request) => {
            if (new URL(request.url()).pathname.startsWith('/api/releases/next')) {
                nextRequests.push(request.url());
            }
        });
        await page.goto(origin + '/ru');
        const panel = page.locator('#installers');
        await panel.locator('.installer-list a[download]').first().waitFor();
        const details = panel.locator('.next-downloads');
        const summary = details.locator('summary');
        expect(await summary.textContent()).toBe('EVB Viewer Next (предварительная версия)');
        expect(await details.getAttribute('open')).toBeNull();
        expect(nextRequests).toHaveLength(0);

        // The mock GitHub catalog has only an Electron release: the real route answers 503.
        await summary.click();
        await details.getByText('Сборок EVB Viewer Next пока нет.').waitFor();
        expect(await details.getByRole('button').count()).toBe(0);
        expect(nextRequests).toHaveLength(1);

        const tag = 'next-v0.2.0-nightly.20261221.1';
        const repo = 'https://github.com/evb0110/evb-viewer';
        const files = [
            ['arm64.dmg', 'installer', 'macos', 'arm64', 'dmg'],
            ['x64-setup.exe', 'installer', 'windows', 'x64', 'exe'],
            ['arm64-setup.exe', 'installer', 'windows', 'arm64', 'exe'],
            ['amd64.deb', 'installer', 'linux', 'x64', 'deb'],
            ['arm64.deb', 'installer', 'linux', 'arm64', 'deb'],
            ['arm64.zip', 'updater', 'macos', 'arm64', 'zip'],
        ] as const;
        const assets = files.map(([file, kind, platform, arch, extension]) => {
            const name = 'EVB-Viewer-Next-' + tag.slice('next-v'.length) + '-' + file;
            return {
                name,
                size: 2_000_000,
                browser_download_url: repo + '/releases/download/' + tag + '/' + name,
                kind,
                platform,
                arch,
                extension,
            };
        });
        let fulfilled = 0;
        await page.route('**/api/releases/next', async (route) => {
            fulfilled++;
            await (fulfilled === 1
                ? route.fulfill({ status: 500, body: 'GitHub down' })
                : route.fulfill({
                      json: {
                          release: { tag, name: tag, publishedAt: '2026-12-21T00:00:00Z', htmlUrl: repo + '/releases/tag/' + tag },
                          assets,
                      },
                  }));
        });
        await page.goto(origin);
        const englishDetails = page.locator('#installers .next-downloads');
        await englishDetails.locator('summary').click();
        const retry = englishDetails.getByRole('button', { name: 'Retry' });
        await retry.waitFor();
        await retry.click();
        const installers = englishDetails.locator('a[download]');
        await installers.first().waitFor();
        expect(await installers.count()).toBe(5);
        const hrefs = await installers.evaluateAll((links) => links.map((link) => link.getAttribute('href')));
        expect(hrefs).toEqual(assets.slice(0, 5).map(({ name }) => '/api/releases/download/' + tag + '/' + name));
        expect(await installers.first().textContent()).toContain('macOS');
        expect(await englishDetails.getByRole('link', { name: /GitHub/u }).getAttribute('href')).toBe(repo + '/releases/tag/' + tag);
        expect(await page.locator('#installers .installer-list a[download]').first().getAttribute('href')).toContain('/v0.1.534/');
        expect(await page.locator('#installers .nightly-downloads').getAttribute('open')).toBeNull();
        expect(fulfilled).toBe(2);
    } finally {
        await context.close();
    }
});

it('keeps a localized preview without fetching the movie for reduced-motion visitors', async () => {
    const context = await browser.newContext({
        colorScheme: 'dark',
        reducedMotion: 'reduce',
        isMobile: true,
        hasTouch: true,
        viewport: { width: 360, height: 800 },
    });
    try {
        const page = await context.newPage();
        const movies: string[] = [];
        page.on('request', (request) => {
            if (new URL(request.url()).pathname.endsWith('.mp4')) {
                movies.push(request.url());
            }
        });
        await page.goto(origin + '/ru');
        const film = page.locator('figure.film');
        const poster = film.locator('img');
        await expect
            .poll(() =>
                poster.evaluate(
                    (image) =>
                        image instanceof HTMLImageElement && image.complete && image.naturalWidth > 0 && new URL(image.currentSrc).pathname,
                ),
            )
            .toBe('/films/viewer/ru-dark-still.jpg');
        const movie = film.locator('video');
        expect(
            await movie.evaluate(
                (element) => element instanceof HTMLVideoElement && [element.paused, element.preload, new URL(element.src).pathname],
            ),
        ).toEqual([true, 'none', '/films/viewer/ru-dark.mp4']);
        expect(movies).toEqual([]);
        expect(await film.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
        await film.getByRole('button', { name: 'Воспроизвести запись' }).tap();
        await expect.poll(() => movies.map((url) => new URL(url).pathname)).toContain('/films/viewer/ru-dark.mp4');
    } finally {
        await context.close();
    }
});

it('paints the system or chosen theme from the first frame through hydration', async () => {
    const context = await browser.newContext({ colorScheme: 'dark' });
    try {
        // Records the <html> theme from the moment the body starts parsing, so a
        // wrong-theme first paint or a flip during hydration leaves an entry.
        await context.addInitScript(() => {
            const trail: string[] = [];
            Reflect.set(window, '__themeTrail', trail);
            const record = () => {
                if (!document.body) {
                    return;
                }
                const classes = document.documentElement.classList;
                const theme = classes.contains('dark') ? 'dark' : classes.contains('light') ? 'light' : 'none';
                if (trail.at(-1) !== theme) {
                    trail.push(theme);
                }
            };
            new MutationObserver(record).observe(document, {
                subtree: true,
                childList: true,
                attributes: true,
                attributeFilter: ['class'],
            });
        });
        const page = await context.newPage();
        const themeTrail = () => page.evaluate(() => Reflect.get(window, '__themeTrail'));

        // The same neutral HTML must paint either theme before hydration.
        const initialHtml = await (await page.goto(origin + '/'))!.text();
        expect(initialHtml).not.toContain(MOCK_GITHUB_RELEASE.tag_name);
        const toggle = page.getByRole('button', { name: 'Switch to light mode', exact: true });
        await toggle.waitFor();
        expect(await themeTrail()).toEqual(['dark']);
        await page.goto(origin + '/docs');
        await page.waitForLoadState('networkidle');
        expect(await themeTrail()).toEqual(['dark']);

        // An explicit choice outranks the system and survives reloads.
        await page.goto(origin + '/');
        await toggle.click();
        await page.getByRole('button', { name: 'Switch to dark mode', exact: true }).waitFor();
        expect((await context.cookies()).find((cookie) => cookie.name === 'nuxt-color-mode')?.value).toBe('light');
        const home = await page.goto(origin + '/');
        expect(await home!.text()).toBe(initialHtml);
        await page.getByRole('button', { name: 'Switch to dark mode', exact: true }).waitFor();
        expect(await themeTrail()).toEqual(['light']);
        await page.goto(origin + '/docs');
        await page.waitForLoadState('networkidle');
        expect(await themeTrail()).toEqual(['light']);
    } finally {
        await context.close();
    }
});

it('keeps the guide and its navigation inside a narrow viewport even with wide shortcut tables', async () => {
    const context = await browser.newContext({ viewport: { width: 320, height: 800 }, isMobile: true, hasTouch: true });
    try {
        const page = await context.newPage();
        for (const path of ['/docs', '/ru/docs', '/de/docs']) {
            await page.goto(origin + path);
            await page.evaluate(() => document.fonts.ready);
            expect((await page.title()).match(/EVB Viewer/g)).toHaveLength(1);
            for (const selector of ['.docs-bookmark-column', '.docs-main', '#ocr-export']) {
                const right = await page.locator(selector).evaluate((element) => element.getBoundingClientRect().right);
                expect(right, path + selector).toBeLessThanOrEqual(320);
            }
            const label = page.locator('.docs-section .section-actions a [data-slot="label"]');
            expect(await label.evaluate((el) => el.scrollWidth <= el.clientWidth), path).toBe(true);

            const tables = page.locator('#menus-shortcuts .table-wrap');
            expect(await tables.count()).toBe(2);
            for (const table of await tables.all()) {
                const metrics = await table.evaluate((wrapper) => {
                    wrapper.scrollLeft = wrapper.scrollWidth;
                    const lastHeading = wrapper.querySelector('thead th:last-child');
                    return {
                        overflow: getComputedStyle(wrapper).overflowX,
                        scrollLeft: wrapper.scrollLeft,
                        edge: wrapper.getBoundingClientRect().right,
                        headingEnd: lastHeading?.getBoundingClientRect().right,
                    };
                });
                expect(metrics.overflow, path).toBe('auto');
                expect(metrics.scrollLeft, path).toBeGreaterThan(0);
                expect(metrics.headingEnd, path).toBeLessThanOrEqual(metrics.edge + 1);
            }
        }
    } finally {
        await context.close();
    }
});

it('does not advertise Android on prerendered pages for a cohort without an APK', async () => {
    const context = await browser.newContext();
    try {
        const page = await context.newPage();
        await page.route('**/api/releases/latest', async (route) => {
            await route.fulfill({ json: { assets: [{ platform: 'linux' }] } });
        });
        for (const path of ['/features', '/docs']) {
            const request = page.waitForResponse('**/api/releases/latest');
            await page.goto(origin + path);
            await request;
            expect(await page.getByText('Signed APK, in-app updates').count()).toBe(0);
            expect(await page.getByText('Installing on Android').count()).toBe(0);
        }
    } finally {
        await context.close();
    }
});

it('keeps the language menu on screen when the translated header wraps on a phone', async () => {
    const phone = await browser.newContext({ viewport: { width: 320, height: 640 }, isMobile: true, hasTouch: true });
    const hydration = Promise.withResolvers<void>();
    try {
        const page = await phone.newPage();
        await page.route('**/_nuxt/*.js*', async (route) => {
            await hydration.promise;
            await route.continue();
        });
        await page.goto(origin + '/ru/tutorials', { waitUntil: 'commit' });
        const trigger = page.locator('.language-switcher-trigger');
        await trigger.waitFor();
        // Until the page is interactive the button says so instead of losing the tap.
        expect(await trigger.isDisabled()).toBe(true);
        hydration.resolve();
        await trigger.tap();
        const menu = page.locator('.language-switcher-menu');
        await menu.waitFor();
        const bounds = await menu.boundingBox();
        expect(bounds?.x).toBeGreaterThanOrEqual(0);
        expect(bounds && bounds.x + bounds.width).toBeLessThanOrEqual(320);
        await menu.getByRole('button', { name: 'English', exact: true }).tap();
        await page.waitForURL(origin + '/tutorials');
    } finally {
        hydration.resolve();
        await phone.close();
    }
});

it('opens the language menu by keyboard, pointer and touch, and dismisses it in place', async () => {
    const focused = (page: Page) =>
        page.evaluate(() => document.activeElement?.textContent?.trim() || document.activeElement?.getAttribute('aria-label'));
    const desktop = await browser.newContext();
    try {
        const page = await desktop.newPage();
        await page.goto(origin + '/features');
        const trigger = page.locator('.language-switcher-trigger');
        const menu = page.locator('.language-switcher-menu');
        // Focus, unlike a click, does not wait for the button to become enabled.
        await trigger.click({ trial: true });
        await trigger.focus();
        await page.keyboard.press('Enter');
        expect(await trigger.getAttribute('aria-expanded')).toBe('true');
        expect(await trigger.getAttribute('aria-controls')).toBe(await menu.getAttribute('id'));
        expect(await focused(page)).toBe('English');
        await page.keyboard.press('Tab');
        expect(await focused(page)).toBe('Русский');
        await page.keyboard.press('Escape');
        await menu.waitFor({ state: 'detached' });
        expect(await trigger.getAttribute('aria-expanded')).toBe('false');
        expect(await focused(page)).toBe('English');
        await page.keyboard.press('Space');
        await menu.waitFor();
        for (let option = 0; option < 9; option++) {
            await page.keyboard.press('Tab');
        }
        await menu.waitFor({ state: 'detached' });

        await trigger.click();
        await menu.waitFor();
        await page.locator('h1').click();
        await menu.waitFor({ state: 'detached' });
        await trigger.click();
        await trigger.click();
        await menu.waitFor({ state: 'detached' });
        await trigger.click();
        await menu.getByRole('button', { name: 'Français', exact: true }).click();
        await page.waitForURL(origin + '/fr/features');
        expect(await focused(page)).toBe('Français');
    } finally {
        await desktop.close();
    }

    const phone = await browser.newContext({ viewport: { width: 320, height: 640 }, isMobile: true, hasTouch: true });
    try {
        const page = await phone.newPage();
        await page.goto(origin + '/features');
        const trigger = page.locator('.language-switcher-trigger');
        const menu = page.locator('.language-switcher-menu');
        await trigger.tap();
        await menu.waitFor();
        const bounds = await menu.boundingBox();
        expect(bounds && bounds.x >= 0 && bounds.x + bounds.width <= 320).toBe(true);
        // The open menu covers the heading's centre on a phone, so tap its uncovered start.
        await page.locator('h1').tap({ position: { x: 4, y: 4 } });
        await menu.waitFor({ state: 'detached' });
        await trigger.tap();
        await menu.getByRole('button', { name: 'Deutsch', exact: true }).tap();
        await page.waitForURL(origin + '/de/features');
        await menu.waitFor({ state: 'detached' });
        expect(await trigger.getAttribute('aria-label')).toBe('Deutsch');
    } finally {
        await phone.close();
    }
});

it('finds a tutorial by its translated steps and serves a direct link', async () => {
    const context = await browser.newContext({ viewport: { width: 320, height: 800 }, isMobile: true, hasTouch: true });
    try {
        const page = await context.newPage();
        const main = page.getByRole('main');
        const search = main.getByRole('searchbox');
        const hydration = Promise.withResolvers<void>();
        await page.route('**/_nuxt/*.js*', async (route) => {
            await hydration.promise;
            await route.continue();
        });
        try {
            await page.goto(origin + '/fr/tutorials', { waitUntil: 'commit' });
            await search.waitFor();
            expect(await search.isDisabled()).toBe(true);
            expect(await main.locator('a[href="/fr/tutorials/optimize-pdf"]').isVisible()).toBe(true);
        } finally {
            hydration.resolve();
        }
        const cards = main.getByRole('heading', { level: 3 });
        const total = await cards.count();
        expect(total).toBeGreaterThan(1);
        for (const size of ['200%', '']) {
            await page.evaluate((fontSize) => {
                document.documentElement.style.fontSize = fontSize;
            }, size);
            expect(await main.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
            expect(await cards.first().evaluate((el) => el.clientWidth)).toBeGreaterThan(100);
        }
        await search.fill('no-matching-tutorial');
        const reset = main.getByRole('button');
        await reset.tap();
        await cards.first().waitFor();
        expect(await cards.count()).toBe(total);
        await search.fill('EQUILIBRE OPTIMISER');
        const target = main.locator('a[href="/fr/tutorials/optimize-pdf"]');
        await main.locator('a[href="/fr/tutorials/extract-pages"]').waitFor({ state: 'detached' });
        expect(await cards.count()).toBe(1);
        await target.tap();
        await page.waitForURL(origin + '/fr/tutorials/optimize-pdf');
        await page.reload();
        await main.locator('ol').first().waitFor();
        expect(await main.locator('ol').first().innerText()).toMatch(/Équilibré/iu);
        expect(await main.locator('video[autoplay],track[default]').count()).toBe(0);
        expect((await context.request.get(origin + '/tutorials/not-a-lesson')).status()).toBe(404);
    } finally {
        await context.close();
    }
});

it('points the desktop capture lesson to localized installers, not the browser app', async () => {
    const context = await browser.newContext({ javaScriptEnabled: false });
    try {
        const page = await context.newPage();
        await page.goto(origin + '/ru/tutorials/copy-region');
        const main = page.getByRole('main');
        expect(await main.locator('a[href="/ru#installers"]').isVisible()).toBe(true);
        expect(await main.locator('a[href="/app"]').count()).toBe(0);
        expect(await main.locator('#guide-mac ol li').count()).toBeGreaterThan(2);
    } finally {
        await context.close();
    }
});

it('prerenders only the Android share guide and its video controls without JavaScript', async () => {
    const context = await browser.newContext({ javaScriptEnabled: false, viewport: { width: 320, height: 568 } });
    try {
        const page = await context.newPage();
        await page.goto(origin + '/tutorials/android-share-pdf');
        const main = page.getByRole('main');
        const guide = main.getByRole('region', { name: 'Android app', exact: true });
        expect(await guide.locator('video[controls][preload=none]').getAttribute('src')).toBe('/films/android-share-pdf/v4-android.mp4');
        expect(await guide.locator('ol li').count()).toBe(3);
        expect(await guide.locator('a[href="/#installers"]').isVisible()).toBe(true);
        expect(await main.locator('#guide-phone, #guide-computer, a[href="/app"]').count()).toBe(0);
    } finally {
        await context.close();
    }
});

it('finds Android app guidance without offering the phone browser as an app substitute', async () => {
    const context = await browser.newContext({ viewport: { width: 320, height: 800 }, hasTouch: true, isMobile: true });
    try {
        const page = await context.newPage();
        const main = page.getByRole('main');
        const path = '/ru/tutorials/android-updates';
        await page.goto(origin + '/ru/tutorials');
        const search = main.getByRole('searchbox');
        await search.fill('обновлен android');
        const update = main.locator('a[href="' + path + '"]');
        await update.waitFor();
        await expect.poll(() => main.locator('a[href="/ru/tutorials/extract-pages"]').count()).toBe(0);
        await update.tap();
        await page.waitForURL(origin + path);
        const guide = main.getByRole('region', { name: 'Приложение для Android', exact: true });
        await guide.locator('video[src^="/films/android-updates/v4-android"]').waitFor();
        expect(await main.locator('video').count()).toBe(1);
        expect(await guide.locator('a[href="/ru#installers"]').isVisible()).toBe(true);
        expect(await guide.locator('a[href="/app"]').count()).toBe(0);
        expect(await main.locator('a[href="/ru/tutorials/android-share-pdf"]').isVisible()).toBe(true);
        expect(await main.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);

        await page.route('**/films/android-updates/*.mp4', (route) => route.abort());
        await page.goto(origin + path + '?view=android#check');
        await guide.locator('#check[aria-current=step]').waitFor();
        expect(await page.locator('link[rel=canonical]').getAttribute('href')).toBe('https://evb-viewer.com' + path);
        await page.goto(origin + path + '?view=phone');
        await main.getByRole('link', { name: 'Приложение для Android', exact: true }).waitFor();
        expect(await main.locator('video').count()).toBe(0);
    } finally {
        await context.close();
    }
});

it('keeps Russian tutorial links shareable and playback opt-in on phones', async () => {
    const context = await browser.newContext({ viewport: { width: 320, height: 800 }, hasTouch: true, isMobile: true });
    try {
        const page = await context.newPage();
        await page.addInitScript(() => {
            Object.defineProperty(navigator, 'clipboard', { value: undefined });
        });
        await page.goto(origin + '/ru');
        const header = page.getByRole('banner');
        const tutorials = header.getByRole('link', { name: 'Видеоуроки', exact: true });
        expect(await tutorials.innerText()).toContain('Видеоуроки');
        expect(await header.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
        await tutorials.tap();
        await page.waitForURL(origin + '/ru/tutorials');
        expect(await tutorials.getAttribute('aria-current')).toBe('page');
        const search = page.getByRole('searchbox');
        await search.fill('Как извлечь страницы из пдфки?');
        await page.locator('main a[href="/ru/tutorials/combine-pdfs"]').waitFor({ state: 'detached' });
        const tutorial = page.getByRole('link', { name: /Как выделить и извлечь страницы из PDF/u });
        await tutorial.tap();
        const lesson = '/ru/tutorials/extract-pages';
        await page.waitForURL(origin + lesson);
        await page.reload();
        await page.getByRole('slider').waitFor();
        const video = page.locator('video');
        expect(await video.evaluate((element: HTMLVideoElement) => element.paused && !element.autoplay)).toBe(true);
        expect(await video.getAttribute('src')).toBe('/films/extract-pages/v3-computer-ru.mp4');
        expect(await page.locator('main ol li').count()).toBeGreaterThan(3);
        await page.getByRole('link', { name: 'Браузер на телефоне', exact: true }).tap();
        await page.waitForURL(origin + lesson + '?view=phone');
        await page.locator('video[src$="v4-phone-ru.mp4"]').waitFor();
        for (const size of ['200%', '']) {
            await page.evaluate((fontSize) => {
                document.documentElement.style.fontSize = fontSize;
            }, size);
            expect(await page.locator('main').evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true);
        }
        await page.getByRole('button', { name: 'Скопировать ссылку' }).tap();
        const link = page.getByRole('textbox', { name: 'Скопируйте ссылку вручную:' });
        const shared = new URL(await link.inputValue());
        expect(shared.pathname).toBe(lesson);
        expect(shared.searchParams.get('view')).toBe('phone');
        expect(await page.getByText('Ссылка скопирована').count()).toBe(0);
        const media = await context.request.head(origin + '/films/extract-pages/v4-phone-ru.mp4');
        expect(media.headers()['content-type']).toContain('video/mp4');
        await tutorials.tap();
        await page.waitForURL(origin + '/ru/tutorials');
    } finally {
        await context.close();
    }
});

it('renders both named guides and opt-in native videos before enhancement', async () => {
    const context = await browser.newContext({ javaScriptEnabled: false, viewport: { width: 320, height: 568 } });
    try {
        const page = await context.newPage();
        await page.goto(origin + '/tutorials/clean-scans?view=phone');
        const main = page.getByRole('main');
        for (const view of ['computer', 'phone']) {
            const guide = main.locator('#guide-' + view);
            await main.locator('a[href="#guide-' + view + '"]').click();
            expect(await guide.locator('ol li').count()).toBeGreaterThan(3);
            const stem = view === 'phone' ? 'v4-phone' : 'v3-computer';
            expect(await guide.locator('video[controls][preload=none]').getAttribute('src')).toBe('/films/clean-scans/' + stem + '.mp4');
            expect(await guide.locator('video[autoplay],track[default]').count()).toBe(0);
            expect(await guide.locator('video').evaluate((el) => el.clientWidth)).toBeGreaterThan(250);
        }
        expect(await main.locator('#guide-computer img[src$="v2-wide.webp"]').count()).toBe(1);
        expect(await main.locator('#guide-phone img[src$="v2-wide.webp"]').count()).toBe(0);
    } finally {
        await context.close();
    }
});

it('retains the selected interface across rotation and navigation, without loading movies on a layout change', async () => {
    const context = await browser.newContext({ viewport: { width: 320, height: 568 }, hasTouch: true, isMobile: true });
    try {
        const p = await context.newPage();
        const requests: string[] = [];
        p.on('request', (r) => {
            if (r.url().endsWith('.mp4') || r.url().endsWith('.details.webp')) {
                requests.push(r.url());
            }
        });
        const lesson = origin + '/tutorials/extract-pages';
        const main = p.getByRole('main');
        await p.goto(lesson);
        await main.getByRole('slider').waitFor();
        await main.getByRole('link', { name: 'Phone browser', exact: true }).tap();
        await p.waitForURL(lesson + '?view=phone');
        const film = main.locator('video[src$="v4-phone.mp4"]');
        await film.waitFor();
        expect(await main.locator('video').count()).toBe(1);
        expect(await main.locator('video[autoplay],track[default]').count()).toBe(0);
        await p.setViewportSize({ width: 568, height: 320 });
        expect(await film.isVisible()).toBe(true);
        expect(await main.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
        expect(await film.evaluate((el: HTMLVideoElement) => el.paused)).toBe(true);
        expect(requests).toEqual([]);
        await p.goto(lesson);
        await main.getByRole('slider').waitFor();
        await film.waitFor();
        await p.goto(lesson + '?view=mac');
        await main.getByText(/isn’t available in that layout/).waitFor();
        expect(await main.locator('video').count()).toBe(0);
        await main.getByRole('link', { name: 'Computer', exact: true }).click();
        await main.locator('video[src$="v3-computer.mp4"]').waitFor();
        await p.goBack();
        await main.getByText(/isn’t available in that layout/).waitFor();
    } finally {
        await context.close();
    }
});

it('shows the original high-density page control rather than enlarging a decoded video crop', async () => {
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 }, deviceScaleFactor: 2 });
    const page = await context.newPage();
    try {
        // Nitro's local static server ignores byte ranges. Serve the real response
        // bytes using the range protocol the production CDN supports for seeks.
        await page.route('**/films/extract-pages/v3-computer.mp4', async (route) => {
            const response = await route.fetch();
            const range = /^bytes=(\d+)-$/.exec(route.request().headers().range ?? '');
            if (!range || response.status() !== 200) {
                await route.fulfill({ response });
                return;
            }
            const body = await response.body();
            const offset = Number(range[1]);
            await route.fulfill({
                status: 206,
                contentType: 'video/mp4',
                headers: { 'accept-ranges': 'bytes', 'content-range': `bytes ${offset}-${body.length - 1}/${body.length}` },
                body: body.subarray(offset),
            });
        });
        await page.goto(origin + '/tutorials/extract-pages');
        const slider = page.getByRole('slider');
        await slider.waitFor();
        const canDecode = await page.locator('video').evaluate((v: HTMLVideoElement) => v.canPlayType('video/mp4; codecs="avc1.640020"'));
        await slider.fill('14');
        if (!canDecode) {
            await page.getByText(/Video unavailable/).waitFor();
            expect(await page.locator('main ol li').count()).toBe(6);
            return;
        }
        const closeUp = page.locator('.lens figure[aria-hidden=false] canvas');
        await closeUp.waitFor();
        const detail = await closeUp.evaluate((canvas: HTMLCanvasElement) => {
            const box = canvas.getBoundingClientRect();
            const rendered = Math.min(box.width / canvas.width, box.height / canvas.height) * window.devicePixelRatio;
            return { rendered, width: canvas.width, height: canvas.height };
        });
        // The visible control + tooltip + page number span 272×143 CSS px in the captured app.
        expect(detail.width).toBeGreaterThanOrEqual(1088);
        expect(detail.height).toBeGreaterThanOrEqual(572);
        expect(detail.rendered).toBeLessThanOrEqual(1);
        expect(detail.rendered).toBeGreaterThan(0.5);
        await slider.fill('16');
        await closeUp.waitFor({ state: 'hidden' });
    } finally {
        await page.unrouteAll({ behavior: 'ignoreErrors' }).catch(() => {});
        await context.close();
    }
});

it('links to the selected chapter and keeps the written route usable on a failed video request', async () => {
    const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
    try {
        const p = await context.newPage();
        await p.route('**/*.mp4', (route) => route.abort());
        const path = '/tutorials/clean-scans';
        const lesson = origin + path;
        const main = p.getByRole('main');
        await p.goto(lesson + '?view=phone#save-copy');
        await main.getByText(/Video unavailable/).waitFor();
        await main.locator('#save-copy[aria-current=step]').waitFor();
        expect(await main.locator('ol li').count()).toBeGreaterThan(3);
        expect(await main.locator('video').count()).toBe(0);
        const link = await p.locator('link[rel=canonical]').getAttribute('href');
        expect(link).toBe('https://evb-viewer.com' + path);
        await main.getByRole('link', { name: 'Computer', exact: true }).click();
        await p.waitForURL(lesson + '?view=computer#save-copy');
        await main.locator('#guide-computer #save-copy[aria-current=step]').waitFor();
        await p.goBack();
        await main.locator('#guide-phone #save-copy[aria-current=step]').waitFor();
    } finally {
        await context.close();
    }
});
