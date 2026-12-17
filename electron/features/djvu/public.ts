import { rm } from 'node:fs/promises';
import { join } from 'node:path';
import { getAppTempDir } from '@electron/utils/appTempDir';

export {
    DJVU_PAGE_SIZE_ARRAY_MAX_PAGES,
    DjvuPageSizeArrayLimitError,
    getDjvuPageSizeWindowsForViewing,
    getDjvuPageSizesForViewing,
    getDjvuPageSizeForViewing,
    renderDjvuPagePreview,
} from '@electron/features/djvu/main/pagePreview';
export { cancelConversion, convertDjvuPageToImage } from '@electron/features/djvu/main/ddjvuConversion';
export {
    handleDjvuCancel,
    handleDjvuConvertToPdf,
    handleDjvuPrintPath,
    shutdownDjvuConversions,
} from '@electron/features/djvu/main/pdfExport';
export {
    cleanupDjvuTempPdfPath,
    performDjvuViewingShutdownCleanup,
    getAdmittedDjvuViewingSource,
    handleDjvuOpenForViewing,
    isAllowedDjvuViewingPath,
    releaseDjvuViewingPath,
} from '@electron/features/djvu/main/viewing';
// Discard pre-engine conversion checkpoints on upgrade.
export function pruneStaleDjvuArtifactJobs() {
    return rm(join(getAppTempDir(), 'djvu-artifact-jobs'), { recursive: true, force: true });
}
export {
    getDjvuIndirectComponents,
    getDjvuOutlineBookmarks,
    getDjvuPageCount,
    getDjvuResolution,
} from '@electron/features/djvu/main/metadata';
export { shutdownDjvuEnginePool } from '@electron/features/djvu/main/djvuEnginePool';
export { allowDjvuWritePath } from '@electron/features/djvu/main/exportPaths';
