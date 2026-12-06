import type {IInspectPdfOptimizeReport, IRecompressImagesInstructions} from '@contracts/browserPageOpsWriters';
import type {IDesktopPageOpsReplyMap, TDesktopPageOpsKind, TDesktopPageOpsRequest} from '@contracts/desktopPdfPageOps';
import {runDesktopPageOpsWasm} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {MAX_BYTE_RATIO, PDF_OPTIMIZE_PASS_TIMEOUT_MS} from '@pdf-core/pdfOptimization';

/**
 * The page-ops passes of an optimization. The in-place passes rewrite what
 * pages draw, keep every page dictionary, write nothing when nothing got
 * smaller, and report the pages they changed.
 */

const PASS_MAX_RESPONSE_BYTES = 64 * 1024 * 1024;

export type IRecompressImagesReport = IDesktopPageOpsReplyMap['recompressImages']['report'];
type TClassifyPageOutcome = IDesktopPageOpsReplyMap['classifyPageImages']['pages'][number]['outcome'];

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
}

function requirePageOpsPath() {
    const pageOpsPath = resolveNativePageOpsPath();
    if (!pageOpsPath) {
        throw new Error('Native PDF page tool is unavailable');
    }
    return pageOpsPath;
}

function runPageOpsPass<K extends TDesktopPageOpsKind>(request: TDesktopPageOpsRequest<K>, cancellation: IPassCancellation) {
    return runDesktopPageOpsWasm(requirePageOpsPath(), request, {
        commandLabel: `evb-pdf-page-ops(${request.kind})`,
        timeoutMs: PDF_OPTIMIZE_PASS_TIMEOUT_MS,
        maxResponseBytes: PASS_MAX_RESPONSE_BYTES,
        ...cancellation,
    });
}

/**
 * Source-only preflight for `replace-page-images`: what each page in
 * `[firstPage, lastPage]` is, keyed by its one-based number. The final check
 * in `replacePageImages` remains authoritative.
 */
export async function classifyPageImages(
    input: string,
    firstPage: number,
    lastPage: number,
    cancellation: IPassCancellation,
): Promise<Map<number, IClassifiedPage>> {
    const pages = Array.from({length: lastPage - firstPage + 1}, (_, offset) => firstPage + offset);
    const report = await runPageOpsPass({kind: 'classifyPageImages', inputPath: input, pages}, cancellation);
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
}

/** Where the bytes of `input` are and what its images and pages are like. */
export function inspectPdfOptimize(input: string, cancellation: IPassCancellation): Promise<IInspectPdfOptimizeReport> {
    return runPageOpsPass({kind: 'inspectPdfOptimize', inputPath: input}, cancellation);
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
    const {report} = await runPageOpsPass(
        {
            kind: 'replacePageImages',
            inputPath: paths.input,
            outputPath: paths.output,
            instructions: {pages, maxByteRatio: MAX_BYTE_RATIO},
        },
        cancellation,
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
    const {report} = await runPageOpsPass(
        {kind: 'recompressImages', inputPath: paths.input, outputPath: paths.output, instructions},
        cancellation,
    );
    return report;
}
