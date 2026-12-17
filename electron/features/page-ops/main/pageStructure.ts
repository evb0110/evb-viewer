import { copyFile } from 'node:fs/promises';
import { runDesktopEngine } from '@electron/engine';
import { type IPageStructureOptions, runPageStructureCommand } from '@electron/features/page-ops/main/pageStructureCommand';
import { assertNonEmptyPdfOutput } from '@electron/features/page-ops/main/pdfStructure';
import { formatPageMoveRanges, validatePageDeleteRanges } from '@electron/features/page-ops/domain/pageNumbers';
import { requirePageIndex, type IPageMoveRangeSegment, type IPageMoveRanges } from '@contracts/pageNumbers';

// Each edit reads `sourcePath` and writes a new PDF at `targetPath`; the
// caller decides what the target becomes (the next document revision, or an
// extracted file).

/** Every page of sorted inclusive ranges, in range order. */
function expandRanges(ranges: readonly IPageMoveRangeSegment[]) {
    return ranges.flatMap((range) => Array.from({ length: range.endPage - range.startPage + 1 }, (_, offset) => range.startPage + offset));
}

/** Every page of `first-last` or single-page tokens, in token order. */
function expandRunTokens(tokens: readonly string[]) {
    return expandRanges(
        tokens.map((token) => {
            const [first = Number.NaN, last = first] = token.split('-').map(Number);
            return { startPage: first, endPage: last };
        }),
    );
}

export function extractPages(sourcePath: string, targetPath: string, pages: number[], options: IPageStructureOptions = {}) {
    return runPageStructureCommand({ kind: 'extractPages', inputPath: sourcePath, outputPath: targetPath, pages }, options);
}

/** Extracts validated page ranges. */
export function extractPageRanges(
    sourcePath: string,
    targetPath: string,
    ranges: readonly IPageMoveRangeSegment[],
    options: IPageStructureOptions = {},
) {
    return runPageStructureCommand(
        { kind: 'extractPages', inputPath: sourcePath, outputPath: targetPath, pages: expandRanges(ranges) },
        options,
    );
}

/** Deletes sorted, disjoint page runs. */
export async function deletePageRanges(
    sourcePath: string,
    targetPath: string,
    ranges: readonly IPageMoveRangeSegment[],
    totalPages: number,
    options: IPageStructureOptions = {},
) {
    validatePageDeleteRanges(ranges, totalPages);
    const keptCount = ranges.reduce((count, range) => count - (range.endPage - range.startPage + 1), totalPages);
    if (keptCount === 0) {
        throw new Error('Cannot delete all pages from the document');
    }
    await runPageStructureCommand(
        { kind: 'deletePages', inputPath: sourcePath, outputPath: targetPath, pages: expandRanges(ranges) },
        options,
    );
    return { pageCount: keptCount };
}

export async function reorderPages(sourcePath: string, targetPath: string, newOrder: number[], options: IPageStructureOptions = {}) {
    await runPageStructureCommand({ kind: 'reorderPages', inputPath: sourcePath, outputPath: targetPath, pages: newOrder }, options);
    return { pageCount: newOrder.length };
}

/** Moves sorted page runs, one or several; the new order is every page in output order. */
export async function movePageRanges(sourcePath: string, targetPath: string, move: IPageMoveRanges, options: IPageStructureOptions = {}) {
    await runPageStructureCommand(
        {
            kind: 'reorderPages',
            inputPath: sourcePath,
            outputPath: targetPath,
            pages: expandRunTokens(formatPageMoveRanges(move).split(',')),
        },
        options,
    );
    return { pageCount: move.pageCount };
}

export type TRotationAngle = 90 | 180 | 270;

function createNativeModifiedAt() {
    const date = new Date();
    const pad = (value: number, length = 2) => String(value).padStart(length, '0');
    return `D:${pad(date.getUTCFullYear(), 4)}${pad(date.getUTCMonth() + 1)}${pad(date.getUTCDate())}${pad(date.getUTCHours())}${pad(date.getUTCMinutes())}${pad(date.getUTCSeconds())}Z`;
}

/** Writes `sourcePath` with the selected pages rotated by `angle` into `targetPath`. */
export async function rotatePages(
    sourcePath: string,
    targetPath: string,
    pages: number[],
    angle: TRotationAngle,
    options: IPageStructureOptions = {},
) {
    const { output } = await runDesktopEngine(
        {
            kind: 'pdf-operation',
            options: {
                operation: 'saveMutationsReported',
                afterPage: 0,
                payload: {
                    pageRotations: pages.map((page) => ({ pageIndex: requirePageIndex(page - 1), angle })),
                    modifiedAt: createNativeModifiedAt(),
                },
            },
        },
        [sourcePath],
        { outputPath: targetPath, signal: options.signal },
    );
    if (output === null && sourcePath !== targetPath) {
        await copyFile(sourcePath, targetPath);
    }
    await assertNonEmptyPdfOutput(targetPath, 'Rotating pages');
}
