import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    PDF_BUFFER_MAX_CANVAS_PIXELS_DEFAULT,
    PDF_BUFFER_MAX_CANVAS_PIXELS_LOW_MEMORY,
    PDF_PAGE_PROXY_CACHE_DEFAULT,
    PDF_PAGE_PROXY_CACHE_LOW_MEMORY,
    PDF_RENDER_CONCURRENCY_DEFAULT,
    PDF_RENDER_CONCURRENCY_LOW_CPU,
    PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
    PDF_SETTLED_MAX_CANVAS_DIMENSION_DEFAULT,
    PDF_SETTLED_MAX_CANVAS_PIXELS_DEFAULT,
    PDF_SETTLED_MAX_CANVAS_PIXELS_HIGH_MEMORY,
    PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
    PDF_THUMBNAIL_CONCURRENCY_DEFAULT,
    PDF_THUMBNAIL_CONCURRENCY_LOW_PROFILE,
    probeBrowserSoftwareWebGl,
    resetPerformanceProfileCacheForTests,
    resolveBrowserEstimatedMemoryGiB,
    resolvePerformanceProfile,
} from '@app/utils/performanceProfile';
import { detectBrowserEngine } from '@app/utils/browserEngine';
import { resolvePdfRenderPerformancePolicy } from '@app/modules/pdf-viewer/engine/pdf-render-performance/resolvePdfRenderPerformancePolicy';

const getRawElectronPlatformApi = vi.hoisted(() => vi.fn());
vi.mock('@app/utils/electronPlatformBridge', () => ({ getRawElectronPlatformApi }));
vi.mock('@app/utils/browserSettingsPersistence', () => ({ readBrowserPerformanceModeSnapshot: () => 'auto' }));

