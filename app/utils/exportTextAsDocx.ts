import type { IPdfDocument } from '@app/types/pdfDocument';
import { isAbortError } from '@contracts/isAbortError';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TTranslateFn } from '@i18n-app';
import type { IDocxExportFileCapability, IDocxExportStreamBeginResult } from '@contracts/docxExport';
import type { TSessionId } from '@contracts/shared';
import { resolveDocxParagraphDirection, type TDocxParagraphDirection } from '@app/utils/docxParagraphDirection';
import type { TDocxTextPage, TDocxTextPageSource } from '@app/utils/docxStreaming';
import { hasRtlOcrLanguage } from '@app/utils/ocr/hasRtlOcrLanguage';
import { getDocumentRefBaseName, isBrowserDocumentRef } from '@app/utils/documentRef';
import { type ITextExportOptions, loadDocumentTextCatalogPages, prepareDocumentTextCatalogTextPages } from '@app/utils/ocr/loadOcrText';
import { getDocumentFilesCapability, getDocumentWorkingCopyCapability } from '@app/utils/platformDocuments';
import { createSavedFileActions, REVEAL_TOAST_DURATION_MS } from '@app/utils/revealSavedFileInFolder';

type TDocxChunkBuilder = (
    pages: TDocxTextPageSource,
    direction: TDocxParagraphDirection,
    signal?: AbortSignal,
) => AsyncIterable<Uint8Array> | Promise<AsyncIterable<Uint8Array>>;

function throwIfAborted(signal?: AbortSignal) {
    signal?.throwIfAborted();
}

function* getNonEmptyPages(catalogPages: ReadonlyArray<Exclude<TDocxTextPage, string>> | null): Generator<TDocxTextPage> {
    for (const page of catalogPages ?? []) {
        const text = page.text.trim();
        if (text) {
            yield {
                text,
                ...(page.layout === undefined ? {} : { layout: page.layout }),
            };
        }
    }
}

function hasNonEmptyPage(catalogPages: ReadonlyArray<{ text: string }> | null) {
    return (catalogPages ?? []).some((page) => page.text.trim().length > 0);
}

async function writeDocxChunksThroughSerialTransport(
    stream: Pick<
        IDocxExportFileCapability,
        'beginDocxFileStream' | 'writeDocxFileStreamChunk' | 'commitDocxFileStream' | 'cancelDocxFileStream'
    >,
    outPath: TDocumentRef,
    chunks: AsyncIterable<Uint8Array>,
    signal?: AbortSignal,
) {
    let sessionId: TSessionId | undefined;
    let cancelPromise: Promise<boolean> | undefined;
    let beginPromise: Promise<IDocxExportStreamBeginResult> | undefined;
    let committed = false;
    const cancelSession = () => {
        if (!sessionId) {
            return Promise.resolve(false);
        }
        return (cancelPromise ??= stream.cancelDocxFileStream(sessionId).catch(() => false));
    };
    const handleAbort = () => {
        if (beginPromise) {
            void beginPromise.then(
                () => cancelSession(),
                () => undefined,
            );
        } else {
            void cancelSession();
        }
    };
    throwIfAborted(signal);
    signal?.addEventListener('abort', handleAbort, { once: true });
    try {
        beginPromise = stream.beginDocxFileStream(outPath);
        const beginResult = await beginPromise;
        if (!beginResult || typeof beginResult.sessionId !== 'string' || beginResult.sessionId.trim().length === 0) {
            throw new Error('Invalid DOCX stream begin response');
        }
        sessionId = beginResult.sessionId;
        throwIfAborted(signal);
        let wroteChunk = false;
        for await (const chunk of chunks) {
            throwIfAborted(signal);
            if ((await stream.writeDocxFileStreamChunk(sessionId, chunk)) !== true) {
                throw new Error('DOCX stream chunk was not accepted');
            }
            wroteChunk = true;
            throwIfAborted(signal);
        }
        throwIfAborted(signal);
        if (!wroteChunk) {
            throw new Error('DOCX stream requires at least one chunk');
        }
        if ((await stream.commitDocxFileStream(sessionId)) !== true) {
            throw new Error('DOCX stream commit was not accepted');
        }
        committed = true;
        return true;
    } catch (error) {
        if (!committed) {
            await cancelSession();
        }
        throw error;
    } finally {
        signal?.removeEventListener('abort', handleAbort);
    }
}

