import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp, readFile, rm} from 'node:fs/promises';
import {createServer, type Server as HttpsServer} from 'node:https';
import type {AddressInfo} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {afterAll, beforeAll, expect, it, vi} from 'vitest';
import type {Browser} from 'playwright';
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
