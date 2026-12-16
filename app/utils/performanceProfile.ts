import { getRawElectronPlatformApi } from '@app/utils/electronPlatformBridge';
import { readBrowserPerformanceModeSnapshot } from '@app/utils/browserSettingsPersistence';
import {
    HOST_TIER_HIGH_CPU_MIN,
    HOST_TIER_LOW_CPU_MAX,
    HOST_TIER_LOW_RAM_MAX_GIB,
    resolveDetectedHostResourceTier,
    resolveHostPhysicalMemoryClass,
    usesSoftwareCanvasRendering,
    type IHostGpuStatusSnapshot,
    type THostPhysicalMemoryClass,
    type THostResourceTier,
    type TPerformanceMode,
} from '@contracts/hostResourceProfile';

export const PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER = 2 ** 23;
export const PDF_SETTLED_MAX_CANVAS_PIXELS_DEFAULT = 2 ** 25;
export const PDF_SETTLED_MAX_CANVAS_PIXELS_HIGH_MEMORY = 2 ** 26;
export const PDF_SETTLED_MAX_CANVAS_PIXELS_WORKSTATION = 2 ** 27;
export const PDF_SETTLED_MAX_CANVAS_DIMENSION_DEFAULT = 16_384;
export const PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED = 4_096;
const PDF_BUFFER_PAGES_DEFAULT = 2;
export const PDF_BUFFER_PAGES_WORKSTATION = 4;
const PDF_BUFFER_PAGES_LOW_MEMORY = 1;
export const PDF_RENDER_CONCURRENCY_DEFAULT = 3;
export const PDF_RENDER_CONCURRENCY_LOW_CPU = 1;
const PDF_RENDER_CONCURRENCY_WORKSTATION_MAX = 6;
export const PDF_PAGE_PROXY_CACHE_DEFAULT = 48;
export const PDF_PAGE_PROXY_CACHE_WORKSTATION = 96;
export const PDF_PAGE_PROXY_CACHE_LOW_MEMORY = 16;
export const PDF_THUMBNAIL_CONCURRENCY_DEFAULT = 2;
export const PDF_THUMBNAIL_CONCURRENCY_LOW_PROFILE = 1;
export const PDF_THUMBNAIL_CONCURRENCY_WORKSTATION = 4;
export const PDF_BUFFER_MAX_CANVAS_PIXELS_DEFAULT = 16_777_216;
export const PDF_BUFFER_MAX_CANVAS_PIXELS_LOW_MEMORY = 4_194_304;
export const PDF_BUFFER_MAX_CANVAS_PIXELS_WORKSTATION = 33_554_432;
// iOS and Android kill a browser tab far below desktop limits (iOS Jetsam), and
// a mobile browser reports no RAM to scale from.
export const MOBILE_RASTER_BUDGET_MAX_BYTES = 384 * 1024 ** 2;
// Required visible rasters are admitted over the budget, so the per-page canvas
// keeps two side-by-side visible RGBA pages inside the mobile ceiling.
const MOBILE_MAX_CANVAS_PIXELS = MOBILE_RASTER_BUDGET_MAX_BYTES / (2 * 4);
const SOFTWARE_WEBGL_RENDERER_PATTERN = /\b(?:SwiftShader|llvmpipe|Microsoft Basic Render Driver|WARP|Software Adapter)\b/iu;

interface IWebGlDebugRendererInfoExtension {
    readonly UNMASKED_RENDERER_WEBGL: number;
}

interface IWebGlLoseContextExtension {
    loseContext(): void;
}

export function isSoftwareWebGlRendererString(renderer: string | null | undefined): boolean {
    return typeof renderer === 'string' && SOFTWARE_WEBGL_RENDERER_PATTERN.test(renderer);
}

export interface IWebGlProbeDocument {
    createElement(tagName: 'canvas'): HTMLCanvasElement;
}

/**
 * One-shot detached 1x1 WebGL probe for browser Auto mode. Recognizes explicit
 * software renderers, returns only a coarse boolean (never logging, storing, or
 * emitting raw driver strings), and releases the WebGL context immediately.
 * When checking an apparent software fallback, require a working context
 * without a major performance caveat and an unmasked renderer to clear it.
 */
