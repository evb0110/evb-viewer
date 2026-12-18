import { getRuntimeTessdataDir } from '@electron/features/ocr/languageModels';
import { getAppTempDir } from '@electron/utils/appTempDir';
import type { IOcrPipelinePaths } from '@electron/features/ocr/pipeline/types';

/** Installed models directory and scratch directory for one desktop OCR job. */
export function resolveOcrPipelinePaths(): IOcrPipelinePaths {
    return {
        tessdataPath: getRuntimeTessdataDir(),
        tempDir: getAppTempDir(),
    };
}
