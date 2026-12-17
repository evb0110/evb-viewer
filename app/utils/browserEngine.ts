// Browser engine and memory facts read from the user agent. Workers load
// this module, so it must not reach the platform bridge or settings storage.

export interface IBrowserMemoryNavigator extends Navigator {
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
    const runtimeNavigator = navigator as IBrowserMemoryNavigator;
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
