import {getUnprovenNativeTerminationDetail} from '@contracts/nativeErrors';
import {randomUUID} from 'node:crypto';
import {rm, stat, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {isPdfPageOpsWasmPath} from '@node-runtime/pdfPageOpsWasmRunner';
import {isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {hasNativeErrorCode, type TNativeErrorCode} from '@contracts/nativeErrors';
import {
    decodePdfOcrTextVisibilityReport,
    PDF_OCR_TEXT_VISIBILITY_REPORT_MAX_BYTES,
    type IPdfOcrPageTextVisibility,
} from '@contracts/pdfOcrTextVisibility';

const OCR_TEXT_VISIBILITY_TIMEOUT_MS = 2 * 60 * 1000;
// Bounded page windows keep every visibility response small (~40 KiB per window)
// while reusing one cached WASM visibility session across whole-book requests.
const OCR_TEXT_VISIBILITY_MAX_BATCH_PAGES = 256;
const OCR_TEXT_VISIBILITY_MAX_STDOUT_BYTES = 4 * 1024 * 1024;
// With the layers' text, a record carries the page's recognized text too.
const OCR_TEXT_VISIBILITY_WITH_TEXT_MAX_STDOUT_BYTES = PDF_OCR_TEXT_VISIBILITY_REPORT_MAX_BYTES;
// Failures to read the document itself, which every later request repeats:
// qpdf's whole-document structure limits and an unreadable PDF structure.
const DOCUMENT_FAILURE = /qpdf (?:structure|structural|object)|Failed to parse PDF structure/u;
const DOCUMENT_FAILURE_CODES: ReadonlySet<TNativeErrorCode> = new Set(['encrypted', 'needs-password', 'corrupt-xref']);

// A failure the bytes alone decide repeats for every later request: the
// 760 MB report's structure exceeded qpdf's memory estimate on each of five
// OCR batches after 35-47 s, and on each assistant page read after 34 s.
// Recent ones are remembered per file identity, which any write replaces.
// A qpdf run that timed out, was killed or failed to start also reports a
// document failure, and a later request can pass, so it is not remembered.
const PERSISTENT_DOCUMENT_FAILURE = /qpdf (?:structure|structural|object)\b.*\b(?:exceeds|overflow)\b/u;
const PERSISTENT_DOCUMENT_FAILURE_CODES: ReadonlySet<TNativeErrorCode> = new Set(['encrypted', 'needs-password']);
const UNREADABLE_DOCUMENTS_REMEMBERED = 8;
const unreadableDocuments = new Map<string, string>();
let nextVisibilitySessionId = 0;

function allocateVisibilitySessionId() {
    nextVisibilitySessionId = (nextVisibilitySessionId % 0x7fff_ffff) + 1;
    return nextVisibilitySessionId;
}

async function readDocumentIdentity(pdfPath: string) {
    const fileStat = await stat(pdfPath, {bigint: true}).catch(() => null);
    return fileStat ? `${pdfPath}\0${fileStat.dev}:${fileStat.ino}:${fileStat.size}:${fileStat.mtimeNs}:${fileStat.ctimeNs}` : null;
}

export type TOcrPdfTextVisibilityAnalysis =
    | {
          status: 'available';
          visibility: Map<number, IPdfOcrPageTextVisibility>;
      }
    | {
          status: 'degraded';
          reason: 'native-tool-unavailable' | 'native-tool-failed' | 'document-unreadable';
          message: string;
          visibility: Map<number, IPdfOcrPageTextVisibility>;
      };

export interface IPdfPageTextVisibilitySession {
    inspectPages(pageNumbers: readonly number[], signal?: AbortSignal): Promise<TOcrPdfTextVisibilityAnalysis>;
    close(): Promise<void>;
}

/**
 * Opens a visibility inspection session for multi-window reads of one PDF.
 * On the desktop WASM engine, each `inspectPages` call completes immediately
 * (holding no native-command or worker slot across Poppler calls) while keeping
 * the parsed source index cached inside WASM until `close()` frees it.
 */
export function openPdfPageTextVisibilitySession(input: {
    pdfPath: string;
    pdfPageOpsBinary?: string | undefined;
    tempDir: string;
    withEvbOcrText?: boolean;
    reuseSession?: boolean;
}): IPdfPageTextVisibilitySession {
    const canReuseSession =
        input.reuseSession !== false && input.pdfPageOpsBinary !== undefined && isPdfPageOpsWasmPath(input.pdfPageOpsBinary);
    const sessionId = canReuseSession ? allocateVisibilitySessionId() : undefined;
    let opened = false;
    let closed = false;
    const inFlightSessionInspections = new Set<Promise<unknown>>();

    return {
        async inspectPages(pageNumbers, signal) {
            const activeSessionId = sessionId !== undefined && !closed ? sessionId : undefined;
            if (activeSessionId !== undefined) {
                opened = true;
            }
            const request = inspectPdfPageTextVisibilityWithSession({
                pdfPath: input.pdfPath,
                pageNumbers,
                pdfPageOpsBinary: input.pdfPageOpsBinary,
                tempDir: input.tempDir,
                ...(signal === undefined ? {} : {signal}),
                ...(input.withEvbOcrText === undefined ? {} : {withEvbOcrText: input.withEvbOcrText}),
                ...(activeSessionId === undefined ? {} : {sessionId: activeSessionId}),
            });
            if (activeSessionId !== undefined) {
                inFlightSessionInspections.add(request);
                const removeRequest = () => {
                    inFlightSessionInspections.delete(request);
                };
                void request.then(removeRequest, removeRequest);
            }
            return request;
        },
        async close() {
            if (closed || !opened || sessionId === undefined || input.pdfPageOpsBinary === undefined) {
                closed = true;
                return;
            }
            closed = true;
            if (inFlightSessionInspections.size > 0) {
                await Promise.allSettled([...inFlightSessionInspections]);
            }
            await runNativeToolCommand(
                input.pdfPageOpsBinary,
                ['ocr-text-visibility', '--input', input.pdfPath, '--close-session', String(sessionId)],
                {
                    commandLabel: 'evb-pdf-page-ops(ocr-text-visibility:close)',
                    timeoutMs: 5_000,
                    maxStdoutBytes: 1024,
                },
            ).catch(() => undefined);
        },
    };
}

/**
 * Reads the existing text of the requested pages with the scan the OCR writer
 * replaces text through, in one pass over the document.
 */
export async function inspectPdfPageTextVisibility(input: {
    pdfPath: string;
    pageNumbers: readonly number[];
    pdfPageOpsBinary?: string | undefined;
    tempDir: string;
    signal?: AbortSignal;
    withEvbOcrText?: boolean;
}): Promise<TOcrPdfTextVisibilityAnalysis> {
    const uniquePages = [...new Set(input.pageNumbers)];
    if (
        input.pdfPageOpsBinary === undefined ||
        input.withEvbOcrText === true ||
        uniquePages.length <= OCR_TEXT_VISIBILITY_MAX_BATCH_PAGES
    ) {
        return inspectPdfPageTextVisibilityWithSession({
            ...input,
            pageNumbers: uniquePages,
        });
    }
    const session = openPdfPageTextVisibilitySession({
        pdfPath: input.pdfPath,
        pdfPageOpsBinary: input.pdfPageOpsBinary,
        tempDir: input.tempDir,
        ...(input.withEvbOcrText === undefined ? {} : {withEvbOcrText: input.withEvbOcrText}),
    });
    const visibility = new Map<number, IPdfOcrPageTextVisibility>();
    let firstDegraded: Extract<TOcrPdfTextVisibilityAnalysis, {status: 'degraded'}> | null = null;
    try {
        for (let offset = 0; offset < uniquePages.length; offset += OCR_TEXT_VISIBILITY_MAX_BATCH_PAGES) {
            const batchPages = uniquePages.slice(offset, offset + OCR_TEXT_VISIBILITY_MAX_BATCH_PAGES);
            const batch = await session.inspectPages(batchPages, input.signal);
            for (const [pageNumber, pageVisibility] of batch.visibility) {
                visibility.set(pageNumber, pageVisibility);
            }
            if (batch.status === 'degraded') {
                firstDegraded ??= batch;
                if (batch.reason === 'document-unreadable' || batch.reason === 'native-tool-unavailable') {
                    break;
                }
            }
        }
    } finally {
        await session.close();
    }
    if (firstDegraded !== null) {
        return {
            status: 'degraded',
            reason: firstDegraded.reason,
            message: firstDegraded.message,
            visibility,
        };
    }
    return {
        status: 'available',
        visibility,
    };
}

/**
 * Produces the incremental PDF append bytes that omit marked EVB OCR streams
 * from `pageNumbers` so repeat OCR runs can probe painted text boxes directly
 * without copying the source PDF. Returns `null` when unavailable or failed.
 */
export async function readEvbOcrStripIncrement(input: {
    pdfPath: string;
    pageNumbers: readonly number[];
    pdfPageOpsBinary?: string | undefined;
    tempDir: string;
    signal?: AbortSignal;
}): Promise<Uint8Array | null> {
    const uniquePages = [...new Set(input.pageNumbers)];
    if (input.pdfPageOpsBinary === undefined || uniquePages.length === 0) {
        return null;
    }
    const pagesPath = join(input.tempDir, `ocr-strip-evb-${randomUUID()}.txt`);
    let failure: unknown;
    try {
        await writeFile(pagesPath, `${uniquePages.join('\n')}\n`);
        const result = await runNativeToolCommand(
            input.pdfPageOpsBinary,
            ['ocr-text-visibility', '--input', input.pdfPath, '--pages-file', pagesPath, '--strip-evb-ocr-increment'],
            {
                commandLabel: 'evb-pdf-page-ops(ocr-strip-evb-increment)',
                timeoutMs: OCR_TEXT_VISIBILITY_TIMEOUT_MS,
                maxStdoutBytes: OCR_TEXT_VISIBILITY_WITH_TEXT_MAX_STDOUT_BYTES,
                rejectOnStdoutTruncation: true,
                ...(input.signal ? {signal: input.signal} : {}),
            },
        );
        const report = decodePdfOcrTextVisibilityReport(JSON.parse(result.stdout));
        if (report.stripIncrementBase64 === undefined) {
            return null;
        }
        return Uint8Array.from(Buffer.from(report.stripIncrementBase64, 'base64'));
    } catch (error) {
        failure = error;
        if (getUnprovenNativeTerminationDetail(error) !== undefined || isAbortError(error) || input.signal?.aborted) {
            throw error;
        }
        return null;
    } finally {
        if (getUnprovenNativeTerminationDetail(failure) === undefined) {
            await rm(pagesPath, {force: true}).catch(() => undefined);
        }
    }
}

async function inspectPdfPageTextVisibilityWithSession(input: {
    pdfPath: string;
    pageNumbers: readonly number[];
    pdfPageOpsBinary?: string | undefined;
    tempDir: string;
    signal?: AbortSignal;
    withEvbOcrText?: boolean;
    sessionId?: number;
}): Promise<TOcrPdfTextVisibilityAnalysis> {
    if (input.pdfPageOpsBinary === undefined) {
        return {
            status: 'degraded',
            reason: 'native-tool-unavailable',
            message: 'evb-pdf-page-ops is unavailable; existing OCR layers could not be inspected',
            visibility: new Map(),
        };
    }
    if (input.pageNumbers.length === 0) {
        return {
            status: 'available',
            visibility: new Map(),
        };
    }
    const identity = await readDocumentIdentity(input.pdfPath);
    const knownFailure = identity === null ? undefined : unreadableDocuments.get(identity);
    if (knownFailure !== undefined) {
        return {
            status: 'degraded',
            reason: 'document-unreadable',
            message: knownFailure,
            visibility: new Map(),
        };
    }
    const pagesPath = join(input.tempDir, `ocr-text-visibility-${randomUUID()}.txt`);
    let failure: unknown;
    try {
        await writeFile(pagesPath, `${[...new Set(input.pageNumbers)].join('\n')}\n`);
        const result = await runNativeToolCommand(
            input.pdfPageOpsBinary,
            [
                'ocr-text-visibility',
                '--input',
                input.pdfPath,
                '--pages-file',
                pagesPath,
                ...(input.sessionId === undefined ? [] : ['--session-id', String(input.sessionId)]),
                ...(input.withEvbOcrText === true ? ['--with-evb-ocr-text'] : []),
            ],
            {
                commandLabel: 'evb-pdf-page-ops(ocr-text-visibility)',
                timeoutMs: OCR_TEXT_VISIBILITY_TIMEOUT_MS,
                maxStdoutBytes:
                    input.withEvbOcrText === true ? OCR_TEXT_VISIBILITY_WITH_TEXT_MAX_STDOUT_BYTES : OCR_TEXT_VISIBILITY_MAX_STDOUT_BYTES,
                rejectOnStdoutTruncation: true,
                ...(input.signal ? {signal: input.signal} : {}),
            },
        );
        const report = decodePdfOcrTextVisibilityReport(JSON.parse(result.stdout));
        return {
            status: 'available',
            visibility: new Map(report.pages.map((page) => [page.pageNumber, page])),
        };
    } catch (error) {
        failure = error;
        if (getUnprovenNativeTerminationDetail(error) !== undefined || isAbortError(error) || input.signal?.aborted) {
            throw error;
        }
        const message = `Existing OCR layers could not be inspected: ${getErrorMessage(error)}`;
        const documentUnreadable =
            (hasNativeErrorCode(error) && DOCUMENT_FAILURE_CODES.has(error.code)) || DOCUMENT_FAILURE.test(getErrorMessage(error));
        const persistent =
            (hasNativeErrorCode(error) && PERSISTENT_DOCUMENT_FAILURE_CODES.has(error.code)) ||
            PERSISTENT_DOCUMENT_FAILURE.test(getErrorMessage(error));
        if (persistent && identity !== null) {
            unreadableDocuments.delete(identity);
            unreadableDocuments.set(identity, message);
            for (const oldest of unreadableDocuments.keys()) {
                if (unreadableDocuments.size <= UNREADABLE_DOCUMENTS_REMEMBERED) {
                    break;
                }
                unreadableDocuments.delete(oldest);
            }
        }
        return {
            status: 'degraded',
            reason: documentUnreadable ? 'document-unreadable' : 'native-tool-failed',
            message,
            visibility: new Map(),
        };
    } finally {
        if (getUnprovenNativeTerminationDetail(failure) === undefined) {
            await rm(pagesPath, {force: true}).catch(() => undefined);
        }
    }
}
