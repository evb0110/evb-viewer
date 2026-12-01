import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {resolve} from 'node:path';
import {afterAll, beforeAll, expect, it, vi} from 'vitest';
import type {Browser} from 'playwright';
import {CHROME_WEB_STORE_URL} from '@landing/app/constants/chromeWebStoreUrl';
import {buildNuxtDevServerEnv} from '@scripts/electron-run/electronRunLaunchConfig';
import {findFreePort, killProcessTree} from '@scripts/electron-run/electronRunProcessTree';
import {closeChromiumBrowser, connectOrLaunchChromium} from './browserIntegrationChromium';

let server: ReturnType<typeof spawn>;
let browser: Browser;
let origin: string;
let output = '';

beforeAll(async () => {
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
    }
});

// Exercise the real landing pages and trusted clicks. Only the destination is
// stubbed: this regression protects host selection, not viewer functionality.
it('keeps browser entry links on the matching primary or Vercel host', async () => {
    const context = await browser.newContext();
    try {
        for (const hostname of ['evb-viewer.vercel.app', 'evb-viewer.com']) {
            await context.route(`https://${hostname}/**`, async (route) => {
                const url = new URL(route.request().url());
                const response = await route.fetch({
                    url: `${origin}${url.pathname}${url.search}`,
                    headers: {
                        ...route.request().headers(),
                        host: hostname,
                    },
                    maxRedirects: 0,
                });
                await route.fulfill({response});
            });
        }
        for (const hostname of ['web.evb-viewer.com', 'evb-viewer-web.vercel.app']) {
            await context.route(`https://${hostname}/**`, (route) =>
                route.fulfill({
                    contentType: 'text/html',
                    body: '<!doctype html><title>Navigation destination</title>',
                }),
            );
        }
        await context.route('**/api/releases/latest', (route) =>
            route.fulfill({
                status: 503,
                contentType: 'application/json',
                body: '{"statusMessage":"Release lookup is outside this navigation test"}',
            }),
        );
        const page = await context.newPage();
        for (const hostname of ['evb-viewer.vercel.app', 'evb-viewer.com']) {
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
                    const popupReady = page.waitForEvent('popup');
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
        }
    } finally {
        await context.unrouteAll({behavior: 'wait'});
        await context.close();
    }
}, 120_000);

it('exposes Chrome Web Store links on the installer switcher, features, and docs pages', async () => {
    const context = await browser.newContext();
    try {
        await context.route('**/api/releases/latest', (route) =>
            route.fulfill({
                status: 200,
                contentType: 'application/json',
                body: JSON.stringify({
                    release: {
                        tag: 'v0.1.534',
                        name: 'EVB Viewer v0.1.534',
                        publishedAt: '2026-12-01T00:00:00Z',
                        htmlUrl: 'https://github.com/evb0110/evb-viewer/releases/tag/v0.1.534',
                    },
                    assets: [
                        {
                            id: 'mac-arm64',
                            name: 'EVB-Viewer-0.1.534-arm64.dmg',
                            platform: 'macos',
                            arch: 'arm64',
                            extension: 'dmg',
                            size: 100_000_000,
                            downloadUrl: 'https://example.invalid/evb-arm64.dmg',
                        },
                        {
                            id: 'win-x64',
                            name: 'EVB-Viewer-Setup-0.1.534-x64.exe',
                            platform: 'windows',
                            arch: 'x64',
                            extension: 'exe',
                            size: 110_000_000,
                            downloadUrl: 'https://example.invalid/evb-x64.exe',
                        },
                        {
                            id: 'linux-x64',
                            name: 'EVB-Viewer-0.1.534-amd64.deb',
                            platform: 'linux',
                            arch: 'x64',
                            extension: 'deb',
                            size: 95_000_000,
                            downloadUrl: 'https://example.invalid/evb-amd64.deb',
                        },
                    ],
                }),
            }),
        );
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
        await context.unrouteAll({behavior: 'wait'});
        await context.close();
    }
});