export function probeBrowserSoftwareWebGl(doc?: IWebGlProbeDocument | null, softwareFallback = false): boolean {
    const targetDocument: IWebGlProbeDocument | null = doc === undefined ? (typeof document !== 'undefined' ? document : null) : doc;
    if (!targetDocument || typeof targetDocument.createElement !== 'function') {
        return softwareFallback;
    }
    let canvas: HTMLCanvasElement | null = null;
    try {
        canvas = targetDocument.createElement('canvas');
        if (!canvas || typeof canvas.getContext !== 'function') {
            return softwareFallback;
        }
        canvas.width = 1;
        canvas.height = 1;
        const contextOptions: WebGLContextAttributes = {
            antialias: false,
            depth: false,
            failIfMajorPerformanceCaveat: softwareFallback,
            preserveDrawingBuffer: false,
            stencil: false,
        };
        const gl =
            (canvas.getContext('webgl', contextOptions) as WebGLRenderingContext | null) ??
            (canvas.getContext('webgl2', contextOptions) as WebGL2RenderingContext | null);
        if (!gl) {
            return softwareFallback;
        }
        try {
            const debugInfo =
                typeof gl.getExtension === 'function'
                    ? (gl.getExtension('WEBGL_debug_renderer_info') as IWebGlDebugRendererInfoExtension | null)
                    : null;
            let renderer: unknown;
            if (debugInfo && typeof debugInfo.UNMASKED_RENDERER_WEBGL === 'number') {
                renderer = gl.getParameter(debugInfo.UNMASKED_RENDERER_WEBGL);
            }
            if (typeof renderer !== 'string' || renderer.length === 0) {
                if (softwareFallback) {
                    return true;
                }
                renderer = typeof gl.RENDERER === 'number' ? gl.getParameter(gl.RENDERER) : null;
            }
            return isSoftwareWebGlRendererString(typeof renderer === 'string' ? renderer : null);
        } finally {
            try {
                const loseContext =
                    typeof gl.getExtension === 'function'
                        ? (gl.getExtension('WEBGL_lose_context') as IWebGlLoseContextExtension | null)
                        : null;
                loseContext?.loseContext();
            } catch {
                // Best-effort context release on detached probe canvas.
            }
        }
    } catch {
        return softwareFallback;
    } finally {
        if (canvas) {
            canvas.width = 0;
            canvas.height = 0;
        }
    }
}

interface IPerformanceProfileNavigator extends Navigator {
    deviceMemory?: number;
}

export type TBrowserEngine = 'webkit' | 'firefox' | 'chromium' | 'unknown';

export interface IBrowserMemoryEnvironment {
    deviceMemory?: number;
    hardwareConcurrency?: number;
    userAgent?: string;
    mobile?: boolean;
    maxTouchPoints?: number;
}

export interface IPerformanceProfileEnvironment {
    deviceMemory?: number;
    hardwareConcurrency?: number;
    totalMemoryBytes?: number;
    gpuStatus?: IHostGpuStatusSnapshot;
    softwareGpu?: boolean;
    tier?: THostResourceTier;
    performanceMode?: TPerformanceMode;
    mobile?: boolean;
    maxTouchPoints?: number;
    userAgent?: string;
}

export function detectBrowserEngine(userAgent: string | undefined): TBrowserEngine {
    if (!userAgent) {
        return 'unknown';
    }
    // Every iOS browser runs WebKit under the hood.
    if (/iPhone|iPad|iPod/u.test(userAgent)) {
        return 'webkit';
    }
    if (/\bFirefox\//u.test(userAgent) || (/\bGecko\/\d/u.test(userAgent) && !/like Gecko/u.test(userAgent))) {
        return 'firefox';
    }
    if (/\b(?:Chrome|Chromium|Edg|OPR)\//u.test(userAgent)) {
        return 'chromium';
    }
    if (/\bAppleWebKit\//u.test(userAgent)) {
        return 'webkit';
    }
    return 'unknown';
}

export function isMobileBrowserUserAgent(userAgent: string | undefined, maxTouchPoints = 0): boolean {
    if (!userAgent) {
        return false;
    }
    // iPadOS Safari reports a Macintosh user agent; touch input tells it apart.
    return /Android|iPhone|iPad|iPod|Mobi/u.test(userAgent) || (/Macintosh/u.test(userAgent) && maxTouchPoints > 1);
}

let cachedNavigatorMemoryEnv:
    | {
          readonly userAgent: string | undefined;
          readonly hasMaxTouchPoints: boolean;
          readonly maxTouchPoints: number;
          readonly deviceMemory: number | undefined;
          readonly hardwareConcurrency: number | undefined;
          readonly environment: IBrowserMemoryEnvironment;
      }
    | undefined;

