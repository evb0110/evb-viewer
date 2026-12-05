import {beforeEach, describe, expect, it, vi} from 'vitest';

import {resolve, sep} from 'node:path';
import {pathToFileURL} from 'node:url';

const mocks = vi.hoisted(() => ({
    readdirSync: vi.fn(),
    fetch: vi.fn(),
    handle: vi.fn(),
    isPackaged: false,
    isReady: vi.fn(),
    registerSchemesAsPrivileged: vi.fn(),
    config: {
        isDev: false,
        renderer: {staticRoot: '/app/dist'},
    },
}));

vi.mock('node:fs', () => ({readdirSync: mocks.readdirSync}));

// Serves directory listings for the given files and their parent directories,
// the only view of the renderer tree the protocol handler reads.
function useStaticFiles(files: string[]) {
    mocks.readdirSync.mockImplementation((directory: string) => {
        const entries = new Map<string, boolean>();
        for (const fixture of files) {
            const file = resolve(fixture);
            if (!file.startsWith(`${directory}${sep}`)) {
                continue;
            }
            const [name, ...rest] = file.slice(directory.length + 1).split(sep);
            entries.set(name!, rest.length > 0);
        }
        if (entries.size === 0) {
            throw Object.assign(new Error(`ENOENT: ${directory}`), {code: 'ENOENT'});
        }
        return [...entries].map(([name, isDirectory]) => ({
            name,
            isFile: () => !isDirectory,
            isDirectory: () => isDirectory,
        }));
    });
}
vi.mock('electron', () => ({
    app: {
        get isPackaged() {
            return mocks.isPackaged;
        },
        isReady: mocks.isReady,
    },
    net: {fetch: mocks.fetch},
    protocol: {
        handle: mocks.handle,
        registerSchemesAsPrivileged: mocks.registerSchemesAsPrivileged,
    },
}));
vi.mock('@electron/config', () => ({config: mocks.config}));

