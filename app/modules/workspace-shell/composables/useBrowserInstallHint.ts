import { useTimeoutFn } from '@vueuse/core';
import type { Ref } from 'vue';
import {
    BROWSER_INSTALL_HINT_COOKIE_KEY,
    BROWSER_INSTALL_HINT_STORAGE_KEY,
    BROWSER_SSR_COOKIE_MAX_AGE_SECONDS,
    readBrowserCookieValue,
    writeBrowserInstallHintCookie,
} from '@app/utils/browserRuntimePersistence';
import { safeDecodeURIComponent } from '@app/utils/browserSafe';
import { safeGetLocalStorageItem, safeSetLocalStorageItem } from '@app/utils/localStorage';
import { canOfferDesktopInstall } from '@app/utils/platform';
import { trackWebEvent } from '@app/utils/trackWebEvent';

const BROWSER_INSTALL_HINT_AUTO_DISMISS_MS = 60_000;

interface IUseBrowserInstallHintOptions {
    isBrowserRuntime: Ref<boolean>;
}

export const useBrowserInstallHint = (options: IUseBrowserInstallHintOptions) => {
    const runtimeConfig = useRuntimeConfig();
    // DO NOT REMOVE this SSR cookie: reading dismissal via `useCookie` lets the
    // backend omit or show the install-hint banner on the first HTML byte with
    // zero post-hydration vertical jump.
    const installHintCookie =
        typeof useCookie === 'function'
            ? useCookie<string | null>(BROWSER_INSTALL_HINT_COOKIE_KEY, {
                  decode: safeDecodeURIComponent,
                  encode: (value) => encodeURIComponent(value ?? ''),
                  default: () => null,
                  maxAge: BROWSER_SSR_COOKIE_MAX_AGE_SECONDS,
                  path: '/',
                  sameSite: 'lax',
                  secure: import.meta.client && window.location.protocol === 'https:',
                  watch: false,
              })
            : ref<string | null>(readBrowserCookieValue(BROWSER_INSTALL_HINT_COOKIE_KEY));
    const browserInstallHintDismissed = useState(
        'browser-install-hint:dismissed',
        () => installHintCookie.value === '1' || installHintCookie.value === 'true',
    );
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

    function persistBrowserInstallHintDismissed() {
        installHintCookie.value = '1';
        writeBrowserInstallHintCookie(true);
        safeSetLocalStorageItem(BROWSER_INSTALL_HINT_STORAGE_KEY, 'true');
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
        persistBrowserInstallHintDismissed();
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
            // Keep localStorage mirrored alongside the SSR cookie.
            safeSetLocalStorageItem(BROWSER_INSTALL_HINT_STORAGE_KEY, 'true');
            hasResolvedClientInstallHintState.value = true;
            return;
        }
        if (safeGetLocalStorageItem(BROWSER_INSTALL_HINT_STORAGE_KEY) === 'true') {
            // Backfill the SSR cookie for users who dismissed before cookie persistence.
            browserInstallHintDismissed.value = true;
            persistBrowserInstallHintDismissed();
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
