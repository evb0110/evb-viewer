import type {IPdfPathPrintOptions, IPdfPrintLayoutReport} from '@contracts/electronApiDocuments';
import {PDF_PRINT_LAYOUT_REPORT_SCHEMA} from '@contracts/documentsPlatformFeatureSchemas';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import * as v from 'valibot';

const PDF_PRINT_LAYOUT_TIMEOUT_MS = 10 * 60_000;
const PDF_PRINT_LAYOUT_MAX_STDOUT_BYTES = 64 * 1024;

const EMPTY_PRINT_LAYOUT_REPORT: IPdfPrintLayoutReport = {
    omittedAnnotationCount: 0,
    warnings: [],
};

function parsePrintLayoutReportStdout(stdout: string): IPdfPrintLayoutReport {
    const trimmed = stdout.trim();
    if (trimmed.length === 0) {
        return EMPTY_PRINT_LAYOUT_REPORT;
    }
    if (Buffer.byteLength(trimmed, 'utf8') > PDF_PRINT_LAYOUT_MAX_STDOUT_BYTES) {
        throw new Error('Native print layout report exceeded the response size limit');
    }
    let decoded: unknown;
    try {
        decoded = JSON.parse(trimmed);
    } catch {
        throw new Error('Native print layout returned malformed JSON report');
    }
    const parsed = v.safeParse(PDF_PRINT_LAYOUT_REPORT_SCHEMA, decoded, {abortEarly: true});
    if (!parsed.success) {
        throw new Error('Native print layout returned an invalid report');
    }
    return parsed.output;
}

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
}): Promise<IPdfPrintLayoutReport> {
    const binaryPath = resolveNativePageOpsPath();
    if (!binaryPath) {
        if (options.printOptions.viewMode === 'single' && options.printOptions.orientation === 'auto') {
            return EMPTY_PRINT_LAYOUT_REPORT;
        }
        throw new Error('Native print layout is unavailable');
    }
    const result = await runNativeToolCommand(
        binaryPath,
        [
            'print-layout',
            '--input',
            options.inputPath,
            '--output',
            options.outputPath,
            '--view-mode',
            options.printOptions.viewMode,
            '--orientation',
            options.printOptions.orientation,
        ],
        {
            timeoutMs: PDF_PRINT_LAYOUT_TIMEOUT_MS,
            commandLabel: 'evb-pdf-page-ops(print-layout)',
            ...(options.signal ? {signal: options.signal} : {}),
        },
    );
    return parsePrintLayoutReportStdout(result.stdout);
}
