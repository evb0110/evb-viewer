import type { Page } from 'puppeteer-core';
import { assertNever } from '@contracts/assertNever';
import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { IPageOpsMetadataSnapshot } from '@contracts/electronApiPageOps';
import type { IOcrCompleteResult, IOcrSearchablePdfOptions } from '@contracts/electronApiOcr';
import type { TPdfViewerData } from '@contracts/pdfViewerData';
import type { IPageText } from '@electron/features/search/pageText';
import { extractPdfDocumentText } from '@electron/features/search/pdfTextExtraction';
import { PDF_SELECTABLE_TEXT_OPTIONS, readPdfPageText, UnsupportedPdfPageTextError } from '@pdf-core/pdfPageText';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';
import { evaluateInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { readWorkspaceStateValues } from '@tests/e2e/electron/helpers/workspaceExpose';

/** The OCR request options a test passes into the page; a mapped type so it stays serializable. */
type TOcrRequestOptions = Pick<IOcrSearchablePdfOptions, 'renderDpi' | 'supersessionPolicy' | 'replaceAllAcknowledged'>;
type TPdfViewerPageData = Extract<TPdfViewerData, { kind: 'page' }>;
type TPdfViewerTextContent = Extract<TPdfViewerData, { kind: 'text' }>['content'];

interface IPackagedViewerTextPage {
    readonly geometry: TPdfViewerPageData;
    readonly text: TPdfViewerTextContent | null;
}

function normalizeSemanticText(value: string) {
    return value.replace(/\s+/gu, ' ').trim().toLocaleLowerCase();
}

/**
 * Reads a generated PDF's visible text through the running app's own IPC and
 * shipped `evb-engine`, avoiding a checkout-local native engine in the host
 * Node process (which blocks Node exit and is absent in clean Store AppX smoke).
 */
export async function extractPdfDocumentTextInApp(page: Page, pdfPath: string): Promise<IPageText[]> {
    const documentRef = parseDocumentRef(pdfPath);
    if (documentRef === null) {
        throw new Error(`Invalid document reference: ${pdfPath}`);
    }
    const rawPages = await evaluateInPage(
        page,
        async ({ ref, textOptions }): Promise<IPackagedViewerTextPage[]> => {
            const api = (window as IE2EWindow).electronAPI;
            const files = api?.documentFiles;
            const workingCopyApi = api?.documentWorkingCopy;
            if (
                !files?.readFile ||
                !files.getDocumentRevision ||
                !files.getPdfViewerData ||
                !workingCopyApi?.createWorkingCopyFromData ||
                !workingCopyApi.cleanupFile
            ) {
                throw new Error('electronAPI PDF viewer data capabilities are unavailable');
            }
            const bytes = await files.readFile(ref);
            const tempWorkingCopy = await workingCopyApi.createWorkingCopyFromData('ocr-verify.pdf', bytes);
            let primaryError: unknown = null;
            try {
                const { token } = await files.getDocumentRevision(tempWorkingCopy);
                const documentData = await files.getPdfViewerData(tempWorkingCopy, {
                    expectedDocumentRevisionToken: token,
                    query: { kind: 'document' },
                });
                if (documentData.kind !== 'document') {
                    throw new Error(`Expected PDF document viewer data for ${ref}, got ${documentData.kind}`);
                }
                const pages: IPackagedViewerTextPage[] = [];
                for (let pageNumber = 1; pageNumber <= documentData.pageCount; pageNumber += 1) {
                    const pageData = await files.getPdfViewerData(tempWorkingCopy, {
                        expectedDocumentRevisionToken: token,
                        query: { kind: 'page', pageNumber },
                    });
                    if (pageData.kind !== 'page') {
                        throw new Error(`Expected PDF page viewer data for page ${pageNumber} of ${ref}, got ${pageData.kind}`);
                    }
                    const textData = await files.getPdfViewerData(tempWorkingCopy, {
                        expectedDocumentRevisionToken: token,
                        query: {
                            kind: 'text',
                            pageNumber,
                            options: textOptions,
                        },
                    });
                    if (textData.kind !== 'text' && textData.kind !== 'unsupported') {
                        throw new Error(`Expected PDF text viewer data for page ${pageNumber} of ${ref}, got ${textData.kind}`);
                    }
                    pages.push({
                        geometry: pageData,
                        text: textData.kind === 'text' ? textData.content : null,
                    });
                }
                return pages;
            } catch (error) {
                primaryError = error;
                throw error;
            } finally {
                if (primaryError !== null) {
                    await workingCopyApi.cleanupFile(tempWorkingCopy).catch(() => {});
                } else {
                    await workingCopyApi.cleanupFile(tempWorkingCopy);
                }
            }
        },
        {
            ref: documentRef,
            textOptions: { ...PDF_SELECTABLE_TEXT_OPTIONS },
        },
    );

    const pages: IPageText[] = [];
    for (const { geometry, text } of rawPages) {
        const result = await readPdfPageText(
            {
                view: geometry.view,
                async getTextContent() {
                    if (text === null) {
                        throw new UnsupportedPdfPageTextError(geometry.pageNumber);
                    }
                    return text;
                },
                async getStructTree() {
                    return null;
                },
            },
            { purpose: 'visible-search' },
        );
        if (result.status === 'available') {
            pages.push({
                pageNumber: geometry.pageNumber,
                text: result.text,
                ...(result.incompleteText ? { incompleteText: true } : {}),
            });
        } else {
            switch (result.reason) {
                case 'output-budget-exceeded':
                    pages.push({ pageNumber: geometry.pageNumber, text: '', overBudget: true });
                    return pages;
                case 'extraction-failed':
                    throw new Error(result.message);
                case 'unsupported-text':
                case 'unsupported-actual-text':
                    pages.push({ pageNumber: geometry.pageNumber, text: '', textUnavailable: true });
                    break;
                default:
                    assertNever(result.reason);
            }
        }
    }
    return pages;
}

export async function assertOcrPdfSemanticOutput(pdfPath: string, expectedText: string, page?: Page) {
    const pages = page ? await extractPdfDocumentTextInApp(page, pdfPath) : await extractPdfDocumentText(pdfPath);
    const recognizedText = pages
        .map((entry) => entry.text)
        .join(' ')
        .replace(/\s+/gu, ' ')
        .trim();
    const normalizedRecognizedText = normalizeSemanticText(recognizedText);
    const normalizedExpectedText = normalizeSemanticText(expectedText);
    if (!normalizedRecognizedText.includes(normalizedExpectedText)) {
        throw new Error(
            `OCR output did not contain expected semantic text: ${JSON.stringify({
                expectedText,
                pdfPath,
                recognizedText,
            })}`,
        );
    }
    return recognizedText;
}

export async function getActiveWorkspaceWorkingCopyPath(page: Page) {
    const { workingCopyPath } = await readWorkspaceStateValues<{ workingCopyPath?: string | null }>(page, ['workingCopyPath']);
    if (typeof workingCopyPath !== 'string' || workingCopyPath.trim().length === 0) {
        throw new Error('workingCopyPath is unavailable on the active workspace');
    }

    const documentRef = parseDocumentRef(workingCopyPath);
    if (documentRef === null) {
        throw new Error('workingCopyPath is not a document reference');
    }
    return documentRef;
}

/** Reads the open document through the same API the viewer uses, including an unmaterialized baseline. */
export async function readDocumentBytes(page: Page, reference?: string) {
    const documentRef = reference === undefined ? await getActiveWorkspaceWorkingCopyPath(page) : parseDocumentRef(reference);
    if (documentRef === null) {
        throw new Error('Invalid document reference');
    }
    const bytes = await evaluateInPage(
        page,
        async (ref: TDocumentRef) => {
            const files = (window as IE2EWindow).electronAPI?.documentFiles;
            if (!files) {
                throw new Error('Document files API is unavailable');
            }
            return Array.from(await files.readFile(ref));
        },
        documentRef,
    );
    return Buffer.from(bytes);
}

interface IOcrSearchablePdfResult {
    requestId: string;
    started: boolean;
    progressEventCount: number;
    success: boolean;
    pdfPath: string | null;
    sourceDocumentRevisionToken?: string | null;
    errors: string[];
    startError: string | null;
    requiresCleanupAck: boolean;
    recognizedText: string | null;
}

export async function runOcrSearchablePdf(
    page: Page,
    sourcePdfPath: string,
    requestId: string,
    expectedText: string,
    languages = ['eng'],
    request: { pageNumbers?: readonly number[]; options?: TOcrRequestOptions } = {},
): Promise<IOcrSearchablePdfResult> {
    const result = await evaluateInPage(
        page,
        async ({ sourcePath, id, recognitionLanguages, pageNumbers, renderDpiOrOptions }) => {
            const api = (
                window as typeof globalThis &
                    IE2EWindow & {
                        electronAPI?: {
                            ocr?: {
                                onProgress?: (callback: (progress: { requestId: string }) => void) => () => void;
                                onComplete?: (callback: (result: IOcrCompleteResult) => void) => () => void;
                                createSearchablePdf?: (
                                    sourcePdfPath: string,
                                    pages: Array<{
                                        pageNumber: number;
                                        languages: string[];
                                    }>,
                                    requestId: string,
                                    renderDpiOrOptions?: number | TOcrRequestOptions,
                                ) => Promise<{
                                    started: boolean;
                                    error?: string;
                                }>;
                            };
                        };
                    }
            ).electronAPI;

            const ocr = api?.ocr;
            if (!ocr?.createSearchablePdf || !ocr.onComplete || !ocr.onProgress) {
                throw new Error('electronAPI.ocr is unavailable');
            }

            const progressEvents: Array<{ requestId: string }> = [];
            let disposeProgress = () => {};
            let disposeComplete = () => {};

            try {
                const completion = new Promise<IOcrCompleteResult>((resolve, reject) => {
                    const timeoutId = window.setTimeout(() => {
                        reject(new Error('Timed out waiting for OCR completion event'));
                    }, 180_000);

                    disposeComplete = ocr.onComplete((result) => {
                        if (result.requestId !== id) {
                            return;
                        }
                        clearTimeout(timeoutId);
                        resolve(result);
                    });
                });

                disposeProgress = ocr.onProgress((progress) => {
                    if (progress.requestId === id) {
                        progressEvents.push({ requestId: progress.requestId });
                    }
                });

                const startResult = await ocr.createSearchablePdf(
                    sourcePath,
                    pageNumbers.map((pageNumber) => ({
                        pageNumber,
                        languages: recognitionLanguages,
                    })),
                    id,
                    renderDpiOrOptions,
                );

                if (!startResult.started) {
                    return {
                        requestId: id,
                        started: false,
                        progressEventCount: progressEvents.length,
                        success: false,
                        pdfPath: null,
                        errors: startResult.error ? [startResult.error] : [],
                        startError: startResult.error ?? null,
                        requiresCleanupAck: false,
                    };
                }

                const result = await completion;
                return {
                    requestId: id,
                    started: true,
                    progressEventCount: progressEvents.length,
                    success: result.success,
                    pdfPath: result.pdfPath ?? null,
                    sourceDocumentRevisionToken: result.sourceDocumentRevisionToken ?? null,
                    errors: result.errors,
                    startError: null,
                    requiresCleanupAck: Boolean(result.requiresCleanupAck),
                };
            } finally {
                disposeProgress();
                disposeComplete();
            }
        },
        {
            sourcePath: sourcePdfPath,
            id: requestId,
            recognitionLanguages: languages,
            pageNumbers: [...(request.pageNumbers ?? [1])],
            renderDpiOrOptions: request.options ?? 150,
        },
    );

    if (!result.success) {
        return {
            ...result,
            recognizedText: null,
        };
    }
    if (!result.pdfPath) {
        throw new Error('OCR reported success without a result PDF path');
    }
    return {
        ...result,
        recognizedText: await assertOcrPdfSemanticOutput(result.pdfPath, expectedText, page),
    };
}

export async function rotatePages(
    page: Page,
    workingCopyPath: TDocumentRef,
    pages: number[],
    totalPages: number,
    angle: 90 | 180 | 270,
    metadataSnapshot?: IPageOpsMetadataSnapshot,
) {
    return evaluateInPage(
        page,
        async ({ workingPath, targetPages, expectedTotalPages, targetAngle, snapshotJson }) => {
            const api = (window as IE2EWindow).electronAPI;

            const rotate = api?.pageOps?.rotate;
            const getDocumentRevision = api?.documentFiles?.getDocumentRevision;
            if (!rotate || !getDocumentRevision) {
                throw new Error('electronAPI page rotation capability is unavailable');
            }
            const revision = await getDocumentRevision(workingPath);
            const snapshot = snapshotJson === null ? undefined : (JSON.parse(snapshotJson) as IPageOpsMetadataSnapshot);
            return rotate(workingPath, targetPages, expectedTotalPages, targetAngle, {
                expectedDocumentRevisionToken: revision.token,
                ...(snapshot ? { metadataSnapshot: snapshot } : {}),
            });
        },
        {
            workingPath: workingCopyPath,
            targetPages: pages,
            expectedTotalPages: totalPages,
            targetAngle: angle,
            snapshotJson: metadataSnapshot ? JSON.stringify(metadataSnapshot) : null,
        },
    );
}
