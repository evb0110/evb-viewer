import { hasElectronAPI } from '@app/utils/platform';
import { buildUmamiPayload, parseUsageAnalyticsConfig, sendUsageEvent, type TUsageEventValue } from '@usageAnalytics';

/** Sends a custom event only when hosted web analytics is enabled in the browser build. */
export function trackWebEvent(name: string, properties: Record<string, TUsageEventValue | null>) {
    if (typeof window === 'undefined' || hasElectronAPI()) {
        return;
    }

    const pub = useRuntimeConfig().public;
    const config = parseUsageAnalyticsConfig({
        enabled: pub.analyticsEnabled,
        endpoint: pub.analyticsEndpoint,
        websiteId: pub.analyticsWebsiteId,
    });
    if (!config) {
        return;
    }

    const payload = buildUmamiPayload({
        websiteId: config.websiteId,
        hostname: window.location.hostname,
        path: window.location.pathname,
        language: navigator.language,
        screen: `${window.screen.width}x${window.screen.height}`,
        name,
        data: properties,
    });
    void sendUsageEvent(config.endpoint, payload);
}
