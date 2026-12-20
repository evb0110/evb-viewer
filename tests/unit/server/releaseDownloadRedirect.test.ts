import { resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { parseAllowedReleaseRedirectUrl, toLandingReleaseDownloadHref } from '../../../landing/shared/releaseDownloadRoute';

const eventStub = {} as never;
const endpointPath = resolve(process.cwd(), 'landing/server/api/releases/download/[tag]/[asset].get.ts');

function stubEndpointGlobals(options: {
    params: Record<string, string | undefined>;
    fetchImpl: ReturnType<typeof vi.fn>;
    runtimeConfig?: Record<string, string>;
}) {
    const setHeader = vi.fn();
    const sendRedirect = vi.fn((_event: unknown, location: string, code: number) => ({ location, code }));
    const createError = vi.fn((details: { statusCode: number; statusMessage: string }) =>
        Object.assign(new Error(details.statusMessage), details),
    );
    vi.stubGlobal('defineEventHandler', (handler: unknown) => handler);
    vi.stubGlobal('setHeader', setHeader);
    vi.stubGlobal('getRouterParam', (_event: unknown, key: string) => options.params[key]);
    vi.stubGlobal('useRuntimeConfig', () => ({
        githubDownloadBase: 'https://github.com',
        githubOwner: 'evb0110',
        githubRepo: 'evb-viewer',
        ...options.runtimeConfig,
    }));
    vi.stubGlobal('fetch', options.fetchImpl);
    vi.stubGlobal('sendRedirect', sendRedirect);
    vi.stubGlobal('createError', createError);
    return { setHeader, sendRedirect, createError };
}

describe('release download route helpers', () => {
    it('rewrites canonical GitHub installer URLs onto the same-origin download route', () => {
        expect(
            toLandingReleaseDownloadHref(
                'https://github.com/evb0110/evb-viewer/releases/download/v0.1.598/EVB-Viewer-0.1.598-android-arm64.apk',
                'https://github.com/evb0110/evb-viewer',
            ),
        ).toBe('/api/releases/download/v0.1.598/EVB-Viewer-0.1.598-android-arm64.apk');
    });

    it('leaves non-installer, non-matching repo, and non-GitHub URLs untouched', () => {
        expect(
            toLandingReleaseDownloadHref(
                'https://github.com/evb0110/evb-viewer/releases/download/v0.1.598/SHA256SUMS',
                'https://github.com/evb0110/evb-viewer',
            ),
        ).toBe('https://github.com/evb0110/evb-viewer/releases/download/v0.1.598/SHA256SUMS');
        expect(
            toLandingReleaseDownloadHref(
                'https://github.com/other/repo/releases/download/v1.0.0/EVB-Viewer-1.0.0-android-arm64.apk',
                'https://github.com/evb0110/evb-viewer',
            ),
        ).toBe('https://github.com/other/repo/releases/download/v1.0.0/EVB-Viewer-1.0.0-android-arm64.apk');
        expect(
            toLandingReleaseDownloadHref(
                'https://127.0.0.1:4443/EVB-Viewer-0.1.534-android-arm64.apk',
                'https://github.com/evb0110/evb-viewer',
            ),
        ).toBe('https://127.0.0.1:4443/EVB-Viewer-0.1.534-android-arm64.apk');
    });

    it('accepts only HTTPS redirects to GitHub release asset hosts', () => {
        const signed =
            'https://release-assets.githubusercontent.com/github-production-release-asset/1/2?response-content-disposition=attachment';
        expect(parseAllowedReleaseRedirectUrl(signed)).toBe(signed);
        expect(parseAllowedReleaseRedirectUrl('https://objects.githubusercontent.com/file.apk')).toBe(
            'https://objects.githubusercontent.com/file.apk',
        );
        expect(parseAllowedReleaseRedirectUrl('http://release-assets.githubusercontent.com/file.apk')).toBeNull();
        expect(parseAllowedReleaseRedirectUrl('https://evil.example.test/file.apk')).toBeNull();
    });
});

describe('release download redirect endpoint', () => {
    beforeEach(() => {
        vi.resetModules();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
    });

    it('redirects directly to release-assets.githubusercontent.com when GitHub returns 302', async () => {
        const signedUrl =
            'https://release-assets.githubusercontent.com/github-production-release-asset/1127162843/abc?response-content-disposition=attachment';
        const fetchImpl = vi.fn(
            async () =>
                new Response(null, {
                    status: 302,
                    headers: { location: signedUrl },
                }),
        );
        const { setHeader, sendRedirect } = stubEndpointGlobals({
            params: {
                tag: 'v0.1.598',
                asset: 'EVB-Viewer-0.1.598-android-arm64.apk',
            },
            fetchImpl,
        });

        const { default: handler } = await import(endpointPath);
        const result = await handler(eventStub);

        expect(setHeader).toHaveBeenCalledWith(eventStub, 'cache-control', 'private, no-store, max-age=0');
        expect(fetchImpl).toHaveBeenCalledWith(
            'https://github.com/evb0110/evb-viewer/releases/download/v0.1.598/EVB-Viewer-0.1.598-android-arm64.apk',
            expect.objectContaining({
                method: 'HEAD',
                redirect: 'manual',
                signal: expect.any(AbortSignal),
            }),
        );
        expect(sendRedirect).toHaveBeenCalledWith(eventStub, signedUrl, 302);
        expect(result).toEqual({ location: signedUrl, code: 302 });
    });

    it('rejects invalid tags, traversal segments, and non-installer filenames with 400', async () => {
        const fetchImpl = vi.fn();
        stubEndpointGlobals({
            params: {
                tag: '../evil',
                asset: 'EVB-Viewer-0.1.598-android-arm64.apk',
            },
            fetchImpl,
        });
        const { default: handler } = await import(endpointPath);
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 400 });

        stubEndpointGlobals({
            params: {
                tag: 'v0.1.598',
                asset: 'SHA256SUMS',
            },
            fetchImpl,
        });
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 400 });
        expect(fetchImpl).not.toHaveBeenCalled();
    });

    it('serves Next installers only from next-v tags and Electron installers only from Electron tags', async () => {
        const nextTag = 'next-v0.2.0-nightly.20261221.1';
        const nextAsset = 'EVB-Viewer-Next-0.2.0-nightly.20261221.1-arm64.dmg';
        const fetchImpl = vi.fn(
            async () => new Response(null, { status: 302, headers: { location: 'https://release-assets.githubusercontent.com/x' } }),
        );
        for (const params of [
            { tag: nextTag, asset: 'EVB-Viewer-0.1.598-arm64.dmg' },
            { tag: 'v0.1.598', asset: nextAsset },
            { tag: 'next-v0.2.0', asset: nextAsset },
        ]) {
            stubEndpointGlobals({ params, fetchImpl });
            const { default: handler } = await import(endpointPath);
            await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 400 });
        }
        expect(fetchImpl).not.toHaveBeenCalled();

        stubEndpointGlobals({ params: { tag: nextTag, asset: nextAsset }, fetchImpl });
        const { default: handler } = await import(endpointPath);
        expect(await handler(eventStub)).toEqual({ location: 'https://release-assets.githubusercontent.com/x', code: 302 });
        expect(fetchImpl).toHaveBeenCalledWith(
            `https://github.com/evb0110/evb-viewer/releases/download/${nextTag}/${nextAsset}`,
            expect.objectContaining({ method: 'HEAD' }),
        );
    });

    it('returns 404 when GitHub reports the release asset does not exist', async () => {
        const fetchImpl = vi.fn(async () => new Response(null, { status: 404 }));
        stubEndpointGlobals({
            params: {
                tag: 'v0.1.598',
                asset: 'EVB-Viewer-0.1.598-android-arm64.apk',
            },
            fetchImpl,
        });
        const { default: handler } = await import(endpointPath);
        await expect(handler(eventStub)).rejects.toMatchObject({ statusCode: 404 });
    });

    it('falls back to the canonical GitHub release URL if probing times out or redirects to an untrusted host', async () => {
        const consoleWarn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
        const canonical = 'https://github.com/evb0110/evb-viewer/releases/download/v0.1.598/EVB-Viewer-0.1.598-android-arm64.apk';

        const timeoutFetch = vi.fn().mockRejectedValue(new DOMException('timeout', 'TimeoutError'));
        const timeoutStubs = stubEndpointGlobals({
            params: {
                tag: 'v0.1.598',
                asset: 'EVB-Viewer-0.1.598-android-arm64.apk',
            },
            fetchImpl: timeoutFetch,
        });
        const { default: handler } = await import(endpointPath);
        expect(await handler(eventStub)).toEqual({ location: canonical, code: 302 });
        expect(timeoutStubs.sendRedirect).toHaveBeenCalledWith(eventStub, canonical, 302);
        expect(consoleWarn).toHaveBeenCalledWith(
            'Unable to resolve direct release asset redirect',
            expect.objectContaining({ outcome: 'fallback-to-github' }),
        );

        const untrustedFetch = vi.fn(
            async () =>
                new Response(null, {
                    status: 302,
                    headers: { location: 'https://untrusted.example.test/file.apk' },
                }),
        );
        const untrustedStubs = stubEndpointGlobals({
            params: {
                tag: 'v0.1.598',
                asset: 'EVB-Viewer-0.1.598-android-arm64.apk',
            },
            fetchImpl: untrustedFetch,
        });
        expect(await handler(eventStub)).toEqual({ location: canonical, code: 302 });
        expect(untrustedStubs.sendRedirect).toHaveBeenCalledWith(eventStub, canonical, 302);
    });
});
