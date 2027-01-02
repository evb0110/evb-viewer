import type { FileOperation } from '@contracts/engine.generated';
import {
    PAGE_OPS_FORM_ACTION_KEYS,
    type IPageIdentityDelta,
    type IPageOpsMutationOptions,
    type TPageIdentityDeltaPage,
    type TPageOpsLossKey,
    type TPageOpsPageSelection,
    type TPageOpsRotationAngle,
} from '@contracts/electronApiPageOps';
import type { IPageOpsCapability } from '@contracts/pageOpsPlatformFeature';
import {
    buildPageMoveOrder,
    createPageMoveRange,
    createPageMoveRanges,
    isPageMoveNoOp,
    isPageMoveRangesNoOp,
} from '@pdf-core/pdfPageSelection';
import type { IPageMoveRangeSegment } from '@pdf-core/pdfPageSelection';
import { PDF_BOOKMARK_RECOVERY_ENTRY_SCHEMA, type IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import * as v from 'valibot';
import { readBrowserPdfCatalogPart } from '@contracts/browserPdfCatalog';
import { createRequestId, type ICropMargins, type IPageGeometry, type TRequestId } from '@contracts/shared';
import { isNativeLegacyDocumentRef } from '@contracts/documentRef';
import type { IPdfNativeMutationSet } from '@contracts/electronApiDocuments';
import { requirePageIndex } from '@contracts/pageNumbers';
import { normalizeCropMargins } from '@contracts/shared';
import {
    appendBrowserPdfMutationsToStoreFile,
    blobToUint8Array,
    getBrowserEngineErrorCode,
    runBrowserPdfOperation,
} from '@app/platform/browser-api/browserPdfOperation';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { BrowserDocumentSourceChangedError } from '@app/platform/browser/browserDocumentRepository';
import type { IPickedBrowserFile } from '@app/platform/browser-api/browserFilePickerAdapter';
import { buildPdfSaveTypes } from '@app/platform/browser-api/browserFileAccepts';
import type { IFilePickerAcceptType } from '@app/platform/browser-api/browserFileAccepts';
import { ensurePdfExtension } from '@app/platform/browser-api/browserFileName';
import type { IBrowserBatchOpenProgressOptions } from '@app/platform/browser-api/documentsMenuCapability';
import type { ICombinedPdfDocument } from '@app/platform/browser-api/createCombinedPdfFromPaths';
import {
    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS,
    isBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWasmFailure,
    type IBrowserPageOpsWorkerRequestMap,
} from '@contracts/browserPageOpsWorker';
import { decodeBrowserPdfCatalog } from '@contracts/browserPdfCatalog';
import { PAGE_GEOMETRY_SCHEMA } from '@contracts/decodePageGeometry';
import { isAbortError } from '@contracts/isAbortError';
import { normalizePdfNativeTextBoxAppearanceRequest, PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS } from '@contracts/nativePdfMutations';
import { isRecord } from '@contracts/runtimeGuards';
import { PdfPageOpsCapabilityError } from '@contracts/pageOpsErrors';
import { SerializableError } from '@contracts/serializableError';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';

type TPageStructureEdit = IBrowserPageOpsWorkerRequestMap['pageStructure']['edit'];

const PAGE_STRUCTURE_OP = {
    delete: 'deletePages',
    extract: 'extractPages',
    reorder: 'reorderPages',
    insert: 'insertPages',
    merge: 'mergePages',
} as const satisfies Record<TPageStructureEdit['kind'], FileOperation>;

const PAGE_STRUCTURE_LOSSES_SCHEMA = v.object({
    damagedAttachments: v.optional(v.array(v.number())),
    disabledActions: v.optional(v.array(v.object({ action: v.string() }))),
});
const PAGE_OPS_LOSS_KEY_MAP = new Map<string, TPageOpsLossKey>(Object.entries(PAGE_OPS_FORM_ACTION_KEYS));

function readPageStructureLosses(data: unknown): readonly TPageOpsLossKey[] | undefined {
    const parsed = v.safeParse(PAGE_STRUCTURE_LOSSES_SCHEMA, data);
    if (!parsed.success) {
        return undefined;
    }
    const keys = new Set<TPageOpsLossKey>(parsed.output.damagedAttachments?.length ? ['pageOps.attachmentsDamaged'] : []);
    for (const { action } of parsed.output.disabledActions ?? []) {
        const key = PAGE_OPS_LOSS_KEY_MAP.get(action);
        if (key) {
            keys.add(key);
        }
    }
    return keys.size > 0 ? [...keys] : undefined;
}

interface ISaveBytesResult {
    canceled: boolean;
    fileName: string;
    handle?: FileSystemFileHandle | null;
}

function createNativeModifiedAt() {
    const date = new Date();
    const pad = (value: number, length = 2) => String(value).padStart(length, '0');
    return `D:${pad(date.getUTCFullYear(), 4)}${pad(date.getUTCMonth() + 1)}${pad(date.getUTCDate())}${pad(date.getUTCHours())}${pad(date.getUTCMinutes())}${pad(date.getUTCSeconds())}Z`;
}

interface IStoredPageMutationResult {
    success: true;
    pageCount: number;
    pageIdentityDelta?: IPageIdentityDelta;
    readonly losses?: readonly TPageOpsLossKey[];
}

interface ICreateBrowserPageOpsOptions {
    clearSearchCaches: () => void | Promise<void>;
    openInputAccept: string;
    pickFiles: (options: { accept: string; multiple?: boolean; pickerTypes?: IFilePickerAcceptType[] }) => Promise<IPickedBrowserFile[]>;
    buildOpenPdfPickerTypes: () => IFilePickerAcceptType[];
    createCombinedPdfFromPaths: (
        paths: string[],
        progressOptions?: IBrowserBatchOpenProgressOptions,
        output?: ICombinedPdfDocument,
    ) => Promise<string>;
    pickSaveTarget: (options: { suggestedName: string; pickerTypes: IFilePickerAcceptType[] }) => Promise<ISaveBytesResult>;
    saveBytesToPickerOrDownload: (
        bytes: Uint8Array | Blob,
        options: {
            suggestedName: string;
            mimeType: string;
            pickerTypes: IFilePickerAcceptType[];
        },
    ) => Promise<ISaveBytesResult>;
    writeBytesToHandle: (handle: FileSystemFileHandle, data: Uint8Array | Blob) => Promise<void>;
    /** Commits the open's structural rewrite of a working copy's revision; whether it did. */
    repairWorkingCopy: (workingCopyPath: string, signal: AbortSignal) => Promise<boolean>;
}

function assertBrowserPageOpsSource(path: string, operation: string) {
    if (!isNativeLegacyDocumentRef(path)) {
        return;
    }
    throw new PdfPageOpsCapabilityError('native-unavailable', `Native page operations are unavailable for desktop path: ${path}`, {
        operation,
    });
}

function materializePageRanges(ranges: readonly IPageMoveRangeSegment[], totalPages: number, operation = 'Deleting page ranges') {
    const selectedCount = ranges.reduce((count, range) => count + range.endPage - range.startPage + 1, 0);
    if (selectedCount <= 0) {
        throw new Error(`${operation} received an empty selection`);
    }
    const pages: number[] = [];
    for (const range of ranges) {
        for (let page = range.startPage; page <= range.endPage; page += 1) {
            pages.push(page);
        }
    }
    if (pages.some((page) => page < 1 || page > totalPages)) {
        throw new Error(`${operation} received an out-of-range page`);
    }
    return pages;
}

function materializePageSelection(selection: TPageOpsPageSelection, totalPages: number, operation: string) {
    if (!Array.isArray(selection) && selection.pageCount !== totalPages) {
        throw new Error(`${operation} received a selection for a different document`);
    }
    const selectedCount = Array.isArray(selection)
        ? selection.length
        : selection.ranges.reduce((count, range) => count + range.endPage - range.startPage + 1, 0);
    if (selectedCount <= 0) {
        throw new Error(`${operation} received an empty selection`);
    }
    if (Array.isArray(selection)) {
        return selection;
    }
    return materializePageRanges(selection.ranges, totalPages, operation);
}

function createDeletePageIdentityDelta(previousPageCount: number, deletedPages: readonly number[]): IPageIdentityDelta {
    const deleted = new Set(deletedPages);
    const pages: TPageIdentityDeltaPage[] = [];
    for (let pageNumber = 1; pageNumber <= previousPageCount; pageNumber += 1) {
        if (!deleted.has(pageNumber)) {
            pages.push({ fromPageNumber: pageNumber });
        }
    }
    return {
        previousPageCount,
        pages,
    };
}

function createReorderPageIdentityDelta(previousPageCount: number, newOrder: readonly number[]): IPageIdentityDelta {
    return {
        previousPageCount,
        pages: newOrder.map((fromPageNumber) => ({ fromPageNumber })),
    };
}

function createInsertPageIdentityDelta(previousPageCount: number, afterPage: number, insertedPageCount: number): IPageIdentityDelta {
    const pages: TPageIdentityDeltaPage[] = [];
    for (let pageNumber = 1; pageNumber <= afterPage; pageNumber += 1) {
        pages.push({ fromPageNumber: pageNumber });
    }
    for (let index = 0; index < insertedPageCount; index += 1) {
        pages.push({ insertedId: globalThis.crypto.randomUUID() });
    }
    for (let pageNumber = afterPage + 1; pageNumber <= previousPageCount; pageNumber += 1) {
        pages.push({ fromPageNumber: pageNumber });
    }
    return {
        previousPageCount,
        pages,
    };
}

/**
 * One page-operation call, from its start until its result is written. As on
 * desktop, a cancel before the write stops it and the call returns canceled;
 * once the write has started it completes and counts as committing.
 */
interface IActivePageOperation {
    workingCopyPath: string;
    controller: AbortController;
    committing: boolean;
}

// Stopping the engine ends its dedicated worker; the result is never written.
function beginPageOperationCommit(operation: IActivePageOperation) {
    operation.controller.signal.throwIfAborted();
    operation.committing = true;
}

/**
 * Runs a page-structure edit through `evb-engine`, writing the full new PDF directly to
 * `output` (when OPFS-backed) or returning its bytes when `output` is null.
 */
async function runPageStructure(edit: TPageStructureEdit, sources: Blob[], output: string | null, signal?: AbortSignal) {
    const result = await runBrowserPdfOperation(
        {
            operation: PAGE_STRUCTURE_OP[edit.kind],
            ...(edit.kind === 'insert' ? { afterPage: edit.afterPage } : {}),
            ...('pages' in edit ? { pages: edit.pages } : {}),
        },
        sources,
        {
            ...(signal ? { signal } : {}),
            ...(output !== null ? { outputPath: output } : {}),
        },
    );
    const data = output === null && result.output ? await blobToUint8Array(result.output) : undefined;
    const losses = readPageStructureLosses(result.report.data);
    return {
        pageCount: result.report.pageCount,
        ...(data ? { data } : {}),
        ...(losses ? { losses } : {}),
    };
}

/**
 * Writes `edit` over `sources` into the new document `ref` holds, which starts clean. The write names the new
 * document's own revision, which a working copy requires.
 */
export async function writePageStructureDocument(ref: string, edit: TPageStructureEdit, sources: Blob[], signal?: AbortSignal) {
    let written: { pageCount: number; losses?: readonly TPageOpsLossKey[] } = { pageCount: 0 };
    await browserDocumentStore.rewrite(
        ref,
        (await browserDocumentStore.getDocumentRevision(ref)).token,
        async (_empty, output) => {
            const result = await runPageStructure(edit, sources, output, signal);
            written = { pageCount: result.pageCount, ...(result.losses ? { losses: result.losses } : {}) };
            return result.data;
        },
        { imported: true },
    );
    return written;
}

export function createBrowserPageOpsCapability(options: ICreateBrowserPageOpsOptions): IPageOpsCapability {
    const workingCopyMutationQueues = new Map<string, Promise<unknown>>();
    const activePageOperations = new Set<IActivePageOperation>();

    function withUserCancel<TArgs extends [string, ...unknown[]], TResult>(
        run: (operation: IActivePageOperation, ...args: TArgs) => Promise<TResult>,
    ) {
        return async (
            ...args: TArgs
        ): Promise<
            | TResult
            | {
                  success: false;
                  canceled: true;
              }
        > => {
            const operation: IActivePageOperation = {
                workingCopyPath: args[0],
                controller: new AbortController(),
                committing: false,
            };
            activePageOperations.add(operation);
            try {
                return await run(operation, ...args);
            } catch (error) {
                if (operation.controller.signal.aborted) {
                    return {
                        success: false,
                        canceled: true,
                    };
                }
                throw error;
            } finally {
                activePageOperations.delete(operation);
            }
        };
    }

    /**
     * Runs `run` after the working copy's earlier mutations; the result names the revision it committed. When the
     * page engine cannot read the working copy, its revision is repaired as its open repairs it and `run` runs once
     * more, on the repaired revision.
     */
    async function serializeWorkingCopyMutation(
        operation: IActivePageOperation,
        mutationOptions: IPageOpsMutationOptions | undefined,
        run: (mutationOptions: IPageOpsMutationOptions | undefined) => Promise<IStoredPageMutationResult>,
    ) {
        const { workingCopyPath } = operation;
        const previous = workingCopyMutationQueues.get(workingCopyPath) ?? Promise.resolve();
        const next = previous
            .catch(() => {})
            .then(async () => {
                // A call canceled while it waited behind another never starts.
                operation.controller.signal.throwIfAborted();
                await browserDocumentStore.assertDocumentRevisionCurrent(workingCopyPath, mutationOptions?.expectedDocumentRevisionToken);
                return {
                    ...(await runOnReadableRevision(operation, mutationOptions, run)),
                    documentRevision: await browserDocumentStore.getDocumentRevision(workingCopyPath),
                };
            });
        workingCopyMutationQueues.set(workingCopyPath, next);
        try {
            return await next;
        } finally {
            if (workingCopyMutationQueues.get(workingCopyPath) === next) {
                workingCopyMutationQueues.delete(workingCopyPath);
            }
        }
    }

    async function runOnReadableRevision(
        operation: IActivePageOperation,
        mutationOptions: IPageOpsMutationOptions | undefined,
        run: (mutationOptions: IPageOpsMutationOptions | undefined) => Promise<IStoredPageMutationResult>,
    ) {
        try {
            return await run(mutationOptions);
        } catch (error) {
            const {
                workingCopyPath,
                controller: { signal },
            } = operation;
            if (getBrowserEngineErrorCode(error) !== 'corrupt-xref') {
                throw error;
            }
            const refused = await browserDocumentStore.getDocumentRevision(workingCopyPath);
            if (!(await options.repairWorkingCopy(workingCopyPath, signal).catch(() => false))) {
                throw error;
            }
            BrowserLogger.debug('page-ops', 'Repaired a revision the page engine could not read', { error: getErrorMessage(error) });
            const repaired = await browserDocumentStore.getDocumentRevision(workingCopyPath);
            try {
                return await run({ ...mutationOptions, expectedDocumentRevisionToken: repaired.token });
            } catch (retryError) {
                // The viewer holds the objects of the revision it edited, so that revision stays current.
                await browserDocumentStore.restoreRevision(workingCopyPath, refused.token, repaired.token);
                throw retryError;
            }
        }
    }

    /** The pages to insert as one PDF, and what to remove once they are inserted. */
    async function readInsertion(sourcePaths: string[], requestId: TRequestId | undefined, signal: AbortSignal) {
        for (const sourcePath of sourcePaths) {
            assertBrowserPageOpsSource(sourcePath, 'Inserting pages');
        }
        const [sourcePath] = sourcePaths;
        if (sourcePaths.length === 1 && sourcePath && /\.pdf$/iu.test(getBrowserDocumentFileName(sourcePath))) {
            return { blob: await browserDocumentStore.readableBlob(sourcePath), release: async () => {} };
        }
        const combined = await options.createCombinedPdfFromPaths(sourcePaths, {
            operation: 'page-insert',
            requestId: requestId ?? createRequestId('browser-page-op-insert'),
            signal,
        });
        return {
            blob: await browserDocumentStore.readableBlob(combined),
            release: () => browserDocumentStore.remove(combined),
        };
    }

    async function readPickedInsertion(pickedFiles: IPickedBrowserFile[], signal: AbortSignal) {
        const [single] = pickedFiles;
        // One picked PDF is read where it is, as desktop reads its path.
        if (pickedFiles.length === 1 && single && /\.pdf$/iu.test(single.file.name)) {
            return { blob: single.file as Blob, release: async () => {} };
        }
        const sourcePaths = await Promise.all(
            pickedFiles.map((picked) =>
                browserDocumentStore.registerFile(picked.file, {
                    kind: 'source',
                    retention: 'transient',
                    saveKind: 'generic',
                    saveHandle: picked.handle ?? null,
                }),
            ),
        );
        try {
            return await readInsertion(sourcePaths, undefined, signal);
        } finally {
            await Promise.allSettled(sourcePaths.map((sourcePath) => browserDocumentStore.cleanupDetachedDocument(sourcePath)));
        }
    }

    /** Rewrites the working copy with `edit` over its bytes and `extraSources`; returns the new page count and losses. */
    async function rewriteWorkingCopy(
        operation: IActivePageOperation,
        mutationOptions: IPageOpsMutationOptions | undefined,
        edit: TPageStructureEdit,
        extraSources: Blob[] = [],
    ) {
        assertBrowserPageOpsSource(operation.workingCopyPath, 'Rewriting pages');
        let written: { pageCount: number; losses?: readonly TPageOpsLossKey[] } = { pageCount: 0 };
        await browserDocumentStore.rewrite(
            operation.workingCopyPath,
            mutationOptions?.expectedDocumentRevisionToken,
            async (source, output) => {
                const result = await runPageStructure(edit, [source, ...extraSources], output, operation.controller.signal);
                beginPageOperationCommit(operation);
                written = { pageCount: result.pageCount, ...(result.losses ? { losses: result.losses } : {}) };
                return result.data;
            },
        );
        await options.clearSearchCaches();
        return written;
    }

    async function deletePages(
        operation: IActivePageOperation,
        pages: TPageOpsPageSelection,
        totalPages: number,
        mutationOptions: IPageOpsMutationOptions | undefined,
    ) {
        const selectedPages = materializePageSelection(pages, totalPages, 'Deleting pages');
        return serializeWorkingCopyMutation(operation, mutationOptions, async (revision) => ({
            success: true,
            ...(await rewriteWorkingCopy(operation, revision, { kind: 'delete', pages: selectedPages })),
            pageIdentityDelta: createDeletePageIdentityDelta(totalPages, selectedPages),
        }));
    }

    async function reorderPages(operation: IActivePageOperation, newOrder: number[], mutationOptions: IPageOpsMutationOptions | undefined) {
        return serializeWorkingCopyMutation(operation, mutationOptions, async (revision) => ({
            success: true,
            ...(await rewriteWorkingCopy(operation, revision, { kind: 'reorder', pages: newOrder })),
            pageIdentityDelta: createReorderPageIdentityDelta(newOrder.length, newOrder),
        }));
    }

    /** `readPages` gives the pages to insert as one PDF, read when the call's turn comes. */
    async function insertPages(
        operation: IActivePageOperation,
        totalPages: number,
        afterPage: number,
        readPages: () => Promise<{ blob: Blob; release: () => Promise<void> }>,
        mutationOptions: IPageOpsMutationOptions | undefined,
    ) {
        return serializeWorkingCopyMutation(operation, mutationOptions, async (revision) => {
            const insertion = await readPages();
            try {
                const written = await rewriteWorkingCopy(operation, revision, { kind: 'insert', afterPage }, [insertion.blob]);
                return {
                    success: true,
                    ...written,
                    pageIdentityDelta: createInsertPageIdentityDelta(totalPages, afterPage, written.pageCount - totalPages),
                };
            } finally {
                await insertion.release();
            }
        });
    }

    /**
     * Appends page rotation or crop edits directly onto the working copy's
     * OPFS store file via incremental `save-mutations`, avoiding whole-PDF
     * JS heap copies and supporting multi-GiB documents.
     */
    async function appendPageGeometryMutation(
        operation: IActivePageOperation,
        mutationOptions: IPageOpsMutationOptions | undefined,
        mutations: IPdfNativeMutationSet,
        operationName: string,
    ) {
        assertBrowserPageOpsSource(operation.workingCopyPath, operationName);
        return serializeWorkingCopyMutation(operation, mutationOptions, async (revision) => {
            const expectedToken = revision?.expectedDocumentRevisionToken;
            let appended: Exclude<Awaited<ReturnType<typeof appendBrowserPdfMutationsToStoreFile>>, IBrowserPageOpsWasmFailure> | undefined;
            let failure: IBrowserPageOpsWasmFailure | undefined;
            const lease = await browserDocumentStore.stageAppend(
                operation.workingCopyPath,
                expectedToken,
                async (file, base) => {
                    operation.controller.signal.throwIfAborted();
                    const result = await appendBrowserPdfMutationsToStoreFile(
                        file,
                        base,
                        {
                            mutations,
                            modifiedAt: createNativeModifiedAt(),
                        },
                        operation.controller.signal,
                    );
                    if (isBrowserPageOpsWasmFailure(result)) {
                        failure = result;
                        return null;
                    }
                    appended = result;
                    return result.length;
                },
                { allowForeignBase: false },
            );
            if (lease === null || !appended) {
                if (failure) {
                    throw new SerializableError(failure.error);
                }
                throw new PdfPageOpsCapabilityError('native-failure', `${operationName} was not applied`, { operation: operationName });
            }
            try {
                if (expectedToken) {
                    const stagedRevision = await browserDocumentStore.getDocumentRevision(operation.workingCopyPath);
                    if (stagedRevision.token !== expectedToken) {
                        throw new BrowserDocumentSourceChangedError(operation.workingCopyPath);
                    }
                }
                beginPageOperationCommit(operation);
                await browserDocumentStore.commitAppend(operation.workingCopyPath, expectedToken, lease);
            } catch (error) {
                await browserDocumentStore.discardAppend(operation.workingCopyPath, lease).catch(() => undefined);
                throw error;
            }
            await options.clearSearchCaches();
            return {
                success: true,
                pageCount: appended.pageCount,
            };
        });
    }

    const pageOps: IPageOpsCapability = {
        delete: withUserCancel(
            (
                operation,
                _workingCopyPath: string,
                pages: TPageOpsPageSelection,
                totalPages: number,
                mutationOptions?: IPageOpsMutationOptions,
            ) => deletePages(operation, pages, totalPages, mutationOptions),
        ),
        deleteRanges: withUserCancel(
            (
                operation,
                _workingCopyPath: string,
                ranges: readonly IPageMoveRangeSegment[],
                totalPages: number,
                mutationOptions?: IPageOpsMutationOptions,
            ) => deletePages(operation, materializePageRanges(ranges, totalPages), totalPages, mutationOptions),
        ),
        extract: withUserCancel(async (operation, workingCopyPath: string, pages: TPageOpsPageSelection) => {
            const selectedPages = materializePageSelection(
                pages,
                Array.isArray(pages) ? Number.MAX_SAFE_INTEGER : pages.pageCount,
                'Extracting pages',
            );
            const sourceName = getBrowserDocumentFileName(workingCopyPath).replace(/\.pdf$/iu, '');
            const saveTarget = await options.pickSaveTarget({
                suggestedName: ensurePdfExtension(`${sourceName}-extract`),
                pickerTypes: buildPdfSaveTypes(),
            });
            if (saveTarget.canceled) {
                return {
                    success: false,
                    canceled: true,
                };
            }

            assertBrowserPageOpsSource(workingCopyPath, 'Extracting pages');
            // The extracted PDF is written into its own stored document, then published from there.
            const normalizedFileName = ensurePdfExtension(saveTarget.fileName);
            const destPath = await browserDocumentStore.createStoredDocument(normalizedFileName, new Uint8Array(), {
                mimeType: 'application/pdf',
                saveKind: 'pdf',
                kind: 'source',
                saveHandle: saveTarget.handle ?? null,
            });
            let published = false;
            let losses: readonly TPageOpsLossKey[] | undefined;
            try {
                ({ losses } = await writePageStructureDocument(
                    destPath,
                    { kind: 'extract', pages: selectedPages },
                    [await browserDocumentStore.readableBlob(workingCopyPath)],
                    operation.controller.signal,
                ));
                beginPageOperationCommit(operation);
                const output = await browserDocumentStore.readableBlob(destPath);
                if (saveTarget.handle) {
                    await options.writeBytesToHandle(saveTarget.handle, output);
                    await browserDocumentStore.replaceWithHandleBackedDocument(destPath, {
                        fileSize: output.size,
                        saveHandle: saveTarget.handle,
                        saveName: normalizedFileName,
                    });
                } else {
                    const saveResult = await options.saveBytesToPickerOrDownload(output, {
                        suggestedName: normalizedFileName,
                        mimeType: 'application/pdf',
                        pickerTypes: buildPdfSaveTypes(),
                    });
                    if (saveResult.canceled) {
                        return {
                            success: false,
                            canceled: true,
                        };
                    }
                }
                published = true;
            } finally {
                if (!published) {
                    await browserDocumentStore.remove(destPath).catch(() => undefined);
                }
            }
            await browserDocumentStore.touchRecentFile(destPath);
            return {
                success: true,
                destPath,
                ...(losses ? { losses } : {}),
            };
        }),
        reorder: withUserCancel((operation, _workingCopyPath: string, newOrder: number[], mutationOptions?: IPageOpsMutationOptions) =>
            reorderPages(operation, newOrder, mutationOptions),
        ),
        move: withUserCancel(
            async (
                operation,
                workingCopyPath: string,
                startPage: number,
                endPage: number,
                insertAt: number,
                totalPages: number,
                mutationOptions?: IPageOpsMutationOptions,
            ) => {
                assertBrowserPageOpsSource(workingCopyPath, 'Moving pages');
                const move = createPageMoveRange(totalPages, startPage, endPage, insertAt);
                if (isPageMoveNoOp(move)) {
                    return serializeWorkingCopyMutation(operation, mutationOptions, () =>
                        Promise.resolve({
                            success: true,
                            pageCount: move.pageCount,
                        }),
                    );
                }
                return reorderPages(operation, buildPageMoveOrder(move), mutationOptions);
            },
        ),
        moveRanges: withUserCancel(
            async (
                operation,
                workingCopyPath: string,
                ranges: readonly IPageMoveRangeSegment[],
                insertAt: number,
                totalPages: number,
                mutationOptions?: IPageOpsMutationOptions,
            ) => {
                assertBrowserPageOpsSource(workingCopyPath, 'Moving pages');
                const move = createPageMoveRanges(totalPages, ranges, insertAt);
                if (isPageMoveRangesNoOp(move)) {
                    return serializeWorkingCopyMutation(operation, mutationOptions, () =>
                        Promise.resolve({
                            success: true,
                            pageCount: move.pageCount,
                        }),
                    );
                }
                return reorderPages(operation, buildPageMoveOrder(move), mutationOptions);
            },
        ),
        insert: withUserCancel(
            async (
                operation,
                _workingCopyPath: string,
                totalPages: number,
                afterPage: number,
                mutationOptions?: IPageOpsMutationOptions,
            ) => {
                const pickedFiles = await options.pickFiles({
                    accept: options.openInputAccept,
                    multiple: true,
                    pickerTypes: options.buildOpenPdfPickerTypes(),
                });
                if (pickedFiles.length === 0) {
                    return {
                        success: false,
                        canceled: true,
                    } as const;
                }

                return insertPages(
                    operation,
                    totalPages,
                    afterPage,
                    () => readPickedInsertion(pickedFiles, operation.controller.signal),
                    mutationOptions,
                );
            },
        ),
        insertFile: withUserCancel(
            (
                operation,
                _workingCopyPath: string,
                totalPages: number,
                afterPage: number,
                sourcePaths: string[],
                requestId?: TRequestId,
                mutationOptions?: IPageOpsMutationOptions,
            ) =>
                insertPages(
                    operation,
                    totalPages,
                    afterPage,
                    () => readInsertion(sourcePaths, requestId, operation.controller.signal),
                    mutationOptions,
                ),
        ),
        rotate: withUserCancel(
            (
                operation,
                _workingCopyPath: string,
                pages: TPageOpsPageSelection,
                totalPages: number,
                angle: TPageOpsRotationAngle,
                mutationOptions?: IPageOpsMutationOptions,
            ) => {
                const selectedPages = materializePageSelection(pages, totalPages, 'Rotating pages');
                return appendPageGeometryMutation(
                    operation,
                    mutationOptions,
                    {
                        pageRotations: selectedPages.map((page) => ({
                            pageIndex: requirePageIndex(page - 1),
                            angle,
                        })),
                    },
                    'Rotating pages',
                );
            },
        ),
        crop: withUserCancel(
            (
                operation,
                _workingCopyPath: string,
                pages: TPageOpsPageSelection,
                totalPages: number,
                margins: ICropMargins,
                mutationOptions?: IPageOpsMutationOptions,
            ) => {
                const selectedPages = materializePageSelection(pages, totalPages, 'Cropping pages');
                const normalizedMargins = normalizeCropMargins(margins);
                return appendPageGeometryMutation(
                    operation,
                    mutationOptions,
                    {
                        pageCrops: selectedPages.map((page) => ({
                            pageIndex: requirePageIndex(page - 1),
                            top: normalizedMargins.top,
                            bottom: normalizedMargins.bottom,
                            left: normalizedMargins.left,
                            right: normalizedMargins.right,
                            ...(normalizedMargins.physical ? { physical: true } : {}),
                        })),
                    },
                    'Cropping pages',
                );
            },
        ),
        removeCrop: withUserCancel(
            (
                operation,
                _workingCopyPath: string,
                pages: TPageOpsPageSelection,
                totalPages: number,
                mutationOptions?: IPageOpsMutationOptions,
            ) => {
                const selectedPages = materializePageSelection(pages, totalPages, 'Removing crop');
                return appendPageGeometryMutation(
                    operation,
                    mutationOptions,
                    {
                        pageCropRemovals: selectedPages.map((page) => requirePageIndex(page - 1)),
                    },
                    'Removing crop',
                );
            },
        ),
        cancelActive(workingCopyPath) {
            let canceled = 0;
            let committing = 0;
            for (const operation of activePageOperations) {
                if (operation.workingCopyPath !== workingCopyPath || operation.controller.signal.aborted) {
                    continue;
                }
                if (operation.committing) {
                    committing += 1;
                } else {
                    operation.controller.abort(new DOMException('Page operation canceled by the user', 'AbortError'));
                    canceled += 1;
                }
            }
            return Promise.resolve({
                canceled,
                committing,
            });
        },
        async renderTextBoxAppearance(_workingCopyPath, request, renderOptions) {
            try {
                const normalized = normalizePdfNativeTextBoxAppearanceRequest(request);
                const { output, report } = await runBrowserPdfOperation(
                    { operation: 'textBoxAppearance', payload: normalized },
                    [],
                    renderOptions?.signal ? { signal: renderOptions.signal } : undefined,
                );
                if (
                    !output ||
                    output.size === 0 ||
                    output.size > PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.outputBytes ||
                    !isRecord(report.data)
                ) {
                    throw new PdfPageOpsCapabilityError('native-unavailable', 'Document engine returned malformed text-box appearance', {
                        operation: 'text-box appearance',
                    });
                }
                const parsed = v.safeParse(
                    BROWSER_PAGE_OPS_WORKER_RESULT_SCHEMAS.textBoxAppearance,
                    { ...report.data, data: await blobToUint8Array(output) },
                    { abortEarly: true },
                );
                if (!parsed.success || isBrowserPageOpsWasmFailure(parsed.output)) {
                    throw new PdfPageOpsCapabilityError('native-unavailable', 'Document engine returned malformed text-box appearance', {
                        operation: 'text-box appearance',
                    });
                }
                return parsed.output;
            } catch (error) {
                if (isAbortError(error) || error instanceof PdfPageOpsCapabilityError) {
                    throw error;
                }
                const code = getBrowserEngineErrorCode(error);
                throw new PdfPageOpsCapabilityError(code === 'too-large' ? 'too-large' : 'native-unavailable', getErrorMessage(error), {
                    operation: 'text-box appearance',
                });
            }
        },
        async getPageGeometry(workingCopyPath, pageNumber): Promise<IPageGeometry> {
            assertBrowserPageOpsSource(workingCopyPath, 'Reading page geometry');
            const source = await browserDocumentStore.readableBlob(workingCopyPath);
            const { report } = await runBrowserPdfOperation({ operation: 'getPageGeometry', pages: [pageNumber] }, [source]);
            return v.parse(PAGE_GEOMETRY_SCHEMA, report.data, { abortEarly: true });
        },
        async readOutline(workingCopyPath): Promise<IPdfBookmarkEntry[]> {
            assertBrowserPageOpsSource(workingCopyPath, 'Reading the outline');
            const source = await browserDocumentStore.readableBlob(workingCopyPath);
            const { report } = await runBrowserPdfOperation({ operation: 'readCatalog' }, [source]);
            const catalog = decodeBrowserPdfCatalog(report.data);
            if (!catalog) {
                throw new Error('Document engine returned a malformed PDF catalog');
            }
            return v.parse(v.array(PDF_BOOKMARK_RECOVERY_ENTRY_SCHEMA), readBrowserPdfCatalogPart(catalog, 'bookmarks'));
        },
    } satisfies IPageOpsCapability;

    return pageOps;
}
