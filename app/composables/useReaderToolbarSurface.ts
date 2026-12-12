import type { Ref } from 'vue';
import { canUseBrowserOcr } from '@app/utils/browserOcrSupport';
import {
    BROWSER_CAPABILITIES_COOKIE_KEY,
    parseBrowserCapabilitiesCookie,
    syncBrowserCapabilityCookie,
} from '@app/utils/browserRuntimePersistence';
import { safeDecodeURIComponent } from '@app/utils/browserSafe';
import { getScanCleanupCapability } from '@app/utils/getScanCleanupCapability';
import { createReaderToolbarSurface } from '@app/utils/readerCommandSurface';
import { resolveScanCleanupSupport } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';

export function useReaderToolbarSurface(isDesktopRuntime: Readonly<Ref<boolean>>) {
    // Seed both menus from the SSR cookie so hydration keeps the toolbar layout.
    const cookie = useCookie<string | null>(BROWSER_CAPABILITIES_COOKIE_KEY, {
        decode: safeDecodeURIComponent,
        default: () => null,
        watch: false,
    });
    const capabilities = useState('runtime:reader-capabilities', () => parseBrowserCapabilitiesCookie(cookie.value));
    onMounted(() => {
        capabilities.value = {
            ocr: canUseBrowserOcr(),
            scanCleanup: resolveScanCleanupSupport(getScanCleanupCapability()).preview,
        };
        if (!isDesktopRuntime.value) {
            syncBrowserCapabilityCookie(capabilities.value);
        }
    });
    return computed(() =>
        createReaderToolbarSurface({
            ocr: isDesktopRuntime.value || capabilities.value.ocr,
            scanCleanup: capabilities.value.scanCleanup,
        }),
    );
}
