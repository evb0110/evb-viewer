import { buildUmamiPayload, parseUsageAnalyticsConfig, sendUsageEvent, type IUmamiEventInput } from '@usageAnalytics';

export function resolveLandingUsageConfig() {
    const pub = useRuntimeConfig().public;
    return parseUsageAnalyticsConfig({
        enabled: pub.analyticsEnabled,
        endpoint: pub.analyticsEndpoint,
        websiteId: pub.analyticsWebsiteId,
    });
}

export function sendLandingUsage(event: Pick<IUmamiEventInput, 'path' | 'referrer' | 'name' | 'data'>) {
    const config = resolveLandingUsageConfig();
    if (!config) {
        return;
    }
    const payload = buildUmamiPayload({
        websiteId: config.websiteId,
        hostname: window.location.hostname,
        language: navigator.language,
        screen: `${window.screen.width}x${window.screen.height}`,
        ...event,
    });
    void sendUsageEvent(config.endpoint, payload);
}