describe('app protocol', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.isPackaged = false;
        mocks.config.isDev = false;
        mocks.config.renderer.staticRoot = resolve('/app/dist');
        mocks.isReady.mockReturnValue(true);
        useStaticFiles([]);
        mocks.fetch.mockImplementation(
            async () =>
                new Response('asset', {
                    status: 200,
                    headers: {'content-type': 'application/octet-stream'},
                }),
        );
    });

    it('registers the production scheme with exact privileged options once', async () => {
        const {registerAppProtocolScheme} = await import('@electron/protocol');

        registerAppProtocolScheme();
        registerAppProtocolScheme();

        expect(mocks.registerSchemesAsPrivileged).toHaveBeenCalledOnce();
        expect(mocks.registerSchemesAsPrivileged).toHaveBeenCalledWith([
            {
                scheme: 'evb-viewer',
                privileges: {
                    bypassCSP: false,
                    corsEnabled: true,
                    secure: true,
                    standard: true,
                    supportFetchAPI: true,
                    codeCache: true,
                },
            },
        ]);
    });

    it('skips handler registration in development and rejects registration before app readiness', async () => {
        const {setupAppProtocolHandler} = await import('@electron/protocol');

        mocks.config.isDev = true;
        setupAppProtocolHandler();
        expect(mocks.handle).not.toHaveBeenCalled();

        vi.resetModules();
        mocks.config.isDev = false;
        mocks.isReady.mockReturnValue(false);
        const fresh = await import('@electron/protocol');
        expect(() => fresh.setupAppProtocolHandler()).toThrow('App protocol handler must be registered after Electron app readiness');
    });

    it.each([
        ['/assets/app.js', 'text/javascript; charset=utf-8'],
        [`/wasm/by-content/${'a'.repeat(64)}/evb-qpdf.wasm`, 'application/wasm'],
    ])('serves %s through net.fetch with the required MIME type', async (assetPath, mimeType) => {
        const file = resolve(`/app/dist${assetPath}`);
        useStaticFiles([file]);
        const {setupAppProtocolHandler} = await import('@electron/protocol');

        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;
        const response = await handler(new Request(`evb-viewer://app${assetPath}`));

        expect(mocks.handle).toHaveBeenCalledWith('evb-viewer', expect.any(Function));
        expect(mocks.fetch).toHaveBeenCalledWith(pathToFileURL(file).href);
        expect(response.status).toBe(200);
        expect(response.headers.get('content-type')).toBe(mimeType);
    });

    it('serves a directory request from its index.html with inline production CSP', async () => {
        useStaticFiles(['/app/dist/electron/index.html']);
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        const response = await handler(new Request('evb-viewer://app/electron/'));

        expect(mocks.fetch).toHaveBeenCalledWith(pathToFileURL(resolve('/app/dist/electron/index.html')).href);
        expect(response.headers.get('content-type')).toBe('text/html; charset=utf-8');
        const csp = response.headers.get('content-security-policy') ?? '';
        const directives = Object.fromEntries(
            csp.split('; ').map((directive) => {
                const [name, ...tokens] = directive.split(' ');
                return [name, tokens];
            }),
        );
        expect(directives['default-src']).toEqual(["'self'"]);
        expect(directives['script-src']).toContain("'wasm-unsafe-eval'");
        expect(directives['script-src']).not.toContain("'unsafe-inline'");
        expect(directives['script-src-attr']).toEqual(["'none'"]);
    });

    it('applies production CSP to SVG and other app-protocol responses without an existing CSP header', async () => {
        useStaticFiles(['/app/dist/favicon.svg']);
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        const response = await handler(new Request('evb-viewer://app/favicon.svg'));

        expect(response.status).toBe(200);
        expect(response.headers.get('content-type')).toBe('image/svg+xml; charset=utf-8');
        expect(response.headers.get('content-security-policy')).toContain("default-src 'self'");

        const notFound = await handler(new Request('evb-viewer://app/does-not-exist.svg'));
        expect(notFound.status).toBe(404);
        expect(notFound.headers.get('content-security-policy')).toContain("default-src 'self'");
    });

    it('caches path resolution across repeated and query-string requests', async () => {
        useStaticFiles(['/app/dist/assets/app.js']);
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        await handler(new Request('evb-viewer://app/assets/app.js?first=1'));
        await handler(new Request('evb-viewer://app/assets/app.js?second=2'));

        expect(mocks.readdirSync).toHaveBeenCalledOnce();
        expect(mocks.fetch).toHaveBeenCalledTimes(2);
    });

    it('negatively caches missing URLs and resolves different paths independently', async () => {
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        await handler(new Request('evb-viewer://app/assets/missing.js'));
        await handler(new Request('evb-viewer://app/assets/missing.js?retry=1'));
        await handler(new Request('evb-viewer://app/assets/other.js'));

        expect(mocks.readdirSync).toHaveBeenCalledTimes(2);
        expect(mocks.fetch).not.toHaveBeenCalled();
    });

    it('bounds the path-resolution cache and evicts the oldest request', async () => {
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;
        const paths = Array.from({length: 4_097}, (_, index) => `evb-viewer://app/assets/cache-${index}.js`);

        for (const path of paths) {
            await handler(new Request(path));
        }
        await handler(new Request(paths[0]!));

        expect(mocks.readdirSync).toHaveBeenCalledTimes(4_098);
    });

    it('validates the extensionless Electron fallback before caching it', async () => {
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        await expect(handler(new Request('evb-viewer://app/electron'))).resolves.toMatchObject({status: 404});

        expect(mocks.readdirSync).toHaveBeenCalledWith(resolve('/app/dist/electron'), {withFileTypes: true});
        expect(mocks.fetch).not.toHaveBeenCalled();
    });

    it('rejects other hosts and encoded traversal', async () => {
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        await expect(handler(new Request('evb-viewer://evil/assets/app.js'))).resolves.toMatchObject({status: 404});
        await expect(handler(new Request('evb-viewer://app/%2e%2e/secret.txt'))).resolves.toMatchObject({status: 404});
        expect(mocks.fetch).not.toHaveBeenCalled();
    });

    it('caches directory entries across sibling files and misses in packaged mode while preserving CSP headers', async () => {
        mocks.isPackaged = true;
        useStaticFiles(['/app/dist/assets/app.js', '/app/dist/assets/chunk.js', '/app/dist/fonts/inter.woff2']);
        mocks.fetch.mockImplementation(
            async () =>
                new Response('asset', {
                    status: 200,
                    headers: {
                        'content-type': 'application/octet-stream',
                        'content-security-policy': "default-src 'self'",
                    },
                }),
        );
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        const first = await handler(new Request('evb-viewer://app/assets/app.js'));
        const second = await handler(new Request('evb-viewer://app/assets/chunk.js'));
        const missing = await handler(new Request('evb-viewer://app/assets/missing.js'));
        const font = await handler(new Request('evb-viewer://app/fonts/inter.woff2'));

        expect(first.status).toBe(200);
        expect(first.headers.get('content-type')).toBe('text/javascript; charset=utf-8');
        expect(first.headers.get('content-security-policy')).toBe("default-src 'self'");
        expect(second.status).toBe(200);
        expect(missing.status).toBe(404);
        expect(font.status).toBe(200);
        expect(font.headers.get('content-type')).toBe('font/woff2');
        expect(mocks.readdirSync).toHaveBeenCalledTimes(2);
        expect(mocks.readdirSync).toHaveBeenNthCalledWith(1, resolve('/app/dist/assets'), {withFileTypes: true});
        expect(mocks.readdirSync).toHaveBeenNthCalledWith(2, resolve('/app/dist/fonts'), {withFileTypes: true});
    });

    it('negatively caches missing directories in packaged mode', async () => {
        mocks.isPackaged = true;
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        await expect(handler(new Request('evb-viewer://app/missing-dir/a.js'))).resolves.toMatchObject({status: 404});
        await expect(handler(new Request('evb-viewer://app/missing-dir/b.js'))).resolves.toMatchObject({status: 404});

        expect(mocks.readdirSync).toHaveBeenCalledOnce();
        expect(mocks.fetch).not.toHaveBeenCalled();
    });

    it('bounds the packaged directory-entry cache with LRU eviction', async () => {
        mocks.isPackaged = true;
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        for (let index = 0; index < 256; index += 1) {
            await handler(new Request(`evb-viewer://app/dir-${index}/a.js`));
        }
        expect(mocks.readdirSync).toHaveBeenCalledTimes(256);

        // Touch dir-0 to promote it as most-recently-used before adding dir-256.
        await handler(new Request('evb-viewer://app/dir-0/b.js'));
        expect(mocks.readdirSync).toHaveBeenCalledTimes(256);

        // Adding dir-256 evicts dir-1 (least-recently-used), while dir-0 stays cached.
        await handler(new Request('evb-viewer://app/dir-256/a.js'));
        expect(mocks.readdirSync).toHaveBeenCalledTimes(257);

        await handler(new Request('evb-viewer://app/dir-0/c.js'));
        expect(mocks.readdirSync).toHaveBeenCalledTimes(257);

        await handler(new Request('evb-viewer://app/dir-1/b.js'));
        expect(mocks.readdirSync).toHaveBeenCalledTimes(258);
    });

    it('does not cache directory entries in unpacked mode', async () => {
        const files = ['/app/dist/assets/app.js'];
        useStaticFiles(files);
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        // Unpacked mode (isDev: false, isPackaged: false): sibling probes hit readdirSync every time.
        const first = await handler(new Request('evb-viewer://app/assets/app.js'));
        files.push('/app/dist/assets/added.js');
        const added = await handler(new Request('evb-viewer://app/assets/added.js'));

        expect(first.status).toBe(200);
        expect(added.status).toBe(200);
        expect(mocks.readdirSync).toHaveBeenCalledTimes(2);
    });

    it('blocks traversal before reading or caching directory entries in packaged mode', async () => {
        mocks.isPackaged = true;
        useStaticFiles(['/app/dist/assets/app.js', '/app/secret.txt']);
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        await expect(handler(new Request('evb-viewer://app/..%2fsecret.txt'))).resolves.toMatchObject({status: 404});
        await expect(handler(new Request('evb-viewer://app/assets/..%2f..%2fsecret.txt'))).resolves.toMatchObject({status: 404});
        await expect(handler(new Request('evb-viewer://evil/assets/app.js'))).resolves.toMatchObject({status: 404});

        expect(mocks.readdirSync).not.toHaveBeenCalled();
        expect(mocks.fetch).not.toHaveBeenCalled();
    });
});
