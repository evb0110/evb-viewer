import { type TObserveWasmIdentity } from '@app/platform/browser/wasmEngineIdentity';
import type { IPageGeometry, TPdfViewMode, TPrintOrientation } from '@contracts/shared';
import type {
    IBrowserPageOpsWorkerResultMap,
    IBrowserPdfCombineCatalog,
    IBrowserPdfConformanceFacts,
} from '@contracts/browserPageOpsWorker';
import type {
    IClassifyPageImagesReport,
    IInspectPdfOptimizeReport,
    IOverlayTextInstructions,
    IRecompressImagesInstructions,
    IReplacePageImagesInstructions,
    ISplitPagesInstructions,
} from '@contracts/browserPageOpsWriters';
import { isBrowserPageOpsWasmFailure, tryRunBrowserPageOpsWithWasm } from '@app/platform/browser-api/tryRunBrowserPageOpsWithWasm';
import {
    runBrowserPageOpsWorkerRequest,
    type IRunBrowserPageOpsWorkerRequestOptions,
} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import { PdfPageOpsCapabilityError } from '@contracts/pageOpsErrors';
import type { IBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';

async function requireBrowserPageOpsWasmResult<T>(operation: string, run: () => Promise<unknown>): Promise<T> {
    const result = await run();
    if (!isBrowserPageOpsWasmFailure(result)) {
        return result as T;
    }
    throw new PdfPageOpsCapabilityError(result.error.code === 'too-large' ? 'too-large' : 'native-failure', result.error.message, {
        operation,
    });
}

export function parsePdfAnnotations(source: Blob, observeIdentity?: TObserveWasmIdentity) {
    return requireBrowserPageOpsWasmResult<{ data: Uint8Array }>('annotation parsing', () =>
        tryRunBrowserPageOpsWithWasm('parseAnnotations', { source }, undefined, observeIdentity),
    );
}

export function getPageGeometryFromPdfBytes(
    source: Uint8Array | Blob,
    pageNumber: number,
    observeIdentity?: TObserveWasmIdentity,
): Promise<IPageGeometry> {
    const blob = source instanceof Blob ? source : new Blob([source as BlobPart]);
    return requireBrowserPageOpsWasmResult('page geometry', () =>
        tryRunBrowserPageOpsWithWasm(
            'getPageGeometry',
            {
                source: blob,
                pageNumber,
            },
            undefined,
            observeIdentity,
        ),
    );
}

export function readPdfCatalog(source: Blob, observeIdentity?: TObserveWasmIdentity): Promise<IBrowserPdfCombineCatalog> {
    return requireBrowserPageOpsWasmResult('catalog inspection', () =>
        tryRunBrowserPageOpsWithWasm('readCatalog', { source }, undefined, observeIdentity),
    );
}

export function readPdfConformance(source: Blob, observeIdentity?: TObserveWasmIdentity): Promise<IBrowserPdfConformanceFacts> {
    return requireBrowserPageOpsWasmResult('conformance inspection', () =>
        tryRunBrowserPageOpsWithWasm('conformance', { source }, undefined, observeIdentity),
    );
}

export function layoutPdfForPrint(
    data: Uint8Array,
    options: {
        pageNumbers?: number[] | undefined;
        viewMode: TPdfViewMode;
        orientation: TPrintOrientation;
        signal?: AbortSignal;
    },
): Promise<TWriterResult<'printLayout'>> {
    return requireBrowserPageOpsWasmResult('print layout', () =>
        runBrowserPageOpsWorkerRequest(
            'printLayout',
            {
                data,
                pageNumbers: options.pageNumbers ?? [],
                viewMode: options.viewMode,
                orientation: options.orientation,
            },
            options.signal ? { signal: options.signal } : {},
        ),
    );
}

/**
 * Runs the appearance-only print pass over `source` by range and returns either
 * the original Blob (unchanged) or a composite `[source, suffix]` Blob without
 * copying the full document into memory.
 */
export async function preparePdfPrintAppearances(
    source: Blob,
    options: { signal?: AbortSignal } = {},
): Promise<{
    blob: Blob;
    pageCount: number;
    report: TWriterResult<'printAppearances'>['report'];
    changed: boolean;
}> {
    const result = await requireBrowserPageOpsWasmResult<TWriterResult<'printAppearances'>>('print appearances', () =>
        runBrowserPageOpsWorkerRequest(
            'printAppearances',
            { source },
            {
                requireWorker: true,
                ...(options.signal ? { signal: options.signal } : {}),
            },
        ),
    );
    const changed = result.data.byteLength > 0;
    const suffixPart: BlobPart =
        result.data.buffer instanceof ArrayBuffer ? (result.data as Uint8Array<ArrayBuffer>) : new Uint8Array(result.data);
    return {
        blob: changed ? new Blob([source, suffixPart], { type: 'application/pdf' }) : source,
        pageCount: result.pageCount,
        report: result.report,
        changed,
    };
}

type TWriterResult<
    K extends
        | 'printLayout'
        | 'printAppearances'
        | 'splitPages'
        | 'overlayText'
        | 'classifyPageImages'
        | 'inspectPdfOptimize'
        | 'sha256SourceFile',
> = Exclude<IBrowserPageOpsWorkerResultMap[K], { status: 'failed' }>;

type TPassOptions = Pick<IRunBrowserPageOpsWorkerRequestOptions, 'signal' | 'timeoutMs' | 'requireWorker'>;

/**
 * Desktop's `split-pages`: the source rewritten to the instructed page tree.
 * `report.accessibilityTagsRemoved` says the source's structure tree was dropped.
 */
export function splitPdfPages(
    data: Uint8Array,
    instructions: ISplitPagesInstructions,
    options: Pick<
        IRunBrowserPageOpsWorkerRequestOptions,
        'signal' | 'requireWorker' | 'onEngineIdentity' | 'transferInput' | 'admissionPriority'
    > = {},
): Promise<TWriterResult<'splitPages'>> {
    return requireBrowserPageOpsWasmResult('page split', () =>
        runBrowserPageOpsWorkerRequest(
            'splitPages',
            {
                data,
                instructions,
            },
            options,
        ),
    );
}

/**
 * Desktop's `overlay-text`: the source's text, annotations and navigation laid
 * over the staged output, returned as the whole output PDF.
 */
export function overlayPdfTextLayers(
    data: Uint8Array,
    sourceData: Uint8Array,
    instructions: IOverlayTextInstructions,
    options: Pick<
        IRunBrowserPageOpsWorkerRequestOptions,
        'signal' | 'requireWorker' | 'onEngineIdentity' | 'transferInput' | 'admissionPriority'
    > = {},
): Promise<TWriterResult<'overlayText'>> {
    return requireBrowserPageOpsWasmResult('text overlay', () =>
        runBrowserPageOpsWorkerRequest(
            'overlayText',
            {
                data,
                sourceData,
                instructions,
            },
            options,
        ),
    );
}

/** What an image pass appended: `length` bytes in its store file, or `data` when it named none. */
export type TAppendedPdfRevision<K extends 'recompressImages' | 'replacePageImages'> = Extract<
    IBrowserPageOpsWorkerResultMap[K],
    { status: 'written' }
>;

async function requireAppendedRevision<TResult extends { status: string }>(
    operation: string,
    run: Promise<TResult | IBrowserPageOpsWasmFailure | { status: 'storage-full' }>,
): Promise<Extract<TResult, { status: 'written' }>> {
    const result = await run;
    if (result.status === 'storage-full') {
        throw new DOMException("The browser's storage is full. Free space for this site and try again.", 'QuotaExceededError');
    }
    if (isBrowserPageOpsWasmFailure(result)) {
        throw new PdfPageOpsCapabilityError(result.error.code === 'too-large' ? 'too-large' : 'native-failure', result.error.message, {
            operation,
        });
    }
    return result as Extract<TResult, { status: 'written' }>;
}

/**
 * Desktop's `recompress-images` over `source`, read by range in a worker. The revision it appends, `length`
 * bytes and none when no image got smaller, is written from the start of the new store file `output`, or
 * returned as `data` when `output` is null. `report` is the CLI's, with its per-kind `summary`. A full store
 * throws `QuotaExceededError`.
 */
export function recompressPdfImages(
    source: Blob,
    instructions: IRecompressImagesInstructions,
    output: string | null,
    options: Omit<TPassOptions, 'requireWorker'> = {},
): Promise<TAppendedPdfRevision<'recompressImages'>> {
    return requireAppendedRevision(
        'image recompression',
        runBrowserPageOpsWorkerRequest('recompressImages', { source, instructions, output }, { ...options, requireWorker: true }),
    );
}

/**
 * Desktop's `classify-page-images`: source-only preflight reporting each
 * requested page's eligibility for whole-page image replacement (empty `pages`
 * classifies every page).
 */
export function classifyPdfPageImages(
    source: Uint8Array | Blob,
    pages: number[] = [],
    options: TPassOptions = {},
): Promise<IClassifyPageImagesReport> {
    const blob = source instanceof Blob ? source : toPdfBlob(source);
    return requireBrowserPageOpsWasmResult('page image classification', () =>
        runBrowserPageOpsWorkerRequest(
            'classifyPageImages',
            {
                source: blob,
                pages,
            },
            options,
        ),
    );
}

/** The document's page count, read from its page tree by range. */
export async function readPdfPageCount(source: Blob, options: Pick<TPassOptions, 'signal'> = {}): Promise<number> {
    const result = await requireBrowserPageOpsWasmResult<{ pageCount: number }>('page count', () =>
        runBrowserPageOpsWorkerRequest('readPageSizes', { source }, { ...options, requireWorker: true }),
    );
    return result.pageCount;
}

/**
 * Desktop's `inspect-pdf-optimize`: where the document's bytes are and what
 * its images and pages are like. The engine reads `source` by range in a
 * worker, so no copy of the whole document is made.
 */
export function inspectPdfOptimize(source: Blob, options: Omit<TPassOptions, 'requireWorker'> = {}): Promise<IInspectPdfOptimizeReport> {
    return requireBrowserPageOpsWasmResult('optimize inspection', () =>
        runBrowserPageOpsWorkerRequest('inspectPdfOptimize', { source }, { ...options, requireWorker: true }),
    );
}

/**
 * The plain SHA-256 of `source`, as desktop streams a file through
 * `sha256ScanCleanupFile`. The engine reads `source` by range in a worker in
 * bounded chunks, so no copy of the whole document is made.
 */
export function sha256PdfSourceFile(
    source: Blob,
    options: Omit<TPassOptions, 'requireWorker'> & Pick<IRunBrowserPageOpsWorkerRequestOptions, 'onEngineIdentity'> = {},
): Promise<TWriterResult<'sha256SourceFile'>> {
    return requireBrowserPageOpsWasmResult('source hashing', () =>
        runBrowserPageOpsWorkerRequest('sha256SourceFile', { source }, { ...options, requireWorker: true }),
    );
}

/**
 * Desktop's `replace-page-images` over `source`, read by range in a worker. Instructions name each replacement
 * PDF by its index in `replacementPdfs`. The revision it appends, none when no page was replaced, goes to
 * `output` as `recompressPdfImages`'s does.
 */
export function replacePdfPageImages(
    source: Blob,
    replacementPdfs: Blob[],
    instructions: IReplacePageImagesInstructions,
    output: string | null,
    options: Omit<TPassOptions, 'requireWorker'> = {},
): Promise<TAppendedPdfRevision<'replacePageImages'>> {
    return requireAppendedRevision(
        'page image replacement',
        runBrowserPageOpsWorkerRequest(
            'replacePageImages',
            { source, replacementPdfs, instructions, output },
            { ...options, requireWorker: true },
        ),
    );
}

function toPdfBlob(bytes: Uint8Array) {
    return new Blob([bytes.buffer instanceof ArrayBuffer ? (bytes as Uint8Array<ArrayBuffer>) : new Uint8Array(bytes)], {
        type: 'application/pdf',
    });
}

/**
 * Output PDFs appended in document order, then joined once by the page-ops
 * merge desktop uses. `createError` names the job a failed merge belongs to,
 * and is told the engine's error code when the engine refused the merge.
 */
export function createOrderedPdfMerge(options: {
    signal: AbortSignal;
    onEngineIdentity?: (sha256: string) => void;
    admissionPriority?: IRunBrowserPageOpsWorkerRequestOptions['admissionPriority'];
    createError: (reason: string, code?: string) => Error;
}) {
    let firstPage: Uint8Array | null = null;
    let sources: Blob[] | null = null;
    let count = 0;
    const take = () => {
        const taken = sources ?? (firstPage === null ? [] : [toPdfBlob(firstPage)]);
        firstPage = null;
        sources = null;
        count = 0;
        return taken;
    };
    const runMerge = async (mergeSources: Blob[], output: string | null) => {
        const result = await runBrowserPageOpsWorkerRequest(
            'pageStructure',
            {
                edit: { kind: 'merge' },
                sources: mergeSources,
                output,
            },
            {
                signal: options.signal,
                dedicated: true,
                requireWorker: true,
                ...(options.admissionPriority === undefined ? {} : { admissionPriority: options.admissionPriority }),
                ...(options.onEngineIdentity === undefined ? {} : { onEngineIdentity: options.onEngineIdentity }),
            },
        );
        if (result.status === 'storage-full') {
            throw new DOMException("The browser's storage is full. Free space for this site and try again.", 'QuotaExceededError');
        }
        if (result.status === 'failed') {
            throw options.createError(result.error.message, result.error.code);
        }
        if (output === null && !result.data) {
            throw options.createError('the merge returned no bytes');
        }
        return result.data;
    };
    /** The merged PDF's bytes: a single appended PDF as it is, null when none was appended. */
    const merge = async (): Promise<Uint8Array | null> => {
        if (count === 0) {
            return null;
        }
        if (sources === null) {
            const single = firstPage;
            take();
            return single;
        }
        return (await runMerge(take(), null))!;
    };
    return {
        append(pdf: Uint8Array) {
            if (count === 0) {
                firstPage = pdf;
            } else if (sources === null) {
                sources = [toPdfBlob(firstPage!), toPdfBlob(pdf)];
                firstPage = null;
            } else {
                sources.push(toPdfBlob(pdf));
            }
            count += 1;
            return count;
        },
        /** How many PDFs were appended since the last merge. */
        get count() {
            return count;
        },
        merge,
        /**
         * The merged PDF written from the start of the new store file `output`, so no copy of it is held in
         * memory, or returned as bytes when `output` is null (a store without files). Throws when nothing was
         * appended, and `QuotaExceededError` when the store is full.
         */
        async mergeInto(output: string | null): Promise<Uint8Array | undefined> {
            if (count === 0) {
                throw options.createError('no page was appended');
            }
            if (output === null) {
                return (await merge())!;
            }
            await runMerge(take(), output);
            return undefined;
        },
    };
}
