import {useRuntimeEnvironment} from '@app/composables/useRuntimeEnvironment';
import {getScanCleanupCapability} from '@app/utils/getScanCleanupCapability';
import {resolveScanCleanupSupport} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import {safeDecodeURIComponent} from '@app/utils/browserSafe';
import {
    BROWSER_CAPABILITIES_COOKIE_KEY,
    parseBrowserCapabilitiesCookie,
    syncBrowserCapabilityCookie,
} from '@app/utils/browserRuntimePersistence';

/**
 * Whether the workspace offers Scan Cleanup: wherever the platform can preview
 * it.
 *
 * SSR seeds this from the first-party capabilities cookie (defaulting
 * optimistically to `true` when absent) so the toolbar paints the settled Scan
 * Cleanup button on the first byte with zero menubar jump. Do not remove the
 * cookie or flip the SSR default back to `false`.
 */
export const useCanUseScanCleanup = () => {
    const {isDesktopRuntime} = useRuntimeEnvironment();
    const capabilitiesCookie =
        typeof useCookie === 'function'
            ? useCookie<string | null>(BROWSER_CAPABILITIES_COOKIE_KEY, {
                  decode: safeDecodeURIComponent,
                  default: () => null,
                  watch: false,
              })
            : ref<string | null>(null);
    const canPreview =
        typeof useState === 'function'
            ? useState<boolean>('runtime:can-use-scan-cleanup', () => parseBrowserCapabilitiesCookie(capabilitiesCookie.value).scanCleanup)
            : ref(parseBrowserCapabilitiesCookie(capabilitiesCookie.value).scanCleanup);
    if (getCurrentInstance()) {
        onMounted(() => {
            const supported = resolveScanCleanupSupport(getScanCleanupCapability()).preview;
            canPreview.value = supported;
            if (!isDesktopRuntime.value) {
                syncBrowserCapabilityCookie({scanCleanup: supported});
            }
        });
    }
    return computed(() => canPreview.value);
};