export function readNavigatorBrowserMemoryEnvironment(): IBrowserMemoryEnvironment {
    if (typeof navigator === 'undefined') {
        return {};
    }
    const runtimeNavigator = navigator as IPerformanceProfileNavigator;
    const userAgent = typeof runtimeNavigator.userAgent === 'string' ? runtimeNavigator.userAgent : undefined;
    const hasMaxTouchPoints = typeof runtimeNavigator.maxTouchPoints === 'number';
    const maxTouchPoints = hasMaxTouchPoints ? runtimeNavigator.maxTouchPoints! : 0;
    const deviceMemory = typeof runtimeNavigator.deviceMemory === 'number' ? runtimeNavigator.deviceMemory : undefined;
    const hardwareConcurrency = typeof runtimeNavigator.hardwareConcurrency === 'number' ? runtimeNavigator.hardwareConcurrency : undefined;
    if (
        cachedNavigatorMemoryEnv !== undefined &&
        cachedNavigatorMemoryEnv.userAgent === userAgent &&
        cachedNavigatorMemoryEnv.hasMaxTouchPoints === hasMaxTouchPoints &&
        cachedNavigatorMemoryEnv.maxTouchPoints === maxTouchPoints &&
        cachedNavigatorMemoryEnv.deviceMemory === deviceMemory &&
        cachedNavigatorMemoryEnv.hardwareConcurrency === hardwareConcurrency
    ) {
        return cachedNavigatorMemoryEnv.environment;
    }
    const mobile = isMobileBrowserUserAgent(userAgent, maxTouchPoints);
    const environment: IBrowserMemoryEnvironment = {
        ...(hasMaxTouchPoints || mobile ? { mobile } : {}),
        ...(hasMaxTouchPoints ? { maxTouchPoints } : {}),
        ...(userAgent === undefined ? {} : { userAgent }),
        ...(deviceMemory === undefined ? {} : { deviceMemory }),
        ...(hardwareConcurrency === undefined ? {} : { hardwareConcurrency }),
    };
    cachedNavigatorMemoryEnv = {
        userAgent,
        hasMaxTouchPoints,
        maxTouchPoints,
        deviceMemory,
        hardwareConcurrency,
        environment,
    };
    return environment;
}

/**
 * Estimates usable browser memory in GiB when `navigator.deviceMemory` is omitted
 * (Safari/Firefox). Explicitly reported `deviceMemory` always wins; mobile and
 * low-CPU devices stay at 4 GiB; desktop Firefox scales with CPU count up to
 * Chromium's 8 GiB bucket, while desktop WebKit caps at 6 GiB to respect
 * WebKit's tighter per-tab WASM/shared-memory ceiling without throttling 16+ GiB
 * Macs down to 4 GiB mode.
 */
export function resolveBrowserEstimatedMemoryGiB(environment: IBrowserMemoryEnvironment = readNavigatorBrowserMemoryEnvironment()): number {
    const deviceMemory = normalizePositiveNumber(environment.deviceMemory);
    if (deviceMemory !== null) {
        return deviceMemory;
    }
    const mobile = environment.mobile ?? isMobileBrowserUserAgent(environment.userAgent, environment.maxTouchPoints);
    const hardwareConcurrency = normalizePositiveNumber(environment.hardwareConcurrency);
    if (mobile || (hardwareConcurrency !== null && hardwareConcurrency <= HOST_TIER_LOW_CPU_MAX)) {
        return 4;
    }
    const engine = detectBrowserEngine(environment.userAgent);
    if (engine === 'firefox') {
        return hardwareConcurrency !== null && hardwareConcurrency >= HOST_TIER_HIGH_CPU_MIN ? 8 : 6;
    }
    if (engine === 'webkit') {
        return 6;
    }
    return 4;
}

export interface IPerformanceProfile {
    performanceMode: TPerformanceMode;
    tier: THostResourceTier;
    /** Constrained physical-memory band derived solely from positive OS-visible total RAM (`'standard'` on web/unknown/>4 GiB). */
    physicalMemoryClass?: THostPhysicalMemoryClass;
    /** Positively reported `navigator.deviceMemory` (GiB) on browser runtimes; null when absent or on desktop. */
    reportedDeviceMemoryGiB?: number | null;
    /** A phone or tablet browser, whose tab the OS kills well below desktop memory limits. */
    mobile: boolean;
    lowMemory: boolean;
    lowCpu: boolean;
    softwareGpu: boolean;
    pdfBufferPages: number;
    concurrentPdfRenders: number;
    maxCachedPdfPages: number;
    thumbnailBaseConcurrency: number;
    settledMaxCanvasPixels: number;
    settledMaxCanvasDimension: number;
    maxBufferCanvasPixels: number;
}

