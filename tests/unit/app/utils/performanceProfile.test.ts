import {afterEach, describe, expect, it, vi} from 'vitest';
import {
    PDF_BUFFER_MAX_CANVAS_PIXELS_DEFAULT,
    PDF_BUFFER_MAX_CANVAS_PIXELS_LOW_MEMORY,
    PDF_BUFFER_MAX_CANVAS_PIXELS_WORKSTATION,
    PDF_BUFFER_PAGES_WORKSTATION,
    PDF_PAGE_PROXY_CACHE_DEFAULT,
    PDF_PAGE_PROXY_CACHE_LOW_MEMORY,
    PDF_PAGE_PROXY_CACHE_WORKSTATION,
    PDF_RENDER_CONCURRENCY_DEFAULT,
    PDF_RENDER_CONCURRENCY_LOW_CPU,
    PDF_SETTLED_MAX_CANVAS_PIXELS_DEFAULT,
    PDF_SETTLED_MAX_CANVAS_PIXELS_HIGH_MEMORY,
    PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
    PDF_THUMBNAIL_CONCURRENCY_DEFAULT,
    PDF_THUMBNAIL_CONCURRENCY_LOW_PROFILE,
    detectBrowserEngine,
    resolveBrowserEstimatedMemoryGiB,
    resolvePerformanceProfile,
} from '@app/utils/performanceProfile';
import {resolvePdfRenderPerformancePolicy} from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';

vi.mock('@app/utils/electronPlatformBridge', () => ({getRawElectronPlatformApi: () => undefined}));
vi.mock('@app/utils/browserSettingsPersistence', () => ({readBrowserPerformanceModeSnapshot: () => 'auto'}));

afterEach(() => {
    vi.unstubAllGlobals();
});

