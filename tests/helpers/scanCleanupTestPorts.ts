import { writeFile } from 'node:fs/promises';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { IScanCleanupRunPageOpsOptions, TScanCleanupRunPageOps, TScanCleanupRunQpdf } from '@evb/scan-cleanup/core/types';

const MINIMAL_PDF = '%PDF-1.7\n%%EOF\n';

/** A PageOps test double over the request union, so `request.kind` narrows inside it. */
export type TPageOpsTestDouble = (
    wasmPath: string,
    request: TDesktopPageOpsRequest,
    options?: IScanCleanupRunPageOpsOptions,
) => Promise<unknown>;

/** Gives a PageOps test double the port's per-kind signature. */
export function pageOpsPort(double: TPageOpsTestDouble) {
    return double as TScanCleanupRunPageOps;
}

/** The visibility report of source pages that carry no text. */
function textFreeVisibilityReport(pages: readonly number[]) {
    return {
        format: 'evb-pdf-ocr-text-visibility' as const,
        schemaVersion: 5 as const,
        pages: pages.map((pageNumber) => ({
            pageNumber,
            evbOcrLayer: false,
            paintedText: false,
            hiddenText: false,
            uncertain: null,
            unsupported: null,
            evbOcrLines: null,
            imageCoverage: 0,
            bitonalImageCoverage: 0,
            rotation: 0,
        })),
    };
}

/**
 * PageOps over text-free, annotation-free sources: each written output gets a
 * minimal PDF and `report` with the decoder's defaults, an annotation index
 * gets an empty sidecar, and a visibility read finds no text.
 */
export function writingPageOps(report: Record<string, unknown> = {}) {
    return pageOpsPort(async (_wasmPath, request) => {
        if (request.kind === 'ocrTextVisibility') {
            return textFreeVisibilityReport(request.pages);
        }
        if (request.kind === 'annotationNameIndex') {
            await writeFile(
                request.outputPath,
                `${JSON.stringify({ format: 'evb-pdf-annotation-name-index', schemaVersion: 1, pageCount: 1, chunkBytes: 65536 })}\n`,
            );
            return { written: true };
        }
        if ('outputPath' in request) {
            await writeFile(request.outputPath, MINIMAL_PDF);
        }
        return { written: true, report: { textOmittedSourcePages: [], ...report } };
    });
}

/** A qpdf that writes a minimal PDF to each command's output and passes every check. */
export const writingQpdf: TScanCleanupRunQpdf = async (_qpdfBinary, command) => {
    if ('outputPath' in command) {
        await writeFile(command.outputPath, MINIMAL_PDF);
    }
    return { exitCode: 0, stdout: '', stderr: '' };
};
