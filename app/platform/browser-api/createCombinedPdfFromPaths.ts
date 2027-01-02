import { emitBatchOpenProgress, type IBrowserBatchOpenProgressOptions } from '@app/platform/browser-api/documentsMenuCapability';
import { runBrowserEngine } from '@app/platform/browser-api/runBrowserEngine';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { COMBINE_FORM_ACTION_KEYS, type TCombineLossKey } from '@contracts/electronApiDocuments';
import { isNativeLegacyDocumentRef } from '@contracts/documentRef';
import type { IEngineHold } from '@contracts/engine';
import { PdfCombineCapabilityError } from '@contracts/pdfCombineErrors';
import { PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS } from '@contracts/pdfCombineOutputPolicy';
import type { ICreateStoredDocumentOptions } from '@app/platform/browser/browserDocumentRepository';

function assertBrowserCombineSources(paths: string[]) {
    const nativePath = paths.find((path) => isNativeLegacyDocumentRef(path));
    if (!nativePath) {
        return;
    }

    throw new PdfCombineCapabilityError('native-unavailable', `Browser PDF combine cannot process a native document path: ${nativePath}`, {
        operation: 'pdf-combine',
    });
}

/** The stored document a combine writes: by default a transient output its caller removes. */
export interface ICombinedPdfDocument extends Omit<ICreateStoredDocumentOptions, 'mimeType' | 'saveKind'> {
    fileName: string;
}

export async function createCombinedPdfFromPaths(
    paths: string[],
    progressOptions?: IBrowserBatchOpenProgressOptions,
    output: ICombinedPdfDocument = { fileName: 'combined.pdf', kind: 'output', retention: 'transient' },
) {
    const signal = progressOptions?.signal;
    signal?.throwIfAborted();
    assertBrowserCombineSources(paths);
    const startedAt = Date.now();
    const names = paths.map((path) => getBrowserDocumentFileName(path));
    const inputs: Blob[] = [];
    for (const path of paths) {
        signal?.throwIfAborted();
        inputs.push(await browserDocumentStore.readableBlob(path));
    }
    const { fileName, ...stored } = output;
    const ref = await browserDocumentStore.createStoredDocument(fileName, new Uint8Array(), {
        ...stored,
        mimeType: 'application/pdf',
        saveKind: 'pdf',
    });
    let hold: IEngineHold | undefined;
    let losses: readonly TCombineLossKey[] | undefined;
    try {
        signal?.throwIfAborted();
        const { token } = await browserDocumentStore.getDocumentRevision(ref);
        await browserDocumentStore.rewrite(
            ref,
            token,
            async (_empty, stage) => {
                const result = await runBrowserEngine(
                    {
                        kind: 'images-to-pdf',
                        options: {
                            names,
                            ...(progressOptions?.matchImagePageWidths
                                ? { imagePageWidthPoints: PDF_COMBINE_MATCHED_IMAGE_PAGE_WIDTH_POINTS }
                                : {}),
                        },
                    },
                    inputs,
                    {
                        signal,
                        outputPath: stage ?? undefined,
                        hold: true,
                        onProgress: (done, total) => emitBatchOpenProgress(progressOptions, done, total, startedAt, 95),
                    },
                );
                hold = result.hold;
                const found = new Set<TCombineLossKey>(result.report.damagedAttachments?.length ? ['pageOps.attachmentsDamaged'] : []);
                for (const { action } of result.report.disabledActions ?? []) {
                    found.add(COMBINE_FORM_ACTION_KEYS[action]);
                }
                losses = found.size > 0 ? [...found] : undefined;
                if (!stage && result.output) {
                    return new Uint8Array(await result.output.arrayBuffer());
                }
                return undefined;
            },
            // Unsaved, the PDF is kept and offered after a crash until a working copy has it.
            { combineScratch: true },
        );
        if (losses) {
            progressOptions?.onLosses?.(losses);
        }
        return ref;
    } catch (error) {
        await browserDocumentStore.remove(ref).catch(() => undefined);
        if (!signal?.aborted) {
            hold?.keep();
        }
        throw error;
    } finally {
        await hold?.release(signal?.aborted ? 'discard' : { stored: ref });
    }
}
