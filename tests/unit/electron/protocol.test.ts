import { beforeEach, describe, expect, it, vi } from 'vitest';

import { resolve, sep } from 'node:path';
import { pathToFileURL } from 'node:url';

const mocks = vi.hoisted(() => ({
    readdir: vi.fn(),
    fetch: vi.fn(),
    handle: vi.fn(),
    isPackaged: false,
    isReady: vi.fn(),
    registerSchemesAsPrivileged: vi.fn(),
    config: {
        isDev: false,
        renderer: { staticRoot: '/app/dist' },
    },
}));

vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:fs/promises')>();
    return {
        ...actual,
        readdir: mocks.readdir,
    };
});

// Serves directory listings for the given files and their parent directories,
// the only view of the renderer tree the protocol handler reads.
function listStaticDirectory(files: string[], directory: string) {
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
        throw Object.assign(new Error(`ENOENT: ${directory}`), { code: 'ENOENT' });
    }
    return [...entries].map(([name, isDirectory]) => ({
        name,
        isFile: () => !isDirectory,
        isDirectory: () => isDirectory,
    }));
}

function useStaticFiles(files: string[]) {
    mocks.readdir.mockImplementation(async (directory: string) => listStaticDirectory(files, directory));
}
vi.mock('electron', () => ({
    app: {
        get isPackaged() {
            return mocks.isPackaged;
        },
        isReady: mocks.isReady,
    },
    net: { fetch: mocks.fetch },
    protocol: {
        handle: mocks.handle,
        registerSchemesAsPrivileged: mocks.registerSchemesAsPrivileged,
    },
}));
vi.mock('@electron/config', () => ({ config: mocks.config }));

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
                    headers: { 'content-type': 'application/octet-stream' },
                }),
        );
    });

    it('skips handler registration in development and rejects registration before app readiness', async () => {
        const { setupAppProtocolHandler } = await import('@electron/protocol');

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
        ['/assets/app.js', '/assets/app.js', 'text/javascript; charset=utf-8'],
        [`/wasm/by-content/${'a'.repeat(64)}/evb-qpdf.wasm`, '/wasm/evb-qpdf.wasm', 'application/wasm'],
        [`/wasm/by-content/${'b'.repeat(64)}/evb-tesseract.mjs`, '/wasm/evb-tesseract.mjs', 'text/javascript; charset=utf-8'],
    ])('serves %s through net.fetch from %s with the required MIME type', async (requestPath, stagedPath, mimeType) => {
        const file = resolve(`/app/dist${stagedPath}`);
        useStaticFiles([file]);
        const { setupAppProtocolHandler } = await import('@electron/protocol');

        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;
        const response = await handler(new Request(`evb-viewer://app${requestPath}`));

        expect(mocks.handle).toHaveBeenCalledWith('evb-viewer', expect.any(Function));
        expect(mocks.fetch).toHaveBeenCalledWith(pathToFileURL(file).href);
        expect(response.status).toBe(200);
        expect(response.headers.get('content-type')).toBe(mimeType);
    });

    it('unconditionally aliases /wasm/by-content/<64hex>/<evb-*.wasm|mjs> even if by-content exists and rejects invalid shapes', async () => {
        const canonical = resolve('/app/dist/wasm/evb-qpdf.wasm');
        const duplicate = resolve(`/app/dist/wasm/by-content/${'c'.repeat(64)}/evb-qpdf.wasm`);
        useStaticFiles([canonical, duplicate]);
        const { setupAppProtocolHandler } = await import('@electron/protocol');

        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        const response = await handler(new Request(`evb-viewer://app/wasm/by-content/${'c'.repeat(64)}/evb-qpdf.wasm`));
        expect(response.status).toBe(200);
        expect(mocks.fetch).toHaveBeenCalledWith(pathToFileURL(canonical).href);

        await expect(handler(new Request('evb-viewer://app/wasm/by-content/not-a-hash/evb-qpdf.wasm'))).resolves.toMatchObject({
            status: 404,
        });
        await expect(handler(new Request(`evb-viewer://app/wasm/by-content/${'c'.repeat(64)}/other.wasm`))).resolves.toMatchObject({
            status: 404,
        });
    });

    it('serves a directory request from its index.html with inline production CSP', async () => {
        useStaticFiles(['/app/dist/electron/index.html']);
        const { setupAppProtocolHandler } = await import('@electron/protocol');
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
        const { setupAppProtocolHandler } = await import('@electron/protocol');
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
        const { setupAppProtocolHandler } = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        await expect(handler(new Request('evb-viewer://evil/assets/app.js'))).resolves.toMatchObject({ status: 404 });
        await expect(handler(new Request('evb-viewer://app/%2e%2e/secret.txt'))).resolves.toMatchObject({ status: 404 });
        expect(mocks.fetch).not.toHaveBeenCalled();
    });

    it('blocks traversal before reading or caching directory entries in packaged mode', async () => {
        mocks.isPackaged = true;
        useStaticFiles(['/app/dist/assets/app.js', '/app/secret.txt']);
        const { setupAppProtocolHandler } = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        await expect(handler(new Request('evb-viewer://app/..%2fsecret.txt'))).resolves.toMatchObject({ status: 404 });
        await expect(handler(new Request('evb-viewer://app/assets/..%2f..%2fsecret.txt'))).resolves.toMatchObject({ status: 404 });
        await expect(handler(new Request('evb-viewer://evil/assets/app.js'))).resolves.toMatchObject({ status: 404 });

        expect(mocks.readdir).not.toHaveBeenCalled();
        expect(mocks.fetch).not.toHaveBeenCalled();
    });

    it('deduplicates concurrent in-flight directory reads on a cold packaged directory cache', async () => {
        mocks.isPackaged = true;
        const files = [
            resolve('/app/dist/assets/chunk-1.js'),
            resolve('/app/dist/assets/chunk-2.js'),
            resolve('/app/dist/assets/chunk-3.js'),
            resolve('/app/dist/assets/chunk-4.js'),
        ];
        const gate = Promise.withResolvers<void>();
        const readStarted = Promise.withResolvers<void>();
        mocks.readdir.mockImplementation(async (directory: string) => {
            readStarted.resolve();
            await gate.promise;
            return listStaticDirectory(files, directory);
        });

        const { setupAppProtocolHandler } = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        const responsesPromise = Promise.all([
            handler(new Request('evb-viewer://app/assets/chunk-1.js')),
            handler(new Request('evb-viewer://app/assets/chunk-2.js')),
            handler(new Request('evb-viewer://app/assets/chunk-3.js')),
            handler(new Request('evb-viewer://app/assets/chunk-4.js')),
            handler(new Request('evb-viewer://app/assets/chunk-1.js')),
        ]);
        await readStarted.promise;
        expect(mocks.readdir).toHaveBeenCalledTimes(1);

        gate.resolve();
        const responses = await responsesPromise;
        expect(responses.map((response) => response.status)).toEqual([200, 200, 200, 200, 200]);
        expect(mocks.readdir).toHaveBeenCalledTimes(1);
    });

    it('does not permanently cache transient EBUSY directory read failures in packaged mode', async () => {
        mocks.isPackaged = true;
        const files = [resolve('/app/dist/assets/transient.js')];
        mocks.readdir
            .mockRejectedValueOnce(Object.assign(new Error('EBUSY'), { code: 'EBUSY' }))
            .mockImplementationOnce(async (directory: string) => listStaticDirectory(files, directory));

        const { setupAppProtocolHandler } = await import('@electron/protocol');
        setupAppProtocolHandler();
        const handler = mocks.handle.mock.calls[0]?.[1] as (request: Request) => Promise<Response>;

        const first = await handler(new Request('evb-viewer://app/assets/transient.js'));
        expect(first.status).toBe(404);

        const second = await handler(new Request('evb-viewer://app/assets/transient.js'));
        expect(second.status).toBe(200);
        expect(mocks.readdir).toHaveBeenCalledTimes(2);
    });
});
