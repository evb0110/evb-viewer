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

    it('rejects other hosts and encoded traversal', async () => {
        const {setupAppProtocolHandler} = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        await expect(handler(new Request('evb-viewer://evil/assets/app.js'))).resolves.toMatchObject({status: 404});
        await expect(handler(new Request('evb-viewer://app/%2e%2e/secret.txt'))).resolves.toMatchObject({status: 404});
        expect(mocks.fetch).not.toHaveBeenCalled();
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