let cachedPerformanceProfile: IPerformanceProfile | null = null;
let cachedBrowserSoftwareGpu: boolean | null = null;

function detectBrowserSoftwareGpu(softwareFallback = false): boolean {
    if (cachedBrowserSoftwareGpu !== null) {
        return cachedBrowserSoftwareGpu;
    }
    if (typeof document === 'undefined' || typeof document.createElement !== 'function') {
        return softwareFallback;
    }
    cachedBrowserSoftwareGpu = probeBrowserSoftwareWebGl(document, softwareFallback);
    return cachedBrowserSoftwareGpu;
}

export function resetPerformanceProfileCacheForTests() {
    cachedPerformanceProfile = null;
    cachedBrowserSoftwareGpu = null;
}

function readNavigatorPerformanceEnvironment(): IPerformanceProfileEnvironment {
    // Only the desktop host reports hardware; the hosted build reads navigator.
    const resourceProfile = getRawElectronPlatformApi()?.host.getResourceProfile() ?? null;
    if (resourceProfile) {
        const { gpuStatus, performanceMode, safeMode } = resourceProfile;
        const softwareCanvas = usesSoftwareCanvasRendering(gpuStatus);
        // Window 1 can launch before Electron's first gpu-info-update. Its
        // startup snapshot then reports every canvas feature and WebGL off.
        // Only a live accelerated context contradicts that snapshot. Software
        // 2D with working WebGL is a legitimate configuration.
        const allDisabled =
            gpuStatus?.webgl === 'disabled_off' &&
            gpuStatus['2d_canvas'] === 'disabled_software' &&
            gpuStatus.gpu_compositing === 'disabled_software' &&
            gpuStatus.rasterization === 'disabled_software';
        const probe = performanceMode === 'auto' && !safeMode && (!softwareCanvas || allDisabled);
        return {
            hardwareConcurrency: resourceProfile.logicalCpus,
            totalMemoryBytes: resourceProfile.totalRamBytes,
            softwareGpu: probe ? detectBrowserSoftwareGpu(softwareCanvas) : softwareCanvas,
            tier: resourceProfile.tier,
            performanceMode,
        };
    }

    const performanceMode = readBrowserPerformanceModeSnapshot();
    // Node also defines navigator, so server rendering would read its own CPUs.
    if (typeof window === 'undefined' || typeof document === 'undefined' || typeof navigator === 'undefined') {
        return { performanceMode };
    }

    const runtimeNavigator = navigator as IPerformanceProfileNavigator;
    const userAgent = runtimeNavigator.userAgent;
    const environment: IPerformanceProfileEnvironment = {
        performanceMode,
        mobile: isMobileBrowserUserAgent(userAgent, runtimeNavigator.maxTouchPoints),
        ...(typeof userAgent === 'string' ? { userAgent } : {}),
    };
    if (typeof runtimeNavigator.deviceMemory === 'number') {
        environment.deviceMemory = runtimeNavigator.deviceMemory;
    }
    if (typeof runtimeNavigator.hardwareConcurrency === 'number') {
        environment.hardwareConcurrency = runtimeNavigator.hardwareConcurrency;
    }
    const memoryInfo = getRawElectronPlatformApi()?.system.getMemoryInfo() ?? null;
    if (typeof memoryInfo?.totalBytes === 'number') {
        environment.totalMemoryBytes = memoryInfo.totalBytes;
    }
    if (performanceMode === 'auto') {
        environment.softwareGpu = detectBrowserSoftwareGpu();
    }

    return environment;
}

function normalizePositiveNumber(value: number | undefined) {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : null;
}

// The `workstation` super-profile (high tier + >=32 GiB + >=12 CPU) is a
// renderer-only PDF-canvas refinement: it widens render/prefetch/proxy budgets
// on genuinely large desktops. It is intentionally NOT a `THostResourceTier`
// case — the canonical host classifier stops at low/medium/high — so it must
// never be treated as a missing tier branch elsewhere in the codebase.
function resolveWorkstationProfile(tier: THostResourceTier, hardwareConcurrency: number | null, totalMemoryGiB: number | null) {
    return tier === 'high' && totalMemoryGiB !== null && totalMemoryGiB >= 32 && hardwareConcurrency !== null && hardwareConcurrency >= 12;
}

