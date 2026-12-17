import { browserDocumentStore, isBrowserDocumentRef } from '@app/platform/browserDocumentStore';
import { sha256Hex } from '@app/platform/browser/browserStagedArtifact';
import { openStoreFileBlob } from '@app/platform/browser/browserStorePort';
import { stopPrefetchingBrowserPdfOpenEngines } from '@app/platform/browser-api/warmBrowserPdfOpenEngines';
import { runBrowserEngine } from '@app/platform/browser-api/runBrowserEngine';
import { getErrorMessage } from '@app/utils/error';
import type { IBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';
import type { IPdfNativeMutationSet } from '@contracts/electronApiDocuments';
import type { IEngineOptions } from '@contracts/engine';
import type { PdfOptions } from '@contracts/engine.generated';
import { isAbortError } from '@contracts/isAbortError';
import { hasNativeErrorCode, NATIVE_ERROR_ENVELOPE_SCHEMA, type TNativeErrorCode } from '@contracts/nativeErrors';
import { isRecord } from '@contracts/runtimeGuards';
import { findSerializableErrorEnvelope } from '@contracts/serializableError';
import type { IStoreFile } from '@document-store/storePort';
import { splitPdfNativeMutationSetIntoBoundedChunks } from '@pdf-core/nativePdfMutationPolicy';
import { resolvePdfPageCropStatus, type IPdfRectBox, type TPdfPageCropStatus } from '@pdf-core/pdfPageText';
import * as v from 'valibot';

export interface IBrowserPdfOperationRunOptions extends IEngineOptions {
    outputPath?: string | undefined;
}

const IDENTITY_BINDINGS_SCHEMA = v.array(
    v.object({
        annotationId: v.string(),
        pdfRef: v.string(),
    }),
);

const SAVE_MUTATIONS_REPORT_SCHEMA = v.union([
    IDENTITY_BINDINGS_SCHEMA,
    v.object({
        identityBindings: IDENTITY_BINDINGS_SCHEMA,
    }),
]);

export type TIdentityBinding = v.InferOutput<typeof IDENTITY_BINDINGS_SCHEMA>[number];

export interface IBrowserPdfMutationsAppendRequest {
    mutations: IPdfNativeMutationSet;
    modifiedAt: string;
    appearanceSource?: Blob | undefined;
}

export interface IBrowserPdfMutationsAppendResult {
    pageCount: number;
    length: number;
    identityBindings: TIdentityBinding[];
    sha256: string;
}

const EMPTY_SHA256 = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855';
const APPEND_CHUNK_BYTES = 4 * 1024 * 1024;
const INLINE_HASH_MAX_BYTES = 16 * 1024 * 1024;

export function isBrowserQuotaExceededError(error: unknown): boolean {
    if (error instanceof DOMException) {
        return error.name === 'QuotaExceededError';
    }
    return isRecord(error) && error.name === 'QuotaExceededError';
}

export function getBrowserEngineErrorCode(error: unknown): string | undefined {
    const envelope = findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA);
    if (envelope) {
        return envelope.code;
    }
    if (isRecord(error) && typeof error.code === 'string' && error.code.length > 0) {
        return error.code;
    }
    return undefined;
}

export function createBrowserPageOpsFailure(code: TNativeErrorCode, message: string): IBrowserPageOpsWasmFailure {
    return {
        status: 'failed',
        error: {
            code,
            message,
        },
    };
}

export function toBrowserPageOpsFailure(error: unknown): IBrowserPageOpsWasmFailure | null {
    if (isAbortError(error) || isBrowserQuotaExceededError(error)) {
        return null;
    }
    const envelope = findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA);
    if (envelope) {
        return createBrowserPageOpsFailure(envelope.code, envelope.message);
    }
    if (hasNativeErrorCode(error)) {
        return createBrowserPageOpsFailure(error.code, getErrorMessage(error));
    }
    return null;
}

export function toPdfBlob(bytes: Uint8Array): Blob {
    const part =
        bytes.buffer instanceof ArrayBuffer ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength) : new Uint8Array(bytes);
    return new Blob([part], { type: 'application/pdf' });
}

export async function blobToUint8Array(blob: Blob): Promise<Uint8Array<ArrayBuffer>> {
    return new Uint8Array(await blob.arrayBuffer());
}

export function runBrowserPdfOperation(options: PdfOptions, inputs: readonly Blob[], runOptions?: IBrowserPdfOperationRunOptions) {
    stopPrefetchingBrowserPdfOpenEngines();
    return runBrowserEngine({ kind: 'pdf-operation', options }, inputs, runOptions);
}

