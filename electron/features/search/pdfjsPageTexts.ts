// The legacy build evaluates `new DOMMatrix()` for canvas code that text
// extraction never runs, so the stub must load before PDF.js.
import '@electron/features/search/domPolyfill';
import {existsSync} from 'fs';
import {open, type FileHandle} from 'node:fs/promises';
import {join, sep} from 'path';
import {getDocument, PDFDataRangeTransport, VerbosityLevel} from 'pdfjs-dist/legacy/build/pdf.mjs';
// PDF.js in Node runs its worker code in the calling thread. Handing it the
// bundled module keeps it from importing a separate pdf.worker.mjs file.
import * as pdfjsWorker from 'pdfjs-dist/legacy/build/pdf.worker.mjs';
import type {DocumentInitParameters, PDFDocumentLoadingTask} from 'pdfjs-dist/types/src/display/api';
import type {TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';
import {abortErrorFromSignal} from '@electron/utils/abort';
import {probePdfjsPageTextAndBoxes} from '@ocr-core/paintedTextBoxes';
import {OCR_TEXT_PROBE_UNAVAILABLE} from '@ocr-core/selectOcrPagesByExistingText';
import {assembleSearchablePageTextItems} from '@pdf-core/pdfSearchCore';
import {mergePositionedPdfjsGlyphItems, type IPdfjsTextItem} from '@pdf-core/pdfjsTextItems';
import type {IPageText} from '@electron/features/search/pageText';

(globalThis as typeof globalThis & {pdfjsWorker?: unknown}).pdfjsWorker = pdfjsWorker;

const PDFJS_NODE_MAX_INTERMEDIATE_CANVAS_BYTES = 128 * 1024 * 1024;
const PDFJS_RANGE_CHUNK_SIZE = 1024 * 1024;

function getPdfjsAssetRootCandidates() {
    const candidates: string[] = [];
    const resourcesPath = (process as NodeJS.Process & {resourcesPath?: unknown}).resourcesPath;
    if (typeof resourcesPath === 'string' && resourcesPath.length > 0) {
        candidates.push(
            join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'pdf'),
            join(resourcesPath, 'app', 'nuxt-output', 'public', 'pdf'),
        );
    }
    candidates.push(join(process.cwd(), 'nuxt-output', 'public', 'pdf'), join(process.cwd(), 'public', 'pdf'));
    return candidates;
}

let pdfjsAssetRoot: string | null = null;

function resolvePdfjsAssetRoot() {
    pdfjsAssetRoot ??= getPdfjsAssetRootCandidates().find((candidate) => existsSync(join(candidate, 'standard_fonts'))) ?? null;
    if (pdfjsAssetRoot === null) {
        throw new Error(`PDF.js asset root is missing. Checked: ${getPdfjsAssetRootCandidates().join(', ')}`);
    }
    return pdfjsAssetRoot;
}

// PDF.js in Node reads these assets with fs.readFile(`${directory}${name}`),
// and fs does not open a `file://` string, so the value stays a filesystem
// path. PDF.js still requires the trailing '/', which Windows fs also accepts.
function resolvePdfjsAssetDirectory(directoryName: string) {
    const assetDir = join(resolvePdfjsAssetRoot(), directoryName);
    if (!existsSync(assetDir)) {
        throw new Error(`PDF.js asset directory is missing: ${assetDir}`);
    }
    return assetDir.endsWith(sep) ? `${assetDir.slice(0, -1)}/` : `${assetDir}/`;
}

/** Standard fonts and CMaps let PDF.js read text in non-embedded fonts. */
export function createPdfjsNodeDocumentOptions() {
    return {
        verbosity: VerbosityLevel.ERRORS,
        standardFontDataUrl: resolvePdfjsAssetDirectory('standard_fonts'),
        cMapUrl: resolvePdfjsAssetDirectory('cmaps'),
        cMapPacked: true,
        wasmUrl: resolvePdfjsAssetDirectory('wasm'),
        iccUrl: resolvePdfjsAssetDirectory('iccs'),
        useSystemFonts: false,
        useWorkerFetch: false,
        canvasMaxAreaInBytes: PDFJS_NODE_MAX_INTERMEDIATE_CANVAS_BYTES,
    } satisfies Partial<DocumentInitParameters>;
}