function resolveCanonicalPerformanceProfile(
    tier: THostResourceTier,
    hardwareConcurrency: number | null,
    totalMemoryBytes: number | null,
    reportedDeviceMemoryGiB: number | null,
    performanceMode: TPerformanceMode,
    mobile: boolean,
): IPerformanceProfile {
    const totalMemoryGiB = totalMemoryBytes === null ? null : totalMemoryBytes / 1024 ** 3;
    const physicalMemoryClass = totalMemoryBytes === null ? 'standard' : resolveHostPhysicalMemoryClass(totalMemoryBytes);
    const workstationProfile = resolveWorkstationProfile(tier, hardwareConcurrency, totalMemoryGiB);
    const lowTier = tier === 'low';
    const canvasPixelCeiling = mobile ? MOBILE_MAX_CANVAS_PIXELS : Number.POSITIVE_INFINITY;
    // A phone is low tier for its memory caps alone. Without evidence of few
    // cores or little RAM it still prefetches like the default tier, since the
    // mobile raster budget bounds what the extra pages hold; one page of
    // lookahead (and a buffer pixel cap smaller than two high-DPR pages) left
    // the next page blank whenever the reader scrolled.
    const lowPrefetch =
        lowTier &&
        (!mobile ||
            (hardwareConcurrency !== null && hardwareConcurrency <= HOST_TIER_LOW_CPU_MAX) ||
            (reportedDeviceMemoryGiB !== null && reportedDeviceMemoryGiB < HOST_TIER_LOW_RAM_MAX_GIB));

    return {
        performanceMode,
        tier,
        physicalMemoryClass,
        reportedDeviceMemoryGiB,
        mobile,
        lowMemory: lowTier,
        lowCpu: lowTier,
        softwareGpu: false,
        pdfBufferPages: workstationProfile
            ? PDF_BUFFER_PAGES_WORKSTATION
            : lowPrefetch
              ? PDF_BUFFER_PAGES_LOW_MEMORY
              : PDF_BUFFER_PAGES_DEFAULT,
        concurrentPdfRenders: workstationProfile
            ? Math.min(
                  PDF_RENDER_CONCURRENCY_WORKSTATION_MAX,
                  Math.max(PDF_RENDER_CONCURRENCY_DEFAULT + 1, Math.floor((hardwareConcurrency ?? 0) / 4)),
              )
            : lowPrefetch
              ? PDF_RENDER_CONCURRENCY_LOW_CPU
              : PDF_RENDER_CONCURRENCY_DEFAULT,
        maxCachedPdfPages: workstationProfile
            ? PDF_PAGE_PROXY_CACHE_WORKSTATION
            : lowTier
              ? PDF_PAGE_PROXY_CACHE_LOW_MEMORY
              : PDF_PAGE_PROXY_CACHE_DEFAULT,
        thumbnailBaseConcurrency: workstationProfile
            ? PDF_THUMBNAIL_CONCURRENCY_WORKSTATION
            : lowTier
              ? PDF_THUMBNAIL_CONCURRENCY_LOW_PROFILE
              : PDF_THUMBNAIL_CONCURRENCY_DEFAULT,
        settledMaxCanvasPixels: Math.min(
            canvasPixelCeiling,
            workstationProfile
                ? PDF_SETTLED_MAX_CANVAS_PIXELS_WORKSTATION
                : tier === 'high'
                  ? PDF_SETTLED_MAX_CANVAS_PIXELS_HIGH_MEMORY
                  : lowTier
                    ? PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER
                    : PDF_SETTLED_MAX_CANVAS_PIXELS_DEFAULT,
        ),
        settledMaxCanvasDimension:
            lowTier || mobile ? PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED : PDF_SETTLED_MAX_CANVAS_DIMENSION_DEFAULT,
        maxBufferCanvasPixels: Math.min(
            canvasPixelCeiling,
            workstationProfile
                ? PDF_BUFFER_MAX_CANVAS_PIXELS_WORKSTATION
                : lowPrefetch
                  ? PDF_BUFFER_MAX_CANVAS_PIXELS_LOW_MEMORY
                  : PDF_BUFFER_MAX_CANVAS_PIXELS_DEFAULT,
        ),
    };
}

