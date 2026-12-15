import { useTimeoutFn } from '@vueuse/core';
import type { Ref } from 'vue';
import {
    BROWSER_INSTALL_HINT_COOKIE_KEY,
    BROWSER_INSTALL_HINT_STORAGE_KEY,
    expireBrowserCookie,
    readBrowserCookieValue,
} from '@app/utils/browserRuntimePersistence';
import { safeGetLocalStorageItem, safeSetLocalStorageItem } from '@app/utils/localStorage';
import { canOfferDesktopInstall } from '@app/utils/platform';
import { trackWebEvent } from '@app/utils/trackWebEvent';

const BROWSER_INSTALL_HINT_AUTO_DISMISS_MS = 60_000;

interface IUseBrowserInstallHintOptions {
    isBrowserRuntime: Ref<boolean>;
}

function readInitialInstallHintDismissed(): boolean {
    if (safeGetLocalStorageItem(BROWSER_INSTALL_HINT_STORAGE_KEY) === 'true') {
        expireBrowserCookie(BROWSER_INSTALL_HINT_COOKIE_KEY);
        return true;
    }
    // One-release migration from the retired SSR cookie into localStorage.
    const legacyCookie = readBrowserCookieValue(BROWSER_INSTALL_HINT_COOKIE_KEY);
    if (legacyCookie === '1' || legacyCookie === 'true') {
        safeSetLocalStorageItem(BROWSER_INSTALL_HINT_STORAGE_KEY, 'true');
        expireBrowserCookie(BROWSER_INSTALL_HINT_COOKIE_KEY);
        return true;
    }
    return false;
}

export const useBrowserInstallHint = (options: IUseBrowserInstallHintOptions) => {
    const runtimeConfig = useRuntimeConfig();
    const browserInstallHintDismissed = useState('browser-install-hint:dismissed', readInitialInstallHintDismissed);
    const didTrackInstallHintShown = useState('analytics:install-hint-shown', () => false);
    const browserInstallUrl = computed(() => {
        if (!options.isBrowserRuntime.value || !canOfferDesktopInstall()) {
            return undefined;
        }

        const url = typeof runtimeConfig.public.landingUrl === 'string' ? runtimeConfig.public.landingUrl.trim() : '';
        return url || undefined;
    });
    const showBrowserInstallHint = computed(
        () => options.isBrowserRuntime.value && Boolean(browserInstallUrl.value) && !browserInstallHintDismissed.value,
    );

    function getBrowserInstallHost() {
        if (!browserInstallUrl.value) {
            return null;
        }

        try {
            return new URL(browserInstallUrl.value).host;
        } catch {
            return null;
        }
    }

    function trackBrowserInstallHint(action: 'shown' | 'clicked' | 'dismissed' | 'auto_dismissed') {
        trackWebEvent('browser_install_hint_interacted', {
            action,
            destinationHost: getBrowserInstallHost(),
        });
    }

    function handleBrowserInstallHintClick() {
        trackBrowserInstallHint('clicked');
    }

    function dismissBrowserInstallHint(reason: 'manual' | 'auto' = 'manual') {
        if (browserInstallHintDismissed.value) {
            return;
        }

        trackBrowserInstallHint(reason === 'auto' ? 'auto_dismissed' : 'dismissed');

        if (typeof window === 'undefined' || !options.isBrowserRuntime.value) {
            return;
        }

        browserInstallHintDismissed.value = true;
        safeSetLocalStorageItem(BROWSER_INSTALL_HINT_STORAGE_KEY, 'true');
        expireBrowserCookie(BROWSER_INSTALL_HINT_COOKIE_KEY);
    }

    const { start: startBrowserInstallHintAutoDismiss } = useTimeoutFn(
        () => dismissBrowserInstallHint('auto'),
        BROWSER_INSTALL_HINT_AUTO_DISMISS_MS,
        { immediate: false },
    );

    const hasResolvedClientInstallHintState = ref(false);

    function recordInstallHintShownIfVisible() {
        if (!import.meta.client || !hasResolvedClientInstallHintState.value || !options.isBrowserRuntime.value) {
            return;
        }
        if (!showBrowserInstallHint.value || didTrackInstallHintShown.value) {
            return;
        }
        didTrackInstallHintShown.value = true;
        trackBrowserInstallHint('shown');
    }

    onMounted(() => {
        if (!browserInstallUrl.value) {
            return;
        }
        if (browserInstallHintDismissed.value) {
            hasResolvedClientInstallHintState.value = true;
            return;
        }

        hasResolvedClientInstallHintState.value = true;
        recordInstallHintShownIfVisible();
        startBrowserInstallHintAutoDismiss();
    });

    watch(showBrowserInstallHint, () => {
        recordInstallHintShownIfVisible();
    });

    return {
        browserInstallUrl,
        dismissBrowserInstallHint,
        handleBrowserInstallHintClick,
        showBrowserInstallHint,
    };
};