export interface IPdfPageRange {
    firstPage?: number;
    lastPage?: number;
}

function throwIfAborted(signal: AbortSignal | undefined) {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

/**
 * Reads the PDF text layer page by page, in reading order, the way the
 * viewer's text layer sees it. PDF.js reads the file in ranges and each page
 * is released before the next, so memory stays bounded on very large files.
 */
export async function extractPdfjsPageTexts(
    pdfPath: string,
    range: IPdfPageRange,
    onPage: (page: IPageText) => void,
    signal?: AbortSignal,
) {
    throwIfAborted(signal);
    const loadingTask: PDFDocumentLoadingTask = getDocument({
        url: pdfPath,
        disableAutoFetch: true,
        disableStream: true,
        rangeChunkSize: PDFJS_RANGE_CHUNK_SIZE,
        ...createPdfjsNodeDocumentOptions(),
    } satisfies DocumentInitParameters);
    try {
        const doc = await loadingTask.promise;
        const lastPage = Math.min(range.lastPage ?? doc.numPages, doc.numPages);
        for (let pageNumber = Math.max(1, range.firstPage ?? 1); pageNumber <= lastPage; pageNumber += 1) {
            throwIfAborted(signal);
            const page = await doc.getPage(pageNumber);
            try {
                const content = await page.getTextContent({
                    includeMarkedContent: true,
                    disableNormalization: true,
                });
                const items: IPdfjsTextItem[] = [];
                for (const item of content.items) {
                    if ('str' in item) {
                        items.push({
                            text: item.str,
                            dir: item.dir,
                            separatorAfter: item.hasEOL ? 'line' : 'none',
                            transform: item.transform,
                            width: item.width,
                            fontName: item.fontName,
                        });
                    }
                }
                onPage({
                    pageNumber,
                    text: assembleSearchablePageTextItems(mergePositionedPdfjsGlyphItems(items)).text,
                });
            } finally {
                page.cleanup();
            }
        }
    } finally {
        await loadingTask.destroy();
    }
}

/** Every page's text, collected in one array; for tests and bounded reads. */
export async function extractTextWithPdfjs(pdfPath: string, range: IPdfPageRange = {}) {
    const pages: IPageText[] = [];
    await extractPdfjsPageTexts(pdfPath, range, (page) => pages.push(page));
    return pages;
}

const APPENDED_PDF_INITIAL_RANGE_BYTES = 64 * 1024;

async function readAppendedPdfRange(
    handle: FileHandle,
    fileSize: number,
    increment: Uint8Array,
    begin: number,
    end: number,
): Promise<Uint8Array> {
    const clampedEnd = Math.min(end, fileSize + increment.byteLength);
    const length = Math.max(0, clampedEnd - begin);
    const out = new Uint8Array(length);
    let offset = 0;
    if (begin < fileSize) {
        const fileBytes = Math.min(fileSize, clampedEnd) - begin;
        let readSoFar = 0;
        while (readSoFar < fileBytes) {
            const {bytesRead} = await handle.read(out, readSoFar, fileBytes - readSoFar, begin + readSoFar);
            if (bytesRead <= 0) {
                break;
            }
            readSoFar += bytesRead;
        }
        offset = readSoFar;
    }
    if (clampedEnd > fileSize) {
        const incStart = Math.max(0, begin - fileSize);
        const incEnd = clampedEnd - fileSize;
        out.set(increment.subarray(incStart, incEnd), offset);
    }
    return out;
}

/**
 * Extracts normalized displayed-page text boxes for `pageNumbers` from a
 * zero-copy PDF view formed by appending `increment` to `pdfPath`.
 */
export async function extractPdfjsAppendedPageTextBoxes(input: {
    pdfPath: string;
    increment: Uint8Array;
    pageNumbers: readonly number[];
    signal?: AbortSignal;
}): Promise<Map<number, TPdfOcrNormalizedBox[]>> {
    const boxesByPage = new Map<number, TPdfOcrNormalizedBox[]>();
    if (input.pageNumbers.length === 0) {
        return boxesByPage;
    }
    let handle: FileHandle | null = null;
    let loadingTask: PDFDocumentLoadingTask | null = null;
    let rejectRangeReadFailure: ((error: unknown) => void) | null = null;
    const rangeReadFailure = new Promise<never>((_resolve, reject) => {
        rejectRangeReadFailure = reject;
    });
    // Prevent unhandled rejections if a range error arrives after teardown.
    void rangeReadFailure.catch(() => {});
    const onAbort = () => {
        if (input.signal) {
            rejectRangeReadFailure?.(abortErrorFromSignal(input.signal));
        }
        void loadingTask?.destroy().catch(() => undefined);
    };
    input.signal?.addEventListener('abort', onAbort, {once: true});
    const raceFailure = <T>(promise: Promise<T>): Promise<T> => Promise.race([promise, rangeReadFailure]);
    try {
        throwIfAborted(input.signal);
        handle = await open(input.pdfPath, 'r');
        const {size: fileSize} = await handle.stat();
        const totalLength = fileSize + input.increment.byteLength;
        if (totalLength <= APPENDED_PDF_INITIAL_RANGE_BYTES) {
            const combined = await readAppendedPdfRange(handle, fileSize, input.increment, 0, totalLength);
            loadingTask = getDocument({data: combined, ...createPdfjsNodeDocumentOptions()});
        } else {
            const initialData = await readAppendedPdfRange(handle, fileSize, input.increment, 0, APPENDED_PDF_INITIAL_RANGE_BYTES);
            const activeHandle = handle;
            const activeIncrement = input.increment;
            class AppendedPdfRangeTransport extends PDFDataRangeTransport {
                private aborted = false;
                private queue = Promise.resolve();

                public constructor() {
                    super(totalLength, initialData, false);
                }

                public override requestDataRange = (begin: number, end: number) => {
                    if (this.aborted || end <= begin) {
                        return;
                    }
                    this.queue = this.queue
                        .then(async () => {
                            if (this.aborted) {
                                return;
                            }
                            const chunk = await readAppendedPdfRange(activeHandle, fileSize, activeIncrement, begin, end);
                            if (!this.aborted) {
                                this.onDataRange(begin, chunk);
                            }
                        })
                        .catch((error: unknown) => {
                            this.aborted = true;
                            rejectRangeReadFailure?.(error);
                            void loadingTask?.destroy().catch(() => undefined);
                        });
                };

                public override abort() {
                    this.aborted = true;
                }
            }
            loadingTask = getDocument({
                range: new AppendedPdfRangeTransport(),
                ...createPdfjsNodeDocumentOptions(),
            });
        }
        const pdf = await raceFailure(loadingTask.promise);
        for (const pageNumber of new Set(input.pageNumbers)) {
            throwIfAborted(input.signal);
            const page = await raceFailure(pdf.getPage(pageNumber));
            try {
                const probe = await raceFailure(probePdfjsPageTextAndBoxes(page, OCR_TEXT_PROBE_UNAVAILABLE));
                if (probe.boxes !== undefined) {
                    boxesByPage.set(pageNumber, probe.boxes);
                }
            } finally {
                page.cleanup();
            }
        }
    } finally {
        input.signal?.removeEventListener('abort', onAbort);
        rejectRangeReadFailure = null;
        await loadingTask?.destroy().catch(() => undefined);
        await handle?.close().catch(() => undefined);
    }
    return boxesByPage;
}
