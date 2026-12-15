import type { Ref } from 'vue';
import { canUseBrowserOcr } from '@app/utils/browserOcrSupport';
import { getScanCleanupCapability } from '@app/utils/getScanCleanupCapability';
import { createReaderToolbarSurface } from '@app/utils/readerCommandSurface';
import { resolveScanCleanupSupport } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';

export function useReaderToolbarSurface(isDesktopRuntime: Readonly<Ref<boolean>>) {
    return computed(() =>
        createReaderToolbarSurface({
            ocr: isDesktopRuntime.value || canUseBrowserOcr(),
            scanCleanup: resolveScanCleanupSupport(getScanCleanupCapability()).preview,
        }),
    );
}
