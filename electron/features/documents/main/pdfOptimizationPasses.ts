import {constants as fsConstants} from 'fs';
import {lstat, open, type FileHandle} from 'fs/promises';
import {resolve} from 'path';
import type {IInspectPdfOptimizeReport, IRecompressImagesInstructions} from '@contracts/browserPageOpsWriters';
import type {IDesktopPageOpsReplyMap, TDesktopPageOpsKind, TDesktopPageOpsRequest} from '@contracts/desktopPdfPageOps';
import {runDesktopPageOpsWasm, type IRunDesktopPageOpsWasmOptions} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {captureManagedScratchTerminationProofSink} from '@electron/utils/managedScratchTemp';
import {
    APPEND_EXTENT_MAX_TAILS,
    AppendExtentError,
    sameExtentWitness,
    toExtentWitness,
    type IAppendExtentManifest,
    type IExtentSegment,
    type IExtentWitness,
} from '@node-runtime/pdfAppendExtents';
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

function runPageOpsPass<K extends TDesktopPageOpsKind>(
    request: TDesktopPageOpsRequest<K>,
    cancellation: IPassCancellation,
    extra: Pick<IRunDesktopPageOpsWasmOptions, 'appendExtents'> = {},
) {
    // A worker whose exit is unproven keeps the Optimize scratch it may still touch until its proof settles.
    const scratchProofSink = captureManagedScratchTerminationProofSink();
    return runDesktopPageOpsWasm(requirePageOpsPath(), request, {
        commandLabel: `evb-pdf-page-ops(${request.kind})`,
        timeoutMs: PDF_OPTIMIZE_PASS_TIMEOUT_MS,
        maxResponseBytes: PASS_MAX_RESPONSE_BYTES,
        ...cancellation,
        ...(scratchProofSink ? {onTerminationProof: scratchProofSink} : {}),
        ...extra,
    });
}

/**
 * Optimize's append-extent pilot. The run owns the current input as a
 * witnessed chain: a base file and the sealed tails its image passes add when
 * the forced clone misses, which the final qpdf rewrite reads in place. It
 * also holds the Optimize input open from before preflight until the result
 * is accepted, so a replaced or rewritten input fails the run.
 */
export class OptimizeAppendChain {
    manifest: IAppendExtentManifest;

    private constructor(
        private readonly sourceHandle: FileHandle,
        private readonly source: IExtentSegment,
        readonly simulateCloneMiss: boolean,
    ) {
        this.manifest = {segments: [source]};
    }

    static async open(inputPath: string, simulateCloneMiss: boolean) {
        const path = resolve(inputPath);
        const witness = toExtentWitness(await lstat(path, {bigint: true}), path);
        const handle = await open(path, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0));
        const chain = new OptimizeAppendChain(handle, {path, witness}, simulateCloneMiss);
        try {
            await chain.assertSourceUnchanged();
        } catch (error) {
            await handle.close();
            throw error;
        }
        return chain;
    }

    get inputPath() {
        return this.manifest.segments[0]!.path;
    }

    /** The Optimize input still matches its witness, by pathname and by the descriptor held since before preflight. */
    async assertSourceUnchanged() {
        const expected = this.source.witness;
        const current: IExtentWitness[] = [
            toExtentWitness(await this.sourceHandle.stat({bigint: true}), this.source.path),
            toExtentWitness(await lstat(this.source.path, {bigint: true}), this.source.path),
        ];
        if (current.some((witness) => !sameExtentWitness(witness, expected))) {
            throw new AppendExtentError(`The Optimize input changed on disk while Optimize was running: ${this.source.path}`);
        }
    }

    /** Runs one append pass on the chain and extends it with what the pass left: a sealed tail, a complete PDF, or nothing. */
    async runPass<K extends 'replacePageImages' | 'recompressImages'>(request: TDesktopPageOpsRequest<K>, cancellation: IPassCancellation) {
        await this.assertSourceUnchanged();
        const outcome: {sealed: IExtentSegment | null} = {sealed: null};
        const reply = await runPageOpsPass(request, cancellation, {
            appendExtents: {
                input: this.manifest,
                allowTail: this.manifest.segments.length <= APPEND_EXTENT_MAX_TAILS,
                ...(this.simulateCloneMiss ? {simulateCloneMiss: true} : {}),
                onSealed: (segment) => {
                    outcome.sealed = segment;
                },
            },
        });
        if (outcome.sealed !== null) {
            this.manifest = {segments: [...this.manifest.segments, outcome.sealed]};
        } else if (reply.written) {
            const path = resolve(request.outputPath);
            this.manifest = {segments: [{path, witness: toExtentWitness(await lstat(path, {bigint: true}), path)}]};
        }
        await this.assertSourceUnchanged();
        return reply;
    }

    close() {
        return this.sourceHandle.close();
    }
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
export async function replacePageImages(
    paths: IPassPaths,
    pages: IReplacementPage[],
    cancellation: IPassCancellation,
    chain?: OptimizeAppendChain,
) {
    if (pages.length === 0) {
        return [];
    }
    const request: TDesktopPageOpsRequest<'replacePageImages'> = {
        kind: 'replacePageImages',
        inputPath: paths.input,
        outputPath: paths.output,
        instructions: {pages, maxByteRatio: MAX_BYTE_RATIO},
    };
    const {report} = await (chain ? chain.runPass(request, cancellation) : runPageOpsPass(request, cancellation));
    return report.pages.filter((page) => page.outcome === 'replaced').map((page) => page.pageNumber);
}

/**
 * Rewrites the images pages draw as `instructions` ask when that saves
 * enough bytes, and removes thumbnails when asked. Writes `paths.output` only
 * when something changed; the report says what. Under the append-extent
 * pilot the pass extends `chain` instead.
 */
export async function recompressImages(
    paths: IPassPaths,
    instructions: IRecompressImagesInstructions,
    cancellation: IPassCancellation,
    chain?: OptimizeAppendChain,
): Promise<IRecompressImagesReport> {
    const request: TDesktopPageOpsRequest<'recompressImages'> = {
        kind: 'recompressImages',
        inputPath: paths.input,
        outputPath: paths.output,
        instructions,
    };
    const {report} = await (chain ? chain.runPass(request, cancellation) : runPageOpsPass(request, cancellation));
    return report;
}
