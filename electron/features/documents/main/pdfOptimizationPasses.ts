import type { IInspectPdfOptimizeReport } from '@contracts/browserPageOpsWriters';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public';
import { PDF_OPTIMIZE_PASS_TIMEOUT_MS } from '@pdf-core/pdfOptimization';

export function inspectPdfOptimize(inputPath: string): Promise<IInspectPdfOptimizeReport> {
    const path = resolveNativePageOpsPath();
    if (!path) {
        throw new Error('Native PDF page tool is unavailable');
    }
    return runDesktopPageOpsWasm(
        path,
        { kind: 'inspectPdfOptimize', inputPath },
        {
            commandLabel: 'evb-pdf-page-ops(inspectPdfOptimize)',
            timeoutMs: PDF_OPTIMIZE_PASS_TIMEOUT_MS,
            maxResponseBytes: 64 * 1024 * 1024,
        },
    );
}
