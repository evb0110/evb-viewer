import { stat } from 'node:fs/promises';
import { runDesktopEngine } from '@electron/engine';
export { getPdfPageCount } from '@electron/pdf/pdfPageCount';

/** A page edit must reopen without structural recovery. */
export async function verifyPdfStructureStrict(pdfPath: string, options: { signal?: AbortSignal } = {}) {
    const { report } = await runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'check' } }, [pdfPath], { signal: options.signal });
    if (!report.pageCount || report.warnings.length) {
        throw new Error(report.warnings.join('\n') || 'PDF has no pages');
    }
}

export async function assertNonEmptyPdfOutput(outputPath: string, operationLabel: string) {
    if (!(await stat(outputPath)).size) {
        throw new Error(`${operationLabel} produced an empty PDF`);
    }
}
