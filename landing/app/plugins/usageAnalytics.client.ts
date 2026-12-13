import { buildUmamiPayload, parseUsageAnalyticsConfig, sendUsageEvent } from '@usageAnalytics';

function resolveLandingUsageConfig() {
    const pub = useRuntimeConfig().public;
    return parseUsageAnalyticsConfig({
        enabled: pub.analyticsEnabled,
        endpoint: pub.analyticsEndpoint,
        websiteId: pub.analyticsWebsiteId,
    });
}

function sendLandingPageview(path: string, referrer?: string) {
    const config = resolveLandingUsageConfig();
    if (!config || typeof window === 'undefined') {
        return;
    }

    const payload = buildUmamiPayload({
        websiteId: config.websiteId,
        hostname: window.location.hostname,
        path,
        referrer,
        language: navigator.language,
        screen: `${window.screen.width}x${window.screen.height}`,
    });
    void sendUsageEvent(config.endpoint, payload);
}

export default defineNuxtPlugin(() => {
    const config = resolveLandingUsageConfig();
    if (!config || typeof window === 'undefined') {
        return;
    }

    const router = useRouter();
    let initialSent = false;

    const sendInitial = () => {
        if (initialSent) {
            return;
        }
        initialSent = true;
        sendLandingPageview(router.currentRoute.value.fullPath || window.location.pathname, document.referrer);
    };

    if (typeof onNuxtReady === 'function') {
        onNuxtReady(sendInitial);
    } else {
        sendInitial();
    }

    router.afterEach((to, from) => {
        if (!initialSent) {
            initialSent = true;
        } else if (to.path === from.path) {
            return;
        }
        sendLandingPageview(to.fullPath || to.path);
    });
});
