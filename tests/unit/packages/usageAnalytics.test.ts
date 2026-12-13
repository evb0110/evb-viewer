import { describe, expect, it, vi } from 'vitest';
import {
    buildUmamiPayload,
    extractReferrerOrigin,
    parseUsageAnalyticsConfig,
    parseUsageAnalyticsOrigin,
    sendUsageEvent,
    stripUrlQueryAndFragment,
} from '@usageAnalytics';

describe('usageAnalytics', () => {
    it('strips queries and fragments from paths and reduces referrers to their origin', () => {
        expect(stripUrlQueryAndFragment('/docs?token=secret#section-2')).toBe('/docs');
        expect(stripUrlQueryAndFragment('https://web.evb-viewer.com/ru?file=/secret/a.pdf#page=3')).toBe('/ru');
        expect(stripUrlQueryAndFragment('')).toBe('/');
        expect(stripUrlQueryAndFragment('features?a=1')).toBe('/features');

        expect(extractReferrerOrigin('https://google.com/search?q=evb+viewer#top')).toBe('https://google.com');
        expect(extractReferrerOrigin('file:///Users/alice/secret.pdf')).toBe('');
        expect(extractReferrerOrigin('chrome-extension://abc/index.html')).toBe('');
        expect(extractReferrerOrigin('')).toBe('');
    });

    it('builds an Umami event payload without leaking query strings, referrer paths, or null values', () => {
        const body = buildUmamiPayload({
            websiteId: 'site-123',
            hostname: 'web.evb-viewer.com',
            path: '/?doc=private.pdf#p=5',
            referrer: 'https://evb-viewer.com/ru/features?utm_source=x#hero',
            language: 'en-US',
            screen: '1440x900',
            name: 'document_opened',
            data: {
                documentKind: 'pdf',
                openMethod: 'picker',
                destinationHost: null,
                count: 2,
                invalidNum: Number.NaN,
                ok: true,
            },
        });

        expect(body).toEqual({
            type: 'event',
            payload: {
                website: 'site-123',
                hostname: 'web.evb-viewer.com',
                url: '/',
                referrer: 'https://evb-viewer.com',
                language: 'en-US',
                screen: '1440x900',
                name: 'document_opened',
                data: {
                    documentKind: 'pdf',
                    openMethod: 'picker',
                    count: 2,
                    ok: true,
                },
            },
        });
    });

    it('validates runtime analytics configuration and rejects disabled or malformed values', () => {
        expect(
            parseUsageAnalyticsConfig({
                enabled: 1,
                endpoint: 'https://stats.evb-viewer.com/api/send',
                websiteId: 'abc',
            }),
        ).toEqual({
            enabled: true,
            endpoint: 'https://stats.evb-viewer.com/api/send',
            websiteId: 'abc',
        });

        expect(
            parseUsageAnalyticsConfig({
                enabled: false,
                endpoint: 'https://stats.evb-viewer.com/api/send',
                websiteId: 'abc',
            }),
        ).toBeNull();

        expect(
            parseUsageAnalyticsConfig({
                enabled: true,
                endpoint: 'javascript:alert(1)',
                websiteId: 'abc',
            }),
        ).toBeNull();

        expect(
            parseUsageAnalyticsConfig({
                enabled: true,
                endpoint: 'https://stats.evb-viewer.com/api/send',
                websiteId: '   ',
            }),
        ).toBeNull();

        expect(parseUsageAnalyticsOrigin('https://stats.evb-viewer.com/api/send')).toBe('https://stats.evb-viewer.com');
        expect(parseUsageAnalyticsOrigin('not-a-url')).toBe('');
    });

    it('sends POST requests without custom Content-Type header and swallows transport errors', async () => {
        const fetchMock = vi.fn(async () => ({ ok: true }));
        const body = buildUmamiPayload({
            websiteId: 'site-1',
            hostname: 'evb-viewer.com',
            path: '/',
        });

        await expect(sendUsageEvent('https://stats.evb-viewer.com/api/send', body, fetchMock)).resolves.toBe(true);
        expect(fetchMock).toHaveBeenCalledWith('https://stats.evb-viewer.com/api/send', {
            method: 'POST',
            body: JSON.stringify(body),
            keepalive: true,
            credentials: 'omit',
            mode: 'cors',
        });

        const failingFetch = vi.fn(async () => {
            throw new Error('offline');
        });
        await expect(sendUsageEvent('https://stats.evb-viewer.com/api/send', body, failingFetch)).resolves.toBe(false);

        const errorStatusFetch = vi.fn(async () => ({ ok: false }));
        await expect(sendUsageEvent('https://stats.evb-viewer.com/api/send', body, errorStatusFetch)).resolves.toBe(false);

        await expect(sendUsageEvent('not-a-url', body, fetchMock)).resolves.toBe(false);
    });
});
