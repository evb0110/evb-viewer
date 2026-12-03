import {rm, writeFile} from 'fs/promises';
import {join} from 'path';
import * as v from 'valibot';
import {CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA, REPLACE_PAGE_IMAGES_REPORT_SCHEMA} from '@contracts/browserPageOpsWriters';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {MAX_BYTE_RATIO, PDF_OPTIMIZE_PASS_TIMEOUT_MS, type IPdfImageRecompression} from '@pdf-core/pdfOptimization';

/**
 * The in-place passes of a raster optimization. Each rewrites what pages
 * draw, keeps every page dictionary, writes nothing when nothing got smaller,
 * and reports the pages it changed.
 */

const PASS_MAX_STDOUT_BYTES = 64 * 1024 * 1024;

const pageNumber = v.pipe(v.number(), v.integer(), v.minValue(1));
const RECOMPRESS_IMAGES_REPORT_SCHEMA = v.object({
    format: v.literal('evb-pdf-recompress-images'),
    pages: v.array(pageNumber),
});

export interface IReplacementPage {
    pageNumber: number;
    replacement: string;
    replacementPageNumber: number;
}

interface IPassCancellation {
    signal?: AbortSignal;
    cancelGroup?: string;
}

interface IPassPaths {
    input: string;
    output: string;
    scratchDir: string;
}

async function runPageOpsPass(
    command: 'replace-page-images' | 'recompress-images',
    paths: IPassPaths,
    instructions: Record<string, unknown>,
    cancellation: IPassCancellation,
): Promise<unknown> {
    const pageOpsPath = resolveNativePageOpsPath();
    if (!pageOpsPath) {
        throw new Error('Native PDF page tool is unavailable');
    }
    const instructionsPath = join(paths.scratchDir, `${command}.json`);
    await writeFile(
        instructionsPath,
        JSON.stringify({
            maxByteRatio: MAX_BYTE_RATIO,
            ...instructions,
        }),
        'utf8',
    );
    const result = await runNativeToolCommand(
        pageOpsPath,
        [command, '--input', paths.input, '--output', paths.output, '--instructions-file', instructionsPath],
        {
            commandLabel: `evb-pdf-page-ops(${command})`,
            timeoutMs: PDF_OPTIMIZE_PASS_TIMEOUT_MS,
            maxStdoutBytes: PASS_MAX_STDOUT_BYTES,
            rejectOnStdoutTruncation: true,
            ...cancellation,
        },
    );
    return JSON.parse(result.stdout);
}

/**
 * Source-only preflight for `replace-page-images`: returns the one-based page
 * numbers in `[firstPage, lastPage]` that pass the source-only eligibility
 * checks. The final check in `replacePageImages` remains authoritative.
 */
export async function classifyPageImages(
    input: string,
    scratchDir: string,
    firstPage: number,
    lastPage: number,
    cancellation: IPassCancellation,
): Promise<Set<number>> {
    const pageOpsPath = resolveNativePageOpsPath();
    if (!pageOpsPath) {
        throw new Error('Native PDF page tool is unavailable');
    }
    const pagesPath = join(scratchDir, `classify-pages-${firstPage}-${lastPage}.txt`);
    await writeFile(pagesPath, `${firstPage}-${lastPage}\n`, 'utf8');
    try {
        const result = await runNativeToolCommand(pageOpsPath, ['classify-page-images', '--input', input, '--pages-file', pagesPath], {
            commandLabel: 'evb-pdf-page-ops(classify-page-images)',
            timeoutMs: PDF_OPTIMIZE_PASS_TIMEOUT_MS,
            maxStdoutBytes: PASS_MAX_STDOUT_BYTES,
            rejectOnStdoutTruncation: true,
            ...cancellation,
        });
        const report = v.parse(CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA, JSON.parse(result.stdout));
        return new Set(report.pages.filter((page) => page.outcome === 'eligible').map((page) => page.pageNumber));
    } finally {
        await rm(pagesPath, {force: true}).catch(() => undefined);
    }
}

/**
 * Puts each re-encoded page into its source page when that saves enough
 * bytes. A page keeps its own content otherwise, and when it shows text or
 * vector content that its image would flatten.
 */
export async function replacePageImages(paths: IPassPaths, pages: IReplacementPage[], cancellation: IPassCancellation) {
    if (pages.length === 0) {
        return [];
    }
    const report = v.parse(REPLACE_PAGE_IMAGES_REPORT_SCHEMA, await runPageOpsPass('replace-page-images', paths, {pages}, cancellation));
    return report.pages.filter((page) => page.outcome === 'replaced').map((page) => page.pageNumber);
}

/**
 * Recompresses the JPEG images the pages draw when that saves enough bytes.
 * `skipPages` were already re-encoded whole.
 */
export async function recompressImages(
    paths: IPassPaths,
    skipPages: number[],
    images: IPdfImageRecompression,
    cancellation: IPassCancellation,
) {
    const report = v.parse(
        RECOMPRESS_IMAGES_REPORT_SCHEMA,
        await runPageOpsPass(
            'recompress-images',
            paths,
            {
                targetDpi: images.dpi,
                quality: images.quality,
                skipPages,
            },
            cancellation,
        ),
    );
    return report.pages;
}
