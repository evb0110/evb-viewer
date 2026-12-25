import { discardScanCleanupDetectionStateForAliases } from '@app/modules/scan-cleanup/runtime/scanCleanupDetectionSessionCache';
import { resetScanCleanupDocumentOverrides, saveScanCleanupDocumentPreferences } from '@app/utils/browserScanCleanupPreferences';
import {
    extractPendingScanCleanupDocumentDefaultsPatch,
    invalidateScanCleanupDocumentPersistence,
} from '@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore';

/**
 * Closing the source document discards the split session for a document:
 * in-memory detection restore state and persisted page overrides are dropped,
 * so re-entering starts a fresh detection pass. Document margins and global
 * preferences survive as editing defaults.
 */
export async function discardScanCleanupDocumentState(documentKey: string | null | undefined) {
    if (!documentKey) {
        return;
    }
    // Preserve any debounced document-wide defaults (margins, layout mode,
    // output mode, all-page defaults) before invalidating the pending patch so
    // closing a warm tab inside the debounce window keeps document defaults
    // while dropping stale per-page overrides.
    const pendingDocumentDefaults = extractPendingScanCleanupDocumentDefaultsPatch(null, documentKey);
    // Invalidate any debounced component-owned patch before resetting the
    // durable entry. Otherwise scope disposal can flush the old overrides
    // after the close and silently recreate the state that was just discarded.
    invalidateScanCleanupDocumentPersistence(null, documentKey);
    discardScanCleanupDetectionStateForAliases([documentKey]);
    if (Object.keys(pendingDocumentDefaults).length > 0) {
        await saveScanCleanupDocumentPreferences(documentKey, pendingDocumentDefaults);
    }
    await resetScanCleanupDocumentOverrides(documentKey);
}
