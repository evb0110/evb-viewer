import { getRuntimeTessdataDir } from '@electron/features/ocr/languageModels';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public';
import { getAppTempDir } from '@electron/utils/appTempDir';
import type { IOcrPipelinePaths } from '@electron/features/ocr/pipeline/types';

/** Installed models, page-ops Wasm path and scratch directory for one OCR job. */
export function resolveOcrPipelinePaths(): IOcrPipelinePaths {
    const pdfPageOpsBinary = resolveNativePageOpsPath() ?? undefined;
    return {
        tessdataPath: getRuntimeTessdataDir(),
        tempDir: getAppTempDir(),
        ...(pdfPageOpsBinary === undefined ? {} : { pdfPageOpsBinary }),
    };
}