/** Computes the streaming SHA-256 and byte length of `source` via the engine's `fingerprint` job. */
export async function runBrowserFingerprint(source: Blob, signal?: AbortSignal): Promise<{ sha256: string; byteLength: number }> {
    signal?.throwIfAborted();
    stopPrefetchingBrowserPdfOpenEngines();
    const { report } = await runBrowserEngine({ kind: 'fingerprint' }, [source], signal ? { signal } : {});
    return {
        sha256: report.sha256,
        byteLength: report.bytes,
    };
}

function decodeSidecarBox(record: Record<string, unknown>, prefix: 'media' | 'crop'): IPdfRectBox | null | undefined {
    const x = record[`${prefix}XPoints`];
    const y = record[`${prefix}YPoints`];
    const width = record[`${prefix}WidthPoints`];
    const height = record[`${prefix}HeightPoints`];
    if (
        (x === undefined || x === null) &&
        (y === undefined || y === null) &&
        (width === undefined || width === null) &&
        (height === undefined || height === null)
    ) {
        return null;
    }
    if (
        typeof x === 'number' &&
        Number.isFinite(x) &&
        typeof y === 'number' &&
        Number.isFinite(y) &&
        typeof width === 'number' &&
        Number.isFinite(width) &&
        typeof height === 'number' &&
        Number.isFinite(height)
    ) {
        return { x, y, width, height };
    }
    return undefined;
}

/**
 * Classifies effective crop status for `pages` by running `readPageSizesSidecar`
 * with `afterPage: 1` (metadata only) and parsing the returned JSONL output Blob.
 */
export async function readBrowserPdfPageCropStatuses(
    source: Blob,
    pages: readonly number[],
    signal?: AbortSignal,
): Promise<{ pages: Array<{ pageNumber: number; cropStatus: TPdfPageCropStatus }> }> {
    const { output } = await runBrowserPdfOperation(
        {
            operation: 'readPageSizesSidecar',
            afterPage: 1,
        },
        [source],
        signal ? { signal } : undefined,
    );
    const requested = new Set(pages);
    const statuses = new Map<number, TPdfPageCropStatus>();
    if (output && output.size > 0) {
        const text = await output.text();
        let sawHeader = false;
        for (const rawLine of text.split('\n')) {
            const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
            if (line.length === 0) {
                continue;
            }
            if (!sawHeader) {
                sawHeader = true;
                continue;
            }
            const parsed: unknown = JSON.parse(line);
            if (!isRecord(parsed) || !Array.isArray(parsed.pages)) {
                continue;
            }
            for (const entry of parsed.pages) {
                if (!isRecord(entry) || typeof entry.pageNumber !== 'number' || !requested.has(entry.pageNumber)) {
                    continue;
                }
                const mediaBox = decodeSidecarBox(entry, 'media');
                const cropBox = decodeSidecarBox(entry, 'crop');
                const cropStatus: TPdfPageCropStatus =
                    cropBox === undefined ? 'unknown' : resolvePdfPageCropStatus(mediaBox ?? null, cropBox);
                statuses.set(entry.pageNumber, cropStatus);
            }
        }
    }
    return {
        pages: pages.map((pageNumber) => ({
            pageNumber,
            cropStatus: statuses.get(pageNumber) ?? 'unknown',
        })),
    };
}

async function readStoreFilePrefixBlob(file: IStoreFile, base: number, signal?: AbortSignal): Promise<Blob> {
    const existingBlob = await openStoreFileBlob(file);
    if (existingBlob && existingBlob.size >= base) {
        return existingBlob.slice(0, base, 'application/pdf');
    }
    const parts: BlobPart[] = [];
    for (let offset = 0; offset < base; offset += APPEND_CHUNK_BYTES) {
        signal?.throwIfAborted();
        const chunk = await file.readAt(offset, Math.min(APPEND_CHUNK_BYTES, base - offset));
        parts.push(chunk.buffer instanceof ArrayBuffer ? (chunk as Uint8Array<ArrayBuffer>) : new Uint8Array(chunk));
    }
    return new Blob(parts, { type: 'application/pdf' });
}