export async function exportTextAsDocx(params: {
    workingCopyPath: TDocumentRef | null;
    documentRevisionToken: TDocumentRevisionToken | null;
    pdfDocument: IPdfDocument | null;
    hasRtl?: boolean;
    textOptions?: ITextExportOptions;
    buildDocxChunks: TDocxChunkBuilder;
    signal?: AbortSignal;
    onExportStarted?: () => void;
    t: TTranslateFn;
    toast: ReturnType<typeof useToast>;
    setError: (message: string) => void;
    localizeError: (error: unknown) => string;
}) {
    try {
        let documentHasRtlLanguage = params.hasRtl ?? false;
        const direction: TDocxParagraphDirection = (text) => resolveDocxParagraphDirection(text, documentHasRtlLanguage);
        throwIfAborted(params.signal);
        const documentFiles = getDocumentFilesCapability();
        const documentWorkingCopy = getDocumentWorkingCopyCapability();
        if (!params.workingCopyPath) {
            return false;
        }
        const workingPath = params.workingCopyPath ?? '';
        const outPath = await documentFiles.saveDocxAs(workingPath);
        if (!outPath) {
            return false;
        }

        try {
            throwIfAborted(params.signal);
            params.onExportStarted?.();
            // Keep a short sample even when streaming a very large document.
            const unavailable: number[] = [];
            const noteUnavailable = (pageNumber: number) => {
                if (unavailable.length <= 5) {
                    unavailable.push(pageNumber);
                }
            };
            const pageCount = params.pdfDocument?.numPages;
            const knownPageCount =
                typeof pageCount === 'number' && Number.isSafeInteger(pageCount) && pageCount > 0 ? pageCount : undefined;
            if (params.workingCopyPath && params.documentRevisionToken && knownPageCount !== undefined) {
                const textPages = await prepareDocumentTextCatalogTextPages(
                    params.workingCopyPath,
                    params.documentRevisionToken,
                    knownPageCount,
                    params.signal,
                    noteUnavailable,
                    params.textOptions,
                );
                if (!textPages) {
                    throwIfAborted(params.signal);
                    params.setError(params.t('errors.ocr.noText'));
                    return false;
                }
                const docxChunks =
                    params.signal === undefined
                        ? await params.buildDocxChunks(textPages, direction)
                        : await params.buildDocxChunks(textPages, direction, params.signal);
                await writeDocxChunksThroughSerialTransport(documentFiles, outPath, docxChunks, params.signal);
            } else {
                const catalogPages =
                    params.workingCopyPath && params.documentRevisionToken
                        ? params.signal === undefined
                            ? await loadDocumentTextCatalogPages(params.workingCopyPath, params.documentRevisionToken, knownPageCount)
                            : await loadDocumentTextCatalogPages(
                                  params.workingCopyPath,
                                  params.documentRevisionToken,
                                  knownPageCount,
                                  params.signal,
                              )
                        : null;
                if (!hasNonEmptyPage(catalogPages)) {
                    throwIfAborted(params.signal);
                    params.setError(params.t('errors.ocr.noText'));
                    return false;
                }
                for (const page of catalogPages ?? []) {
                    if (page.textUnavailable || page.incompleteText) {
                        noteUnavailable(page.pageNumber);
                    }
                }
                documentHasRtlLanguage ||= hasRtlOcrLanguage((catalogPages ?? []).flatMap((page) => page.languages ?? []));

                const docxChunks =
                    params.signal === undefined
                        ? await params.buildDocxChunks(getNonEmptyPages(catalogPages), direction)
                        : await params.buildDocxChunks(getNonEmptyPages(catalogPages), direction, params.signal);
                await writeDocxChunksThroughSerialTransport(documentFiles, outPath, docxChunks, params.signal);
            }
            const actions = createSavedFileActions(outPath, {
                t: params.t,
                toast: params.toast,
                logScope: 'ocr',
                logMessage: 'Exported DOCX reveal failed',
            });
            const name = getDocumentRefBaseName(outPath) ?? outPath;
            const pages = unavailable.slice(0, 5).join(', ') + (unavailable.length > 5 ? '…' : '');
            params.toast.add({
                color: pages ? 'warning' : 'success',
                title: params.t('notifications.docxSavedTitle'),
                description: pages
                    ? params.t('notifications.docxPartialDescription', { name, pages })
                    : params.t('notifications.docxSavedDescription', { name }),
                ...(actions ? { duration: REVEAL_TOAST_DURATION_MS, actions } : {}),
            });
            return true;
        } finally {
            if (isBrowserDocumentRef(outPath)) {
                await documentWorkingCopy.cleanupFile(outPath).catch(() => {});
            }
        }
    } catch (error) {
        if (params.signal?.aborted || isAbortError(error)) {
            return false;
        }
        params.setError(params.localizeError(error));
        return false;
    }
}
