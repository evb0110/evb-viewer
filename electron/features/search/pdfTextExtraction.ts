import { open, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { range } from 'es-toolkit/math';
import type { TextPurpose } from '@contracts/engine.generated';
import { runDesktopEngine } from '@electron/engine';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createManagedScratchTempDir, removeManagedScratchTempDir } from '@electron/utils/managedScratchTemp';
import { nativeTextPage, readNativePageText } from '@pdf-core/nativeTextPage';
import type { IPageText } from '@pdf-core/pageText';

export interface IPdfPageRange {
    firstPage?: number;
    lastPage?: number;
}
export interface IPdfOcrProbeBatch {
    readonly firstPage: number;
    readonly lastPage: number;
}
export type TExtractPdfPageTextPurpose = Extract<TextPurpose, 'catalog' | 'visible-search'>;

// Native reader output stays in private scratch. The shared projection
// (`nativeTextPage`) produces renderer highlight offsets, RTL order and tagged-table vetoes.
export async function* readNativeTextPages(
    pdfPath: string,
    purpose: TextPurpose,
    requested: readonly number[],
    signal?: AbortSignal,
    increment?: Uint8Array,
    onProgress?: (pageNumber: number) => void,
) {
    signal?.throwIfAborted();
    const root = getAppTempDir();
    const scratch = await createManagedScratchTempDir('engine-', root);
    try {
        const inputs = [pdfPath];
        if (increment !== undefined) {
            const path = join(scratch, 'increment');
            await writeFile(path, increment, { mode: 0o600, signal });
            inputs.push(path);
        }
        const outputPath = join(scratch, 'pages');
        let next = 0;
        while (next < requested.length) {
            // Show the first matches without waiting for a full extraction window.
            const pages = requested.slice(next, next + (onProgress && next === 0 ? 8 : 256));
            const { report } = await runDesktopEngine({ kind: 'search', options: { op: 'text', purpose, pages } }, inputs, {
                signal,
                outputPath,
                onProgress,
                scratch,
            });
            if (report.op !== 'text') {
                throw new Error('Missing PDF page count');
            }
            const handle = await open(outputPath, 'r');
            try {
                for await (const line of handle.readLines({ signal })) {
                    signal?.throwIfAborted();
                    next++;
                    yield nativeTextPage(line);
                }
            } finally {
                await handle.close();
            }
            if ((requested[next] ?? Infinity) > report.value) {
                return;
            }
        }
    } finally {
        await removeManagedScratchTempDir(scratch, 'engine-', root);
    }
}

export async function* extractPages(
    pdfPath: string,
    pages: readonly number[],
    purpose: TExtractPdfPageTextPurpose,
    signal?: AbortSignal,
    maxPageBytes?: number,
    onProgress?: (pageNumber: number) => void,
): AsyncGenerator<IPageText> {
    for await (const page of readNativeTextPages(pdfPath, purpose, pages, signal, undefined, onProgress)) {
        const text = await readNativePageText(page, purpose, { maxPageBytes, signal });
        yield text;
        if (text.overBudget) {
            return;
        }
    }
}

/** Read the visible text directly for native output oracles. */
export async function extractPdfDocumentText(
    pdfPath: string,
    { firstPage = 1, lastPage }: IPdfPageRange = {},
    {
        purpose = 'visible-search',
        pageNumbers,
        maxPageBytes,
    }: { purpose?: TExtractPdfPageTextPurpose; pageNumbers?: readonly number[]; maxPageBytes?: number } = {},
) {
    const pages: IPageText[] = [];
    if (pageNumbers?.length) {
        const sorted = [...new Set(pageNumbers.filter((p) => Number.isInteger(p) && p > 0))].sort((a, b) => a - b);
        for await (const page of extractPages(pdfPath, sorted, purpose, undefined, maxPageBytes)) {
            pages.push(page);
        }
        return pages;
    }
    for (let start = Math.max(firstPage, 1); start <= (lastPage ?? Infinity); start += 256) {
        const numbers = range(start, Math.min(start + 256, (lastPage ?? Infinity) + 1));
        for await (const page of extractPages(pdfPath, numbers, purpose, undefined, maxPageBytes)) {
            pages.push(page);
        }
        if (pages.at(-1)?.overBudget || pages.at(-1)?.pageNumber !== numbers.at(-1)) {
            break;
        }
    }
    return pages;
}
