import type { TPdfViewerData } from '@contracts/pdfViewerData';
import { open, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { range } from 'es-toolkit/math';
import { assertNever } from '@contracts/assertNever';
import type { TextPurpose } from '@contracts/engine.generated';
import { runDesktopEngine } from '@electron/engine';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createManagedScratchTempDir, removeManagedScratchTempDir } from '@electron/utils/managedScratchTemp';
import { readPdfPageText, UnsupportedPdfPageTextError } from '@pdf-core/pdfPageText';
import type { IPageText } from '@electron/features/search/pageText';

export interface IPdfPageRange {
    firstPage?: number;
    lastPage?: number;
}
export interface IPdfOcrProbeBatch {
    readonly firstPage: number;
    readonly lastPage: number;
}
export type TExtractPdfPageTextPurpose = Extract<TextPurpose, 'catalog' | 'visible-search'>;

type TGeometry = Extract<TPdfViewerData, { kind: 'page' }>;

interface IRustPdfPageViewport {
    readonly width: number;
    readonly height: number;
    readonly transform: readonly [number, number, number, number, number, number];
}

function normalizeZero(value: number): number {
    return value === 0 ? 0 : value;
}

function computeLinearMatrix(quarterRotation: 0 | 90 | 180 | 270, totalScale: number): readonly [number, number, number, number] {
    switch (quarterRotation) {
        case 0:
            return [totalScale, 0, 0, -totalScale];
        case 90:
            return [0, totalScale, totalScale, 0];
        case 180:
            return [-totalScale, 0, 0, totalScale];
        case 270:
            return [0, -totalScale, -totalScale, 0];
        default:
            return assertNever(quarterRotation);
    }
}

function computeRustPdfPageViewport(
    view: readonly [number, number, number, number],
    rotation: 0 | 90 | 180 | 270,
    userUnit: number,
    scale: number,
): IRustPdfPageViewport {
    const [x0, y0, x1, y1] = view;
    const quarterRotation = rotation;
    const totalScale = scale * userUnit;
    const pageWidth = x1 - x0;
    const pageHeight = y1 - y0;
    const swapsAxes = quarterRotation === 90 || quarterRotation === 270;
    const width = normalizeZero((swapsAxes ? pageHeight : pageWidth) * totalScale);
    const height = normalizeZero((swapsAxes ? pageWidth : pageHeight) * totalScale);
    const [a, b, c, d] = computeLinearMatrix(quarterRotation, totalScale);
    const corner0X = a * x0 + c * y0;
    const corner0Y = b * x0 + d * y0;
    const corner1X = a * x1 + c * y1;
    const corner1Y = b * x1 + d * y1;
    const e = normalizeZero(-Math.min(corner0X, corner1X));
    const f = normalizeZero(-Math.min(corner0Y, corner1Y));
    return {
        width,
        height,
        transform: [normalizeZero(a), normalizeZero(b), normalizeZero(c), normalizeZero(d), e, f],
    };
}

// Native reader output stays in private scratch. Reuse the same projection
// that produces renderer highlight offsets, RTL order and tagged-table vetoes.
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
                    const [geometry, text, structure]: [
                        TGeometry,
                        { content?: Extract<TPdfViewerData, { kind: 'text' }>['content']; error?: string },
                        { tree?: unknown } | null,
                    ] = JSON.parse(line);
                    next++;
                    yield {
                        ...geometry,
                        getViewport: ({ scale }: { scale: number }) =>
                            computeRustPdfPageViewport(geometry.view, geometry.rotation, geometry.userUnit, scale),
                        async getTextContent() {
                            if (text.error) {
                                throw new Error(text.error);
                            }
                            if (!text.content) {
                                throw new UnsupportedPdfPageTextError(geometry.pageNumber);
                            }
                            return text.content;
                        },
                        async getStructTree() {
                            return structure?.tree ?? null;
                        },
                    };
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
        const result = await readPdfPageText(page, { purpose, maxOutputBytes: maxPageBytes, ...(signal ? { signal } : {}) });
        const { pageNumber } = page;
        if (result.status === 'available') {
            yield { pageNumber, text: result.text, ...(result.incompleteText ? { incompleteText: true } : {}) };
        } else if (result.reason === 'output-budget-exceeded') {
            yield { pageNumber, text: '', overBudget: true };
            return;
        } else if (result.reason === 'extraction-failed') {
            throw new Error(result.message);
        } else {
            yield { pageNumber, text: '', textUnavailable: true };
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
