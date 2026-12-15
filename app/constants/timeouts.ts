import { resolveHostTimeoutScale } from '@contracts/hostResourceProfile';
import { getRawElectronPlatformApi } from '@app/utils/electronPlatformBridge';

export const OCR_TIMEOUT_MS = 30 * 60 * 1000;

export const ANNOTATION_NOTE_SAVE_DEBOUNCE_MS = 220;

export const SELECTION_CACHE_TTL_MS = 3000;

export const PDF_PAGE_RENDER_TIMEOUT_MS = 15_000;

// A large drawing compiles and paints in one worker call, without any
// intermediate render continuations to refresh the canvas watchdog.
export const PDF_LARGE_CONTENT_RENDER_TIMEOUT_MS = 60_000;

export const PDF_PAGE_TEXT_LAYER_TIMEOUT_MS = 15_000;

function readRendererHostTotalRamBytes(totalRamBytes?: number | null): number {
    if (totalRamBytes !== undefined) {
        return totalRamBytes ?? 0;
    }
    return getRawElectronPlatformApi()?.host.getResourceProfile()?.totalRamBytes ?? 0;
}

export function resolvePdfPageRenderTimeoutMs(totalRamBytes?: number | null): number {
    return PDF_PAGE_RENDER_TIMEOUT_MS * resolveHostTimeoutScale(readRendererHostTotalRamBytes(totalRamBytes));
}

export function resolvePdfPageTextLayerTimeoutMs(totalRamBytes?: number | null): number {
    return PDF_PAGE_TEXT_LAYER_TIMEOUT_MS * resolveHostTimeoutScale(readRendererHostTotalRamBytes(totalRamBytes));
}

export const BOOKMARK_LOADING_INDICATOR_DELAY_MS = 150;

export const BOOKMARK_INITIAL_SELECTION_BUDGET_MS = 1_000;

export const FLING_BACKDROP_USER_WHEEL_WINDOW_MS = 200;

export const FLING_BACKDROP_HOLD_MS = 400;

export const BROWSER_WORKSPACE_RECOVERY_DEBOUNCE_MS = 750;

export const WORKSPACE_CRASH_CHECKPOINT_DEBOUNCE_MS = 500;

export const WORKSPACE_CRASH_CHECKPOINT_LOW_TIER_DEBOUNCE_MS = 1_500;

export const DOCUMENT_SOURCE_INACTIVE_LEASE_GRACE_MS = 1_500;

export const BROWSER_PRINT_CLEANUP_TIMEOUT_MS = 60_000;

export const BROWSER_PRINT_LOAD_TIMEOUT_MS = 30_000;

export const BROWSER_PRINT_LOAD_SETTLE_DELAY_MS = 300;

export const SIDEBAR_SLIDE_END_FALLBACK_MARGIN_MS = 150;

export const SCAN_CLEANUP_DETAIL_REQUEST_DEBOUNCE_MS = 300;
