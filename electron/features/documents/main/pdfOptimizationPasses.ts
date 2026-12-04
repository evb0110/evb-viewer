import {rm, writeFile} from 'fs/promises';
import {join} from 'path';
import * as v from 'valibot';
import {
    CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA,
    INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA,
    RECOMPRESS_IMAGES_REPORT_SCHEMA,
    REPLACE_PAGE_IMAGES_REPORT_SCHEMA,
    type IClassifyPageImagesReport,
    type IInspectPdfOptimizeReport,
    type IRecompressImagesInstructions,
} from '@contracts/browserPageOpsWriters';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {MAX_BYTE_RATIO, PDF_OPTIMIZE_PASS_TIMEOUT_MS} from '@pdf-core/pdfOptimization';

/**
 * The page-ops passes of an optimization. The in-place passes rewrite what
 * pages draw, keep every page dictionary, write nothing when nothing got
 * smaller, and report the pages they changed.
 */

const PASS_MAX_STDOUT_BYTES = 64 * 1024 * 1024;

export type IRecompressImagesReport = v.InferOutput<typeof RECOMPRESS_IMAGES_REPORT_SCHEMA>;
type TClassifyPageOutcome = IClassifyPageImagesReport['pages'][number]['outcome'];

/** What `classify-page-images` found on one page. */
export interface IClassifiedPage {
    outcome: TClassifyPageOutcome;
    /** The lowest physical DPI the page's images are painted at; null when unknown. */
    sourceDpi: number | null;
    /** The page paints one image `recompress-images` rewrites in place, so it need not be rendered. */
    directRecompressEligible: boolean;
}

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

function requirePageOpsPath() {
    const pageOpsPath = resolveNativePageOpsPath();
    if (!pageOpsPath) {
        throw new Error('Native PDF page tool is unavailable');
    }
    return pageOpsPath;
}

function runPageOpsCommand(command: string, args: string[], cancellation: IPassCancellation) {
    return runNativeToolCommand(requirePageOpsPath(), [command, ...args], {
        commandLabel: `evb-pdf-page-ops(${command})`,
        timeoutMs: PDF_OPTIMIZE_PASS_TIMEOUT_MS,
        maxStdoutBytes: PASS_MAX_STDOUT_BYTES,
        rejectOnStdoutTruncation: true,
        ...cancellation,
    });
}

async function runPageOpsPass(
    command: 'replace-page-images' | 'recompress-images',
    paths: IPassPaths,
    instructions: Record<string, unknown>,
    cancellation: IPassCancellation,
): Promise<unknown> {
    const instructionsPath = join(paths.scratchDir, `${command}.json`);
    await writeFile(instructionsPath, JSON.stringify(instructions), 'utf8');
    try {
        const result = await runPageOpsCommand(
            command,
            ['--input', paths.input, '--output', paths.output, '--instructions-file', instructionsPath],
            cancellation,
        );
        return JSON.parse(result.stdout);
    } finally {
        await rm(instructionsPath, {force: true}).catch(() => undefined);
    }
}

/**
 * Source-only preflight for `replace-page-images`: what each page in
 * `[firstPage, lastPage]` is, keyed by its one-based number. The final check
 * in `replacePageImages` remains authoritative.
 */
export async function classifyPageImages(
    input: string,
    scratchDir: string,
    firstPage: number,
    lastPage: number,
    cancellation: IPassCancellation,
): Promise<Map<number, IClassifiedPage>> {
    const pagesPath = join(scratchDir, `classify-pages-${firstPage}-${lastPage}.txt`);
    await writeFile(pagesPath, `${firstPage}-${lastPage}\n`, 'utf8');
    try {
        const result = await runPageOpsCommand('classify-page-images', ['--input', input, '--pages-file', pagesPath], cancellation);
        const report = v.parse(CLASSIFY_PAGE_IMAGES_REPORT_SCHEMA, JSON.parse(result.stdout));
        return new Map(
            report.pages.map((page) => [
                page.pageNumber,
                {
                    outcome: page.outcome,
                    sourceDpi: page.sourceDpi ?? null,
                    directRecompressEligible: page.directRecompressEligible === true,
                },
            ]),
        );
    } finally {
        await rm(pagesPath, {force: true}).catch(() => undefined);
    }
}

/** Where the bytes of `input` are and what its images and pages are like. */
export async function inspectPdfOptimize(input: string, cancellation: IPassCancellation): Promise<IInspectPdfOptimizeReport> {
    const result = await runPageOpsCommand('inspect-pdf-optimize', ['--input', input], cancellation);
    return v.parse(INSPECT_PDF_OPTIMIZE_REPORT_SCHEMA, JSON.parse(result.stdout));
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
    const report = v.parse(
        REPLACE_PAGE_IMAGES_REPORT_SCHEMA,
        await runPageOpsPass('replace-page-images', paths, {pages, maxByteRatio: MAX_BYTE_RATIO}, cancellation),
    );
    return report.pages.filter((page) => page.outcome === 'replaced').map((page) => page.pageNumber);
}

/**
 * Rewrites the images pages draw as `instructions` ask when that saves
 * enough bytes, and removes thumbnails when asked. Writes `paths.output` only
 * when something changed; the report says what.
 */
export async function recompressImages(
    paths: IPassPaths,
    instructions: IRecompressImagesInstructions,
    cancellation: IPassCancellation,
): Promise<IRecompressImagesReport> {
    return v.parse(RECOMPRESS_IMAGES_REPORT_SCHEMA, await runPageOpsPass('recompress-images', paths, {...instructions}, cancellation));
}