function applySoftwareCanvasConstraint(
    profile: IPerformanceProfile,
    gpuStatus: IHostGpuStatusSnapshot | undefined,
    softwareGpu: boolean | undefined,
): IPerformanceProfile {
    const verifiedSoftwareGpu = softwareGpu === true || usesSoftwareCanvasRendering(gpuStatus);
    if (!verifiedSoftwareGpu) {
        return profile;
    }
    return {
        ...profile,
        softwareGpu: true,
        lowCpu: true,
        pdfBufferPages: Math.min(profile.pdfBufferPages, PDF_BUFFER_PAGES_LOW_MEMORY),
        concurrentPdfRenders: PDF_RENDER_CONCURRENCY_LOW_CPU,
        maxCachedPdfPages: Math.min(profile.maxCachedPdfPages, PDF_PAGE_PROXY_CACHE_LOW_MEMORY),
        thumbnailBaseConcurrency: PDF_THUMBNAIL_CONCURRENCY_LOW_PROFILE,
        // Software rasterization pays for every pixel on the CPU regardless of
        // installed RAM, so tighten settled, edge, and buffer caps together.
        settledMaxCanvasPixels: Math.min(profile.settledMaxCanvasPixels, PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER),
        settledMaxCanvasDimension: Math.min(profile.settledMaxCanvasDimension, PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED),
        maxBufferCanvasPixels: Math.min(profile.maxBufferCanvasPixels, PDF_BUFFER_MAX_CANVAS_PIXELS_LOW_MEMORY),
    };
}

/**
 * The tier `auto` detects. Host RAM goes through the shared host classifier.
 * Safari and Firefox intentionally omit `navigator.deviceMemory` and Chrome
 * caps it at 8, so a browser is low only on evidence of a small or mobile
 * device. Firefox desktop scales to `high` on high-core workstations; WebKit
 * desktop stays at `medium` to respect its tighter per-tab canvas/WASM ceiling
 * without throttling 16+ GiB Macs down to `low`.
 */
function resolveDetectedTier(
    environment: IPerformanceProfileEnvironment,
    hardwareConcurrency: number | null,
    totalMemoryBytes: number | null,
    mobile: boolean,
): THostResourceTier {
    if (totalMemoryBytes !== null) {
        return resolveDetectedHostResourceTier({
            logicalCpus: hardwareConcurrency ?? 0,
            totalRamBytes: totalMemoryBytes,
        });
    }
    const deviceMemory = normalizePositiveNumber(environment.deviceMemory);
    if (
        mobile ||
        (hardwareConcurrency !== null && hardwareConcurrency <= HOST_TIER_LOW_CPU_MAX) ||
        (deviceMemory !== null && deviceMemory < HOST_TIER_LOW_RAM_MAX_GIB)
    ) {
        return 'low';
    }
    const browserEngine = detectBrowserEngine(environment.userAgent);
    if (
        hardwareConcurrency !== null &&
        hardwareConcurrency >= HOST_TIER_HIGH_CPU_MIN &&
        (deviceMemory !== null || browserEngine === 'firefox')
    ) {
        return 'high';
    }
    return 'medium';
}

export function resolvePerformanceProfile(
    environment: IPerformanceProfileEnvironment = readNavigatorPerformanceEnvironment(),
): IPerformanceProfile {
    const hardwareConcurrency = normalizePositiveNumber(environment.hardwareConcurrency);
    const totalMemoryBytes = normalizePositiveNumber(environment.totalMemoryBytes);
    const reportedDeviceMemoryGiB = totalMemoryBytes === null ? normalizePositiveNumber(environment.deviceMemory) : null;
    const mobile =
        environment.mobile ??
        (environment.userAgent !== undefined ? isMobileBrowserUserAgent(environment.userAgent, environment.maxTouchPoints) : false);
    const performanceMode = environment.performanceMode ?? 'auto';
    const tier =
        environment.tier ??
        (performanceMode === 'auto' ? resolveDetectedTier(environment, hardwareConcurrency, totalMemoryBytes, mobile) : performanceMode);

    return applySoftwareCanvasConstraint(
        resolveCanonicalPerformanceProfile(tier, hardwareConcurrency, totalMemoryBytes, reportedDeviceMemoryGiB, performanceMode, mobile),
        environment.gpuStatus,
        environment.softwareGpu,
    );
}

export function getPerformanceProfile() {
    cachedPerformanceProfile ??= resolvePerformanceProfile();
    return cachedPerformanceProfile;
}
