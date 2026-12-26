import type { IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { SCAN_CLEANUP_STREAMING_BATCH_PAGES } from '@contracts/scan-cleanup/inputLimits';
import type { TScanCleanupLayoutClassification } from '@contracts/scan-cleanup/domain';

interface IScanCleanupLayoutEvidence {
    layoutByPage: ReadonlyMap<number, TScanCleanupLayoutClassification>;
    /** Whether detection has ended, so that no further verdict is on its way. */
    settled: boolean;
    totalPages: number;
}

/**
 * Reading order only decides which half of a cut page comes first, so it shows
 * once a page is, or may be, cut into two: by the layout settings, a manual
 * cutter, or detection. Pages without a verdict may be spreads when they
 * inherit Auto or were set back to Auto on their own. A large document keeps
 * only a bounded window of verdicts, so there they always count. In any other
 * document the missing verdicts are on their way, and a row shown meanwhile
 * would go away again and move the controls below it under the pointer.
 */
export function scanCleanupReadingOrderApplies(
    settings: Pick<IScanCleanupOptions, 'layoutMode' | 'pageOverrideDefaults' | 'pageOverrides'>,
    { layoutByPage, settled, totalPages }: IScanCleanupLayoutEvidence,
) {
    if (settings.layoutMode === 'force-two-page' || settings.pageOverrideDefaults?.layoutOverride === 'spread') {
        return true;
    }
    const overrides = Object.entries(settings.pageOverrides);
    if (overrides.some(([, override]) => override.layoutOverride === 'spread' || override.manualSplit !== null)) {
        return true;
    }
    if ([...layoutByPage.values()].includes('two-page-spread')) {
        return true;
    }
    if (settings.layoutMode !== 'auto' || layoutByPage.size === 0 || layoutByPage.size >= totalPages) {
        return false;
    }
    if (!settled && totalPages <= SCAN_CLEANUP_STREAMING_BATCH_PAGES) {
        return false;
    }
    return (
        (settings.pageOverrideDefaults?.layoutOverride ?? 'auto') === 'auto' ||
        overrides.some(([key, override]) => {
            const page = Number(key);
            return page >= 1 && page <= totalPages && !layoutByPage.has(page) && override.layoutOverride === 'auto';
        })
    );
}
