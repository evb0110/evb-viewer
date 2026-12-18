import { runDesktopEngine } from '@electron/engine';

export interface IPdfPageCountOptions {
    signal?: AbortSignal;
}

export async function getPdfPageCount(pdfPath: string, options: IPdfPageCountOptions = {}) {
    const { report } = await runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'page-count' } }, [pdfPath], {
        signal: options.signal,
    });
    return report.pageCount;
}