describe('resolvePerformanceProfile', () => {
    it('retains the startup choice independently of the detected or host tier', () => {
        expect(
            resolvePerformanceProfile({
                performanceMode: 'auto',
                tier: 'low',
            }),
        ).toMatchObject({
            performanceMode: 'auto',
            tier: 'low',
        });
        expect(
            resolvePerformanceProfile({
                performanceMode: 'low',
                tier: 'low',
            }),
        ).toMatchObject({
            performanceMode: 'low',
            tier: 'low',
        });
        expect(resolvePerformanceProfile({})).toMatchObject({performanceMode: 'auto'});
    });

    it('classifies small browsers as low on evidence of few cores, little memory or a mobile device', () => {
        expect(resolvePerformanceProfile({hardwareConcurrency: 2}).tier).toBe('low');
        expect(
            resolvePerformanceProfile({
                deviceMemory: 4,
                hardwareConcurrency: 8,
            }).tier,
        ).toBe('low');
        expect(
            resolvePerformanceProfile({
                deviceMemory: 8,
                hardwareConcurrency: 8,
                mobile: true,
            }),
        ).toMatchObject({
            tier: 'low',
            mobile: true,
        });
    });

    it.each([
        {
            name: 'iPhone Safari',
            userAgent:
                'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1',
            maxTouchPoints: 5,
            mobile: true,
        },
        {
            name: 'iPadOS Safari',
            userAgent:
                'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15',
            maxTouchPoints: 5,
            mobile: true,
        },
        {
            name: 'macOS Safari',
            userAgent:
                'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15',
            maxTouchPoints: 0,
            mobile: false,
        },
    ])('reads $name from the browser navigator', ({userAgent, maxTouchPoints, mobile}) => {
        vi.stubGlobal('window', {});
        vi.stubGlobal('document', {});
        vi.stubGlobal('navigator', {
            userAgent,
            maxTouchPoints,
            hardwareConcurrency: 8,
        });

        expect(resolvePerformanceProfile()).toMatchObject({
            mobile,
            tier: mobile ? 'low' : 'medium',
        });
    });

    it('differentiates deviceMemory === undefined (Firefox vs WebKit) from deviceMemory <= 4', () => {
        const firefoxDesktopUa = 'Mozilla/5.0 (X11; Linux x86_64; rv:136.0) Gecko/20100101 Firefox/136.0';
        const safariMacUa =
            'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15';
        const safariIosUa =
            'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1';
        const chromeDesktopUa = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36';

        expect(detectBrowserEngine(firefoxDesktopUa)).toBe('firefox');
        expect(detectBrowserEngine(safariMacUa)).toBe('webkit');
        expect(detectBrowserEngine(safariIosUa)).toBe('webkit');
        expect(detectBrowserEngine(chromeDesktopUa)).toBe('chromium');
        expect(detectBrowserEngine(undefined)).toBe('unknown');

        // High-core Firefox desktop omits deviceMemory and scales to high tier (8 GiB estimate).
        expect(
            resolvePerformanceProfile({
                hardwareConcurrency: 16,
                userAgent: firefoxDesktopUa,
            }),
        ).toMatchObject({
            tier: 'high',
            mobile: false,
            lowMemory: false,
            lowCpu: false,
            settledMaxCanvasPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_HIGH_MEMORY,
        });
        // Explicit mobile Firefox user agent without an explicit mobile flag still resolves as mobile low tier.
        expect(
            resolvePerformanceProfile({
                hardwareConcurrency: 8,
                userAgent: 'Mozilla/5.0 (Android 15; Mobile; rv:136.0) Gecko/136.0 Firefox/136.0',
            }),
        ).toMatchObject({
            tier: 'low',
            mobile: true,
        });
        expect(resolveBrowserEstimatedMemoryGiB({hardwareConcurrency: 16, userAgent: firefoxDesktopUa})).toBe(8);
        expect(resolveBrowserEstimatedMemoryGiB({hardwareConcurrency: 4, userAgent: firefoxDesktopUa})).toBe(6);

        // High-core macOS Safari omits deviceMemory: avoids low tier (not throttled to 4 GiB / 1-render mode)
        // while staying at medium tier (6 GiB estimate) to protect WebKit's tighter linear-memory/canvas ceiling.
        expect(
            resolvePerformanceProfile({
                hardwareConcurrency: 16,
                userAgent: safariMacUa,
            }),
        ).toMatchObject({
            tier: 'medium',
            lowMemory: false,
            lowCpu: false,
            concurrentPdfRenders: PDF_RENDER_CONCURRENCY_DEFAULT,
            settledMaxCanvasPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_DEFAULT,
        });
        expect(resolveBrowserEstimatedMemoryGiB({hardwareConcurrency: 16, userAgent: safariMacUa})).toBe(6);

        // Mobile WebKit, low-CPU Firefox, and explicit deviceMemory <= 4 stay constrained.
        expect(resolveBrowserEstimatedMemoryGiB({hardwareConcurrency: 6, userAgent: safariIosUa})).toBe(4);
        expect(resolveBrowserEstimatedMemoryGiB({hardwareConcurrency: 2, userAgent: firefoxDesktopUa})).toBe(4);
        expect(resolvePerformanceProfile({hardwareConcurrency: 2, userAgent: firefoxDesktopUa}).tier).toBe('low');
        expect(resolveBrowserEstimatedMemoryGiB({deviceMemory: 4, hardwareConcurrency: 16, userAgent: chromeDesktopUa})).toBe(4);
        expect(resolveBrowserEstimatedMemoryGiB({deviceMemory: 8, hardwareConcurrency: 16, userAgent: chromeDesktopUa})).toBe(8);
    });

    it('does not classify the server by its own CPUs while rendering without a document', () => {
        vi.stubGlobal('navigator', {
            userAgent: 'Node.js/26',
            hardwareConcurrency: 2,
        });

        expect(resolvePerformanceProfile()).toMatchObject({
            tier: 'medium',
            mobile: false,
        });
    });

    it('does not trust clamped 8 GB deviceMemory as real high memory when total RAM is available', () => {
        expect(
            resolvePerformanceProfile({
                deviceMemory: 8,
                hardwareConcurrency: 8,
                totalMemoryBytes: 8 * 1024 ** 3,
            }),
        ).toMatchObject({
            tier: 'low',
            lowMemory: true,
            lowCpu: true,
            pdfBufferPages: 1,
            concurrentPdfRenders: PDF_RENDER_CONCURRENCY_LOW_CPU,
            maxCachedPdfPages: PDF_PAGE_PROXY_CACHE_LOW_MEMORY,
            settledMaxCanvasPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
            maxBufferCanvasPixels: PDF_BUFFER_MAX_CANVAS_PIXELS_LOW_MEMORY,
        });
    });

    it('caps the settled canvas for software rendering while keeping workstation prefetch budgets', () => {
        const profile = resolvePerformanceProfile({
            hardwareConcurrency: 24,
            totalMemoryBytes: 32 * 1024 ** 3,
            gpuStatus: {
                '2d_canvas': 'disabled_software',
                gpu_compositing: 'disabled_software',
                rasterization: 'disabled_software',
            },
        });

        expect(profile).toMatchObject({
            tier: 'high',
            lowMemory: false,
            lowCpu: true,
            pdfBufferPages: PDF_BUFFER_PAGES_WORKSTATION,
            concurrentPdfRenders: PDF_RENDER_CONCURRENCY_LOW_CPU,
            maxCachedPdfPages: PDF_PAGE_PROXY_CACHE_WORKSTATION,
            thumbnailBaseConcurrency: PDF_THUMBNAIL_CONCURRENCY_LOW_PROFILE,
            settledMaxCanvasPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
            maxBufferCanvasPixels: PDF_BUFFER_MAX_CANVAS_PIXELS_WORKSTATION,
        });
        expect(resolvePdfRenderPerformancePolicy(profile).outputScaleFloor).toBe(1);
    });

    it('requires both workstation memory and CPU before widening concurrent work', () => {
        expect(
            resolvePerformanceProfile({
                hardwareConcurrency: 8,
                totalMemoryBytes: 64 * 1024 ** 3,
            }),
        ).toMatchObject({
            tier: 'high',
            pdfBufferPages: 2,
            concurrentPdfRenders: PDF_RENDER_CONCURRENCY_DEFAULT,
            maxCachedPdfPages: PDF_PAGE_PROXY_CACHE_DEFAULT,
            thumbnailBaseConcurrency: PDF_THUMBNAIL_CONCURRENCY_DEFAULT,
            settledMaxCanvasPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_HIGH_MEMORY,
            maxBufferCanvasPixels: PDF_BUFFER_MAX_CANVAS_PIXELS_DEFAULT,
        });
    });

    it("keeps a browser in Chrome's top memory bucket at medium when it has few cores", () => {
        expect(
            resolvePerformanceProfile({
                deviceMemory: 8,
                hardwareConcurrency: 4,
            }).tier,
        ).toBe('medium');
    });
});
