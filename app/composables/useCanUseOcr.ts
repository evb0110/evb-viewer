import {useRuntimeEnvironment} from '@app/composables/useRuntimeEnvironment';
import {canUseBrowserOcr} from '@app/utils/browserOcrSupport';
import {safeDecodeURIComponent} from '@app/utils/browserSafe';
import {
    BROWSER_CAPABILITIES_COOKIE_KEY,
    parseBrowserCapabilitiesCookie,
    syncBrowserCapabilityCookie,
} from '@app/utils/browserRuntimePersistence';

/**
 * Whether the workspace offers OCR: always on desktop, and in the browser
 * when it can run the WebAssembly engine.
 *
 * SSR seeds this from the first-party capabilities cookie (defaulting
 * optimistically to `true` when absent) so the toolbar paints the settled OCR
 * button on the first byte with zero menubar jump. Do not remove the cookie or
 * flip the SSR default back to `false`.
 */
export const useCanUseOcr = () => {
    const {isDesktopRuntime} = useRuntimeEnvironment();
    const capabilitiesCookie =
        typeof useCookie === 'function'
            ? useCookie<string | null>(BROWSER_CAPABILITIES_COOKIE_KEY, {
                  decode: safeDecodeURIComponent,
                  default: () => null,
                  watch: false,
              })
            : ref<string | null>(null);
    const browserCanRunOcr =
        typeof useState === 'function'
            ? useState<boolean>('runtime:browser-can-use-ocr', () => parseBrowserCapabilitiesCookie(capabilitiesCookie.value).ocr)
            : ref(parseBrowserCapabilitiesCookie(capabilitiesCookie.value).ocr);
    if (getCurrentInstance()) {
        onMounted(() => {
            const supported = canUseBrowserOcr();
            browserCanRunOcr.value = supported;
            if (!isDesktopRuntime.value) {
                syncBrowserCapabilityCookie({ocr: supported});
            }
        });
    }
    return computed(() => isDesktopRuntime.value || browserCanRunOcr.value);
};
