import * as v from 'valibot';
import { PDF_PRINT_LAYOUT_REPORT_SCHEMA } from '@contracts/documentsPlatformFeatureSchemas';
import type { IPdfPathPrintOptions, IPdfPrintLayoutReport } from '@contracts/electronApiDocuments';
import { runDesktopEngine } from '@electron/engine';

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
    const { report } = await runDesktopEngine(
        {
            kind: 'pdf-operation',
            options: {
                operation: 'printLayoutFile',
                payload: `${options.printOptions.viewMode} ${options.printOptions.orientation}`,
            },
        },
        [options.inputPath],
        { outputPath: options.outputPath, signal: options.signal },
    );
    if (report.data === null || report.data === undefined) {
        return EMPTY_PRINT_LAYOUT_REPORT;
    }
    return v.parse(PDF_PRINT_LAYOUT_REPORT_SCHEMA, report.data);
}
