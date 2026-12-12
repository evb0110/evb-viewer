import type { IPdfPathPrintOptions, IPdfPrintLayoutReport } from '@contracts/electronApiDocuments';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';

const PDF_PRINT_LAYOUT_TIMEOUT_MS = 10 * 60_000;
const PDF_PRINT_LAYOUT_MAX_REPORT_BYTES = 64 * 1024;

const EMPTY_PRINT_LAYOUT_REPORT: IPdfPrintLayoutReport = {
    omittedAnnotationCount: 0,
    warnings: [],
};

/**
 * Prepares every page for printing with `pdf-page-ops print-layout`. Single
 * pages in Auto keep their geometry and gain only missing annotation
 * appearances; nothing is written when none are missing.
 */
export async function buildPrintablePdfPath(options: {
    inputPath: string;
    outputPath: string;
    printOptions: Pick<IPdfPathPrintOptions, 'viewMode' | 'orientation'>;
    signal?: AbortSignal;
    cancelGroup?: string;
}): Promise<IPdfPrintLayoutReport> {
    const binaryPath = resolveNativePageOpsPath();
    if (!binaryPath) {
        if (options.printOptions.viewMode === 'single' && options.printOptions.orientation === 'auto') {
            return EMPTY_PRINT_LAYOUT_REPORT;
        }
        throw new Error('Native print layout is unavailable');
    }
    const { report } = await runDesktopPageOpsWasm(
        binaryPath,
        {
            kind: 'printLayout',
            inputPath: options.inputPath,
            outputPath: options.outputPath,
            viewMode: options.printOptions.viewMode,
            orientation: options.printOptions.orientation,
        },
        {
            timeoutMs: PDF_PRINT_LAYOUT_TIMEOUT_MS,
            maxResponseBytes: PDF_PRINT_LAYOUT_MAX_REPORT_BYTES,
            commandLabel: 'evb-pdf-page-ops(print-layout)',
            ...(options.signal ? { signal: options.signal } : {}),
            ...(options.cancelGroup ? { cancelGroup: options.cancelGroup } : {}),
        },
    );
    return report;
}
