import { afterEach, describe, expect, it, vi } from 'vitest';
import type { H3Event } from 'h3';

const setHeaderMock = vi.hoisted(() => vi.fn());
const requestUrlMock = vi.hoisted(() => ({ value: new URL('https://nightly.web.evb-viewer.com/') }));

vi.mock('h3', () => ({
    createError: (input: { statusCode: number; statusMessage: string }) => Object.assign(new Error(input.statusMessage), input),
    defineEventHandler: (handler: (event: H3Event) => unknown) => handler,
    getRequestURL: () => requestUrlMock.value,
    setHeader: setHeaderMock,
}));

describe('EVB_NOINDEX SEO routes', () => {
    afterEach(() => {
        vi.unstubAllEnvs();
        setHeaderMock.mockReset();
    });

    it('disallows all crawlers without a sitemap when EVB_NOINDEX=1', async () => {
        vi.stubEnv('EVB_NOINDEX', '1');
        const { default: robotsHandler } = await import('@server/routes/robots.txt');
        const body = await robotsHandler({} as H3Event);
        expect(body).toBe('User-agent: *\nDisallow: /\n');
        expect(setHeaderMock).toHaveBeenCalledWith(expect.anything(), 'content-type', 'text/plain; charset=utf-8');
    });

    it('returns HTTP 404 for sitemap.xml when EVB_NOINDEX=1', async () => {
        vi.stubEnv('EVB_NOINDEX', '1');
        const { default: sitemapHandler } = await import('@server/routes/sitemap.xml');
        expect(() => sitemapHandler({} as H3Event)).toThrow('Not Found');
    });
});