async function writeBlobTailToStoreFile(file: IStoreFile, base: number, tail: Blob, signal?: AbortSignal): Promise<void> {
    for (let offset = 0; offset < tail.size; offset += APPEND_CHUNK_BYTES) {
        signal?.throwIfAborted();
        const chunk = new Uint8Array(await tail.slice(offset, Math.min(tail.size, offset + APPEND_CHUNK_BYTES)).arrayBuffer());
        await file.writeAt(base + offset, chunk);
    }
}

/**
 * Stages native PDF mutations onto an open store file past `base` via `saveMutationsReported`.
 * The engine writes the full document (or `null` for a no-op append); only the appended bytes
 * past `base` are streamed into `file` so `stageAppend` / `commitAppend` / `discardAppend`
 * preserve atomic rollback on abort or conflict.
 */
export async function appendBrowserPdfMutationsToStoreFile(
    file: IStoreFile,
    base: number,
    request: IBrowserPdfMutationsAppendRequest,
    signal?: AbortSignal,
): Promise<IBrowserPdfMutationsAppendResult | IBrowserPageOpsWasmFailure> {
    signal?.throwIfAborted();
    let currentSource = await readStoreFilePrefixBlob(file, base, signal);
    const identityBindings: TIdentityBinding[] = [];
    let pageCount = 0;

    for (const { originalAppearanceSource, placedImages: rawPlacedImages, ...chunkMutations } of splitPdfNativeMutationSetIntoBoundedChunks(
        request.mutations,
    )) {
        signal?.throwIfAborted();
        if (originalAppearanceSource !== undefined && !request.appearanceSource) {
            return createBrowserPageOpsFailure('invalid-request', 'Original appearance restore requires its document');
        }
        const hasAppearanceSource = originalAppearanceSource !== undefined && request.appearanceSource !== undefined;
        const inputs: Blob[] = [currentSource];
        if (hasAppearanceSource) {
            inputs.push(request.appearanceSource!);
        }
        let placedImages: Array<Record<string, unknown>> | undefined;
        if (rawPlacedImages && rawPlacedImages.length > 0) {
            placedImages = [];
            for (const image of rawPlacedImages) {
                if (image.source && image.bytesBase64 === undefined) {
                    if (!isBrowserDocumentRef(image.source.path)) {
                        return createBrowserPageOpsFailure('invalid-request', 'Placed image source must be a browser document reference');
                    }
                    const imageBlob = await browserDocumentStore.readableBlob(image.source.path);
                    const { source: _source, ...rest } = image;
                    const bytesSourceIndex = inputs.length;
                    inputs.push(imageBlob);
                    placedImages.push({ ...rest, bytesSourceIndex });
                } else {
                    placedImages.push({ ...image });
                }
            }
        }

        let result: Awaited<ReturnType<typeof runBrowserPdfOperation>>;
        try {
            result = await runBrowserPdfOperation(
                {
                    operation: 'saveMutationsReported',
                    afterPage: hasAppearanceSource ? 1 : 0,
                    payload: {
                        ...chunkMutations,
                        ...(placedImages === undefined ? {} : { placedImages }),
                        modifiedAt: request.modifiedAt,
                    },
                },
                inputs,
                signal ? { signal } : undefined,
            );
        } catch (error) {
            const failure = toBrowserPageOpsFailure(error);
            if (failure) {
                return failure;
            }
            throw error;
        }

        const parsedReport = v.safeParse(SAVE_MUTATIONS_REPORT_SCHEMA, result.report.data, { abortEarly: true });
        if (!parsedReport.success) {
            return createBrowserPageOpsFailure('invalid-request', 'Document engine returned a malformed save report');
        }
        const bindings = Array.isArray(parsedReport.output) ? parsedReport.output : parsedReport.output.identityBindings;
        identityBindings.push(...bindings);
        pageCount = result.report.pageCount;

        if (result.output !== null) {
            if (result.output.size < currentSource.size) {
                return createBrowserPageOpsFailure('invalid-request', 'Document engine returned a truncated appended document');
            }
            currentSource = result.output;
        }
    }

    const appendedLength = currentSource.size - base;
    if (appendedLength > 0) {
        const tail = currentSource.slice(base);
        await writeBlobTailToStoreFile(file, base, tail, signal);
        const sha256 =
            appendedLength <= INLINE_HASH_MAX_BYTES
                ? await sha256Hex(await blobToUint8Array(tail))
                : (await runBrowserFingerprint(tail, signal)).sha256;
        return {
            pageCount,
            length: base + appendedLength,
            identityBindings,
            sha256,
        };
    }

    return {
        pageCount,
        length: base,
        identityBindings,
        sha256: EMPTY_SHA256,
    };
}
