import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IPdfAnnotationParseResult, TPdfAnnotationParseEntity } from '@contracts/pdfAnnotationParseTypes';
import type { AnnotationStore } from '@app/modules/pdf-viewer/annotations/domain/annotationStore';
import {
    mapPdfAnnotationParseEntity,
    mapPdfAnnotationParseForeign,
    pdfAnnotationRefKey,
} from '@app/modules/pdf-viewer/runtime/sessions/mapPdfAnnotationParseEntity';

export interface ICommitPdfAnnotationParseToStoreOptions {
    result: IPdfAnnotationParseResult;
    isTransitionCurrent: () => boolean;
    targetStore: AnnotationStore;
    currentStore: AnnotationStore;
    expectedRevisionToken: TDocumentRevisionToken;
    currentRevisionToken: TDocumentRevisionToken | null;
    preserveSavedBaseline?: boolean;
    selectedTextByPdfRef?: ReadonlyMap<string, string | null>;
}

export function applyParsedHighlightTextToStore(options: {
    targetStore: AnnotationStore;
    selectedTextByPdfRef: ReadonlyMap<string, string | null>;
    parsedEntities: readonly TPdfAnnotationParseEntity[];
}) {
    // One pass over the parsed highlights, each looked up in the map.
    options.targetStore.batch(() =>
        options.parsedEntities.forEach((parsed) => {
            if (parsed.kind !== 'highlight') {
                return;
            }
            const pdfRef = pdfAnnotationRefKey(parsed.objectNumber, parsed.generationNumber);
            const id = options.selectedTextByPdfRef.has(pdfRef) && options.targetStore.resolveExternal({ pdfRef });
            if (id) {
                options.targetStore.updateTextMarkupSelectedText(id, options.selectedTextByPdfRef.get(pdfRef) ?? null, parsed.quadPoints);
            }
        }),
    );
}

/**
 * Commit one writer parse only while every document and store fence still
 * points at the request that started it. The parse result is a saved baseline
 * that keeps edits made since, while foreign records remain inert store
 * metadata.
 */
export function commitPdfAnnotationParseToStore(options: ICommitPdfAnnotationParseToStoreOptions) {
    if (
        !options.isTransitionCurrent() ||
        options.targetStore !== options.currentStore ||
        options.currentRevisionToken !== options.expectedRevisionToken ||
        options.result.documentRevisionToken !== options.expectedRevisionToken
    ) {
        return false;
    }

    options.targetStore.replaceFromDocument(
        options.result.entities.map((entry) =>
            mapPdfAnnotationParseEntity(
                entry,
                'inlineKey' in entry
                    ? undefined
                    : options.selectedTextByPdfRef?.get(pdfAnnotationRefKey(entry.objectNumber, entry.generationNumber)),
            ),
        ),
        options.result.foreign.map(mapPdfAnnotationParseForeign),
        undefined,
        [],
        [],
        options.preserveSavedBaseline,
        options.result.documentRevisionToken,
    );
    return true;
}