afterEach(() => {
    getRawElectronPlatformApi.mockReset();
    resetPerformanceProfileCacheForTests();
    vi.restoreAllMocks();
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
        expect(resolvePerformanceProfile({})).toMatchObject({ performanceMode: 'auto' });
    });

    it('classifies browsers by RAM and CPU rather than throttling high-memory phones to low tier', () => {
        expect(resolvePerformanceProfile({ hardwareConcurrency: 2 }).tier).toBe('low');
        expect(
            resolvePerformanceProfile({
                deviceMemory: 4,
                hardwareConcurrency: 8,
            }).tier,
        ).toBe('low');
        expect(
            resolvePerformanceProfile({
                deviceMemory: 4,
                hardwareConcurrency: 8,
                mobile: true,
            }),
        ).toMatchObject({
            tier: 'low',
            mobile: true,
        });
        expect(
            resolvePerformanceProfile({
                hardwareConcurrency: 8,
                mobile: true,
            }),
        ).toMatchObject({
            tier: 'low',
            mobile: true,
        });
        expect(
            resolvePerformanceProfile({
                deviceMemory: 8,
                hardwareConcurrency: 8,
                mobile: true,
            }),
        ).toMatchObject({
            tier: 'high',
            mobile: true,
            lowMemory: false,
            lowCpu: false,
            settledMaxCanvasDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
        });
        expect(
            resolvePerformanceProfile({
                deviceMemory: 8,
                hardwareConcurrency: 6,
                mobile: true,
            }),
        ).toMatchObject({
            tier: 'medium',
            mobile: true,
            lowMemory: false,
            lowCpu: false,
        });
    });

    it('prefetches like the default tier on a phone with no evidence of little RAM or few cores', () => {
        expect(resolvePerformanceProfile({ deviceMemory: 8, hardwareConcurrency: 8, mobile: true })).toMatchObject({
            tier: 'high',
            pdfBufferPages: 2,
            concurrentPdfRenders: 3,
            maxBufferCanvasPixels: 16_777_216,
            maxCachedPdfPages: 48,
        });
        expect(resolvePerformanceProfile({ hardwareConcurrency: 8, mobile: true })).toMatchObject({
            tier: 'low',
            pdfBufferPages: 2,
            concurrentPdfRenders: 3,
            maxBufferCanvasPixels: 16_777_216,
            maxCachedPdfPages: 16,
        });
        expect(resolvePerformanceProfile({ deviceMemory: 2, hardwareConcurrency: 8, mobile: true })).toMatchObject({
            pdfBufferPages: 1,
            concurrentPdfRenders: 1,
            maxBufferCanvasPixels: 4_194_304,
        });
        expect(resolvePerformanceProfile({ deviceMemory: 8, hardwareConcurrency: 2, mobile: true })).toMatchObject({
            pdfBufferPages: 1,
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
    ])('reads $name from the browser navigator', ({ userAgent, maxTouchPoints, mobile }) => {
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
        expect(resolveBrowserEstimatedMemoryGiB({ hardwareConcurrency: 16, userAgent: firefoxDesktopUa })).toBe(8);
        expect(resolveBrowserEstimatedMemoryGiB({ hardwareConcurrency: 4, userAgent: firefoxDesktopUa })).toBe(6);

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
        expect(resolveBrowserEstimatedMemoryGiB({ hardwareConcurrency: 16, userAgent: safariMacUa })).toBe(6);

        // Mobile WebKit, low-CPU Firefox, and explicit deviceMemory <= 4 stay constrained.
        expect(resolveBrowserEstimatedMemoryGiB({ hardwareConcurrency: 6, userAgent: safariIosUa })).toBe(4);
        expect(resolveBrowserEstimatedMemoryGiB({ hardwareConcurrency: 2, userAgent: firefoxDesktopUa })).toBe(4);
        expect(resolvePerformanceProfile({ hardwareConcurrency: 2, userAgent: firefoxDesktopUa }).tier).toBe('low');
        expect(resolveBrowserEstimatedMemoryGiB({ deviceMemory: 4, hardwareConcurrency: 16, userAgent: chromeDesktopUa })).toBe(4);
        expect(resolveBrowserEstimatedMemoryGiB({ deviceMemory: 8, hardwareConcurrency: 16, userAgent: chromeDesktopUa })).toBe(8);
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

    it('tightens settled, edge, buffer, and cache caps for verified software rendering on workstations', () => {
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
            softwareGpu: true,
            lowMemory: false,
            lowCpu: true,
            pdfBufferPages: 1,
            concurrentPdfRenders: PDF_RENDER_CONCURRENCY_LOW_CPU,
            maxCachedPdfPages: PDF_PAGE_PROXY_CACHE_LOW_MEMORY,
            thumbnailBaseConcurrency: PDF_THUMBNAIL_CONCURRENCY_LOW_PROFILE,
            settledMaxCanvasPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
            settledMaxCanvasDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
            maxBufferCanvasPixels: PDF_BUFFER_MAX_CANVAS_PIXELS_LOW_MEMORY,
        });
        expect(resolvePdfRenderPerformancePolicy(profile).outputScaleFloor).toBe(1);
    });

    it.each([
        {
            name: 'SwiftShader via WEBGL_debug_renderer_info',
            unmasked: 'ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver)',
            fallback: 'WebKit WebGL',
            expected: true,
        },
        {
            name: 'llvmpipe via WEBGL_debug_renderer_info',
            unmasked: 'llvmpipe (LLVM 17.0.6, 256 bits)',
            fallback: 'Mozilla',
            expected: true,
        },
        {
            name: 'Microsoft Basic Render Driver / WARP via gl.RENDERER fallback',
            unmasked: null,
            fallback: 'ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11 vs_5_0 ps_5_0, D3D11)',
            expected: true,
        },
        {
            name: 'WARP marker via gl.RENDERER fallback',
            unmasked: null,
            fallback: 'Direct3D11 WARP',
            expected: true,
        },
        {
            name: 'hardware Apple GPU',
            unmasked: 'ANGLE (Apple, ANGLE Metal Renderer: Apple M2 Max, Unspecified Version)',
            fallback: 'WebKit WebGL',
            expected: false,
        },
        {
            name: 'masked generic browser WebGL renderer',
            unmasked: null,
            fallback: 'WebKit WebGL',
            expected: false,
        },
    ])('probes detached WebGL once for $name, releases context, and never logs raw strings', ({ unmasked, fallback, expected }) => {
        const loseContext = vi.fn();
        const logSpy = vi.spyOn(console, 'log').mockImplementation(() => {});
        const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
        const infoSpy = vi.spyOn(console, 'info').mockImplementation(() => {});
        const createdCanvases: Array<{ width: number; height: number }> = [];
        const mockDocument = {
            createElement: vi.fn(() => {
                const canvas = {
                    width: 0,
                    height: 0,
                    getContext: vi.fn((contextId: string) => {
                        if (contextId !== 'webgl') {
                            return null;
                        }
                        return {
                            RENDERER: 0x1f01,
                            getExtension: (name: string) => {
                                if (name === 'WEBGL_debug_renderer_info' && unmasked !== null) {
                                    return { UNMASKED_RENDERER_WEBGL: 0x9246 };
                                }
                                if (name === 'WEBGL_lose_context') {
                                    return { loseContext };
                                }
                                return null;
                            },
                            getParameter: (param: number) => {
                                if (param === 0x9246) {
                                    return unmasked;
                                }
                                if (param === 0x1f01) {
                                    return fallback;
                                }
                                return null;
                            },
                        };
                    }),
                };
                createdCanvases.push(canvas);
                return canvas as unknown as HTMLCanvasElement;
            }),
        };

        expect(probeBrowserSoftwareWebGl(mockDocument)).toBe(expected);
        expect(loseContext).toHaveBeenCalledOnce();
        expect(createdCanvases).toHaveLength(1);
        expect(createdCanvases[0]).toMatchObject({ width: 0, height: 0 });
        expect(logSpy).not.toHaveBeenCalled();
        expect(warnSpy).not.toHaveBeenCalled();
        expect(infoSpy).not.toHaveBeenCalled();

        // Browser Auto mode integrates the probe once and stores only a coarse boolean.
        resetPerformanceProfileCacheForTests();
        vi.stubGlobal('window', {});
        vi.stubGlobal('document', mockDocument);
        vi.stubGlobal('navigator', {
            deviceMemory: 8,
            hardwareConcurrency: 12,
            userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36',
        });
        const firstProfile = resolvePerformanceProfile();
        const secondProfile = resolvePerformanceProfile();

        expect(firstProfile.softwareGpu).toBe(expected);
        expect(secondProfile.softwareGpu).toBe(expected);
        expect(mockDocument.createElement).toHaveBeenCalledTimes(2); // 1 direct probe + 1 cached Auto probe
        expect(JSON.stringify(firstProfile)).not.toContain('SwiftShader');
        expect(JSON.stringify(firstProfile)).not.toContain('llvmpipe');
        expect(JSON.stringify(firstProfile)).not.toContain('WARP');
        expect(JSON.stringify(firstProfile)).not.toContain('Apple M2');

        if (expected) {
            expect(firstProfile.settledMaxCanvasPixels).toBe(PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER);
            expect(firstProfile.settledMaxCanvasDimension).toBe(PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED);
            expect(firstProfile.maxBufferCanvasPixels).toBe(PDF_BUFFER_MAX_CANVAS_PIXELS_LOW_MEMORY);
            expect(resolvePdfRenderPerformancePolicy(firstProfile).outputScaleFloor).toBe(1);
        } else {
            expect(firstProfile.settledMaxCanvasPixels).toBe(PDF_SETTLED_MAX_CANVAS_PIXELS_HIGH_MEMORY);
            expect(firstProfile.settledMaxCanvasDimension).toBe(PDF_SETTLED_MAX_CANVAS_DIMENSION_DEFAULT);
            expect(firstProfile.maxBufferCanvasPixels).toBe(PDF_BUFFER_MAX_CANVAS_PIXELS_DEFAULT);
            expect(resolvePdfRenderPerformancePolicy(firstProfile).outputScaleFloor).toBe(2);
        }
    });

    const metal = 'ANGLE (Apple, ANGLE Metal Renderer: Apple M3 Pro)';
    it.each([
        { name: 'late Metal startup', renderer: metal, webgl: 'disabled_off', safeMode: false, limited: false },
        { name: 'software renderer', renderer: 'ANGLE (Google, SwiftShader)', webgl: 'disabled_off', safeMode: false, limited: true },
        { name: 'blocked WebGL', renderer: null, webgl: 'disabled_off', safeMode: false, limited: true },
        { name: 'masked renderer', renderer: '', webgl: 'disabled_off', safeMode: false, limited: true },
        { name: 'safe mode', renderer: metal, webgl: 'disabled_off', safeMode: true, limited: true },
        { name: 'software 2D with working WebGL', renderer: metal, webgl: 'enabled', safeMode: false, limited: true },
    ])('chooses the desktop canvas budget for $name', ({ renderer, webgl, safeMode, limited }) => {
        getRawElectronPlatformApi.mockReturnValue({
            host: {
                getResourceProfile: () => ({
                    logicalCpus: 11,
                    totalRamBytes: 36 * 1024 ** 3,
                    safeMode,
                    performanceMode: 'auto',
                    tier: 'high',
                    gpuStatus: {
                        '2d_canvas': 'disabled_software',
                        gpu_compositing: 'disabled_software',
                        rasterization: 'disabled_software',
                        webgl,
                    },
                }),
            },
        });
        const loseContext = vi.fn();
        vi.stubGlobal('document', {
            createElement: () => ({
                getContext: () =>
                    renderer === null
                        ? null
                        : {
                              getExtension: (name: string) =>
                                  name === 'WEBGL_debug_renderer_info' ? { UNMASKED_RENDERER_WEBGL: 0x9246 } : { loseContext },
                              getParameter: () => renderer,
                          },
            }),
        });

        const profile = resolvePerformanceProfile();
        expect(profile.softwareGpu).toBe(limited);
        expect(profile.settledMaxCanvasPixels).toBe(
            limited ? PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER : PDF_SETTLED_MAX_CANVAS_PIXELS_HIGH_MEMORY,
        );
        expect(resolvePdfRenderPerformancePolicy(profile).outputScaleFloor).toBe(limited ? 1 : 2);
        if (!limited) {
            expect(loseContext).toHaveBeenCalledOnce();
        }
    });

    it('treats blocked or unavailable WebGL as unknown while preserving capable 1x defaults and manual Low override', () => {
        const blockedDocument = {
            createElement: vi.fn(() => ({
                width: 0,
                height: 0,
                getContext: vi.fn(() => null),
            })),
        };
        vi.stubGlobal('window', {});
        vi.stubGlobal('document', blockedDocument);
        vi.stubGlobal('navigator', {
            deviceMemory: 8,
            hardwareConcurrency: 8,
            userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36',
        });

        const capableProfile = resolvePerformanceProfile();
        expect(capableProfile).toMatchObject({
            tier: 'high',
            softwareGpu: false,
            settledMaxCanvasDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_DEFAULT,
            settledMaxCanvasPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_HIGH_MEMORY,
        });
        expect(resolvePdfRenderPerformancePolicy(capableProfile).outputScaleFloor).toBe(2);

        const manualLowProfile = resolvePerformanceProfile({
            deviceMemory: 8,
            hardwareConcurrency: 8,
            performanceMode: 'low',
        });
        expect(manualLowProfile).toMatchObject({
            tier: 'low',
            softwareGpu: false,
            settledMaxCanvasDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
            settledMaxCanvasPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
        });
        expect(resolvePdfRenderPerformancePolicy(manualLowProfile).outputScaleFloor).toBe(1);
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
