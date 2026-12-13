import { hasElectronAPI } from '@app/utils/platform';
import { buildUmamiPayload, parseUsageAnalyticsConfig, sendUsageEvent } from '@usageAnalytics';

function resolveClientUsageConfig() {
    if (hasElectronAPI()) {
        return null;
    }
    const pub = useRuntimeConfig().public;
    return parseUsageAnalyticsConfig({
        enabled: pub.analyticsEnabled,
        endpoint: pub.analyticsEndpoint,
        websiteId: pub.analyticsWebsiteId,
    });
}

function sendBrowserPageview(path: string, referrer?: string) {
    const config = resolveClientUsageConfig();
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

// First-party Umami sender for the hosted browser build and its Yandex mirror.
// The desktop app uses its own daily ping in Electron main; the Chrome extension
// excludes this plugin completely.
export default defineNuxtPlugin(() => {
    const config = resolveClientUsageConfig();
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
        sendBrowserPageview(router.currentRoute.value.fullPath || window.location.pathname, document.referrer);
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
        sendBrowserPageview(to.fullPath || to.path);
    });
});
