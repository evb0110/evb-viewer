import { canUseBrowserOcr } from '@app/utils/browserOcrSupport';
import { getScanCleanupCapability } from '@app/utils/getScanCleanupCapability';
import { createReaderToolbarSurface } from '@app/utils/readerCommandSurface';
import { resolveScanCleanupSupport } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';

export function useReaderToolbarSurface() {
    return computed(() =>
        createReaderToolbarSurface({
            ocr: canUseBrowserOcr(),
            scanCleanup: resolveScanCleanupSupport(getScanCleanupCapability()).preview,
        }),
    );
}
