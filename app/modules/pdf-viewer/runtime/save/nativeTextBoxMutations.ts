import type { IPdfDocument, IPdfPage, IPdfAnnotation } from '@app/types/pdfDocument';
import type { IPdfNativeTextBoxMutation, IPdfNativeTextBoxAppearanceRequest } from '@contracts/electronApiDocuments';
import { PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS } from '@contracts/nativePdfMutations';
import type { IPdfAnnotationParseResult, TPdfAnnotationParseEntity } from '@contracts/pdfAnnotationParseTypes';
import type { IPdfAnnotationRenderInput } from '@app/modules/pdf-viewer/engine/pdf-page-render-pipeline/bindPdfOpenSurfaceRenderContext';
import { getPageOpsCapability } from '@app/utils/platformDocuments';
import {
    readPdfDocumentOriginalAnnotations,
    readPdfTextBoxHistory,
} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
import { mapPdfAnnotationParseEntity } from '@app/modules/pdf-viewer/runtime/sessions/mapPdfAnnotationParseEntity';
import { requirePageIndex } from '@contracts/pageNumbers';
import {
    semanticEntityFingerprint,
    type AnnotationEntity,
    type ITextBoxEntity,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { normalizePageRotation, type TPageRotation } from '@app/modules/pdf-viewer/engine/annotation-geometry/annotationGeometryPrimitives';
import { toPdfRectFromMarkerRect } from '@app/modules/pdf-viewer/engine/annotation-geometry/toPdfRectFromMarkerRect';
import { normalizeMarkerRect } from '@app/modules/pdf-viewer/engine/annotation-geometry/normalizeMarkerRect';
import { parseCssRgbColor } from '@app/modules/pdf-viewer/engine/textMarkupColor';
import type { ISerializationPlan } from '@app/modules/pdf-viewer/annotations/persistence/annotationSavePlan';
import type { IAnnotationCommentSummary } from '@app/types/annotations';
import { formatCompactPdfAnnotationRef, parsePdfAnnotationRef, normalizePdfAnnotationId } from '@app/utils/pdfAnnotationRefs';

interface IPdfTextBoxPageReader {
    getPage(pageNumber: number): Promise<Pick<IPdfPage, 'rotate' | 'view'>>;
}

export function isReplayableCanonicalTextBox(comment: IAnnotationCommentSummary) {
    const markerRect = normalizeMarkerRect(comment.markerRect);
    return (
        comment.source === 'editor' &&
        Boolean(comment.appAnnotationId) &&
        comment.annotationId === null &&
        comment.subtype?.trim().toLowerCase() === 'freetext' &&
        Boolean(markerRect)
    );
}

function isChangedTextBox(entity: ISerializationPlan['expected'][number]): entity is ITextBoxEntity {
    return entity.kind === 'text-box' && !entity.deleted && entity.revision !== entity.persistedRevision;
}

export function toNativeTextBox(
    entity: ITextBoxEntity,
    pageView: readonly number[],
    pageRotation: TPageRotation,
): IPdfNativeTextBoxMutation | null {
    const rect = toPdfRectFromMarkerRect(entity.rect, [...pageView], pageRotation, { preserveUnrotatedBounds: true });
    const color =
        entity.color === null
            ? {
                  r: 0,
                  g: 0,
                  b: 0,
              }
            : parseCssRgbColor(entity.color);
    if (!rect || !color) {
        return null;
    }
    const parsedPdfRef = entity.identity.pdfRef ? parsePdfAnnotationRef(entity.identity.pdfRef) : null;
    if (entity.identity.pdfRef && !parsedPdfRef) {
        return null;
    }

    return {
        pageIndex: requirePageIndex(entity.pageIndex),
        // New native text boxes use the canonical id as /NM so the writer's
        // identity binding can be acknowledged by the annotation store.
        stableKey: entity.identity.id,
        ...(parsedPdfRef ? { annotationId: formatCompactPdfAnnotationRef(parsedPdfRef) } : {}),
        text: entity.text,
        rect,
        rotation: entity.rotation,
        // Turning left on a 90° page deliberately produces zero. Preserve the page frame
        // so the writer can distinguish this from a client that lost the imported angle.
        ...(parsedPdfRef && pageRotation !== 0 && entity.rotation !== pageRotation ? { pageRotation } : {}),
        fontSize: entity.fontSize,
        color: [Math.round(color.r), Math.round(color.g), Math.round(color.b)],
        author: entity.author,
        createdAt: entity.createdAt,
        modifiedAt: entity.modifiedAt,
    };
}

interface IParsedAnnotationIndex {
    entities: readonly TPdfAnnotationParseEntity[];
    length: number;
    byName: Map<string, TPdfAnnotationParseEntity>;
    byRef: Map<string, TPdfAnnotationParseEntity>;
    byPage: Map<number, TPdfAnnotationParseEntity[]>;
}

const parsedAnnotationIndexes = new WeakMap<IPdfAnnotationParseResult, IParsedAnnotationIndex>();

function parsedEntryRef(entry: TPdfAnnotationParseEntity) {
    return 'inlineKey' in entry ? null : normalizePdfAnnotationId(`${entry.objectNumber} ${entry.generationNumber} R`);
}

function getParsedAnnotationIndex(parsed: IPdfAnnotationParseResult | null) {
    if (!parsed) {
        return null;
    }
    let index = parsedAnnotationIndexes.get(parsed);
    if (index?.entities !== parsed.entities || index.length !== parsed.entities.length) {
        index = {
            entities: parsed.entities,
            length: parsed.entities.length,
            byName: new Map(),
            byRef: new Map(),
            byPage: new Map(),
        };
        for (const entry of parsed.entities) {
            if (!index.byName.has(entry.name)) {
                index.byName.set(entry.name, entry);
            }
            const ref = parsedEntryRef(entry);
            if (ref !== null && !index.byRef.has(ref)) {
                index.byRef.set(ref, entry);
            }
            const pageEntries = index.byPage.get(entry.pageIndex);
            if (pageEntries) {
                pageEntries.push(entry);
            } else {
                index.byPage.set(entry.pageIndex, [entry]);
            }
        }
        parsedAnnotationIndexes.set(parsed, index);
    }
    return index;
}

/**
 * Native parse identity is bound to its captured revision, never a
 * clean-state guess. Page templates ask this for every annotation they
 * paint, so a parse is indexed once, first entry per name and per
 * reference, instead of being searched whole for each annotation.
 */
export function parsedAnnotationForEntity(entity: AnnotationEntity, parsed: IPdfAnnotationParseResult | null) {
    const index = getParsedAnnotationIndex(parsed);
    if (!index) {
        return undefined;
    }
    const ref = normalizePdfAnnotationId(entity.identity.pdfRef);
    return index.byName.get(entity.identity.id) ?? (ref === null ? undefined : index.byRef.get(ref));
}

export function originalAnnotationPaintRef(document: IPdfDocument | null, entity: AnnotationEntity) {
    const entry = document && parsedAnnotationForEntity(entity, readPdfDocumentOriginalAnnotations(document));
    return entry ? parsedEntryRef(entry) : null;
}

function matchesParsed(entity: AnnotationEntity, parsed: TPdfAnnotationParseEntity | undefined) {
    return parsed !== undefined && semanticEntityFingerprint(entity) === semanticEntityFingerprint(mapPdfAnnotationParseEntity(parsed));
}

function appearanceInput(
    entity: ITextBoxEntity,
    page: IPdfPage,
    parsed: IPdfAnnotationParseResult | null,
    preserveSavedAppearance: boolean,
    original?: IPdfAnnotationParseResult | null,
) {
    const textBox = toNativeTextBox(entity, page.view, normalizePageRotation(page.rotate));
    if (!textBox) {
        throw new Error('Text appearance page geometry is unavailable');
    }
    const imported = parsedAnnotationForEntity(entity, original ?? null);
    const entry = parsedAnnotationForEntity(entity, parsed) ?? imported;
    const source = entry?.kind === 'text-box' ? entry.source : undefined;
    if (preserveSavedAppearance) {
        for (const appearance of [entry, imported]) {
            if (appearance?.kind === 'text-box' && appearance.recoveryData && matchesParsed(entity, appearance)) {
                textBox.originalAppearance = { recoveryData: appearance.recoveryData };
                break;
            }
        }
    }
    return {
        textBox,
        ...(source ? { source } : {}),
    };
}

function appearancePage(page: IPdfPage): IPdfNativeTextBoxAppearanceRequest['page'] {
    if (page.view.length !== 4) {
        throw new Error('Text appearance page bounds are unavailable');
    }
    return {
        view: [page.view[0]!, page.view[1]!, page.view[2]!, page.view[3]!],
        rotation: normalizePageRotation(page.rotate),
        userUnit: page.getViewport({ scale: 1 }).userUnit,
    };
}

/** Fit and page paint build their native requests alike, so a fit answers the paint of the same request key. */
function appearanceRequest(
    entity: ITextBoxEntity,
    page: IPdfPage,
    writerParse: IPdfAnnotationParseResult | null,
    preserveSavedAppearance: boolean,
    original: IPdfAnnotationParseResult | null,
) {
    const input = appearanceInput(entity, page, writerParse, preserveSavedAppearance, original);
    return {
        id: entity.identity.id,
        input,
        key: JSON.stringify([writerParse?.documentRevisionToken ?? null, appearancePage(page), input]),
    };
}

/** A native text-box appearance PDF and the request key it answers. */
export interface INativeTextBoxAppearance {
    readonly key: string;
    readonly data: Uint8Array;
}

/** A fitted text box and, when the native writer fitted it, the appearance it produced. */
export type TNativeTextBoxFit = Pick<ITextBoxEntity, 'rect' | 'fontSize'> & { readonly appearance?: INativeTextBoxAppearance | undefined };

/** An accepted text box and the appearance its fit already produced. */
export interface IAcceptedNativeTextBox {
    readonly entity: ITextBoxEntity;
    readonly appearance?: INativeTextBoxAppearance | undefined;
}

export async function fitNativeTextBox(
    entity: ITextBoxEntity,
    page: IPdfPage,
    writerParse: IPdfAnnotationParseResult | null,
    original: IPdfAnnotationParseResult | null,
    workingCopyPath: string | null,
    signal?: AbortSignal,
): Promise<TNativeTextBoxFit> {
    const request = appearanceRequest(entity, page, writerParse, false, original);
    const result = await getPageOpsCapability().renderTextBoxAppearance(
        workingCopyPath,
        {
            page: appearancePage(page),
            textBoxes: [request.input],
        },
        signal ? { signal } : {},
    );
    return {
        rect: entity.rect,
        fontSize: result.textBoxes[0]!.fittedFontSize,
        appearance: {
            key: request.key,
            data: result.data,
        },
    };
}

/**
 * What one page's annotation pixels depend on: each entity's saved-semantic
 * fingerprint (images by digest), plus the identity, exact geometry and
 * frame it omits, and the page's editor. A page without entities has none.
 */
export function nativeAnnotationPaintIdentity(
    entities: readonly AnnotationEntity[],
    editingId: string | null,
    revision: string | null,
    editingDraft: boolean,
) {
    if (!entities.length) {
        return '';
    }
    return JSON.stringify([
        revision,
        entities.map((entity) => [
            entity.identity,
            semanticEntityFingerprint(entity),
            entity.kind === 'note' ? entity.position : entity.kind === 'text-markup' ? entity.quadPoints : entity.rect,
            entity.kind === 'shape' ? [entity.points, entity.strokes] : entity.kind === 'text-box' ? [entity.frame, entity.readOnly] : null,
        ]),
        entities.some((entity) => entity.identity.id === editingId) ? [editingId, editingDraft] : null,
    ]);
}

/** One captured page demand, using only the current committed render as a reusable derived result. */
export async function prepareNativeTextBoxPagePaint(options: {
    document: IPdfDocument;
    page: IPdfPage;
    annotations: readonly IPdfAnnotation[];
    /** The page's paint inputs; an accepted text box is already in them and no longer the editor. */
    entities: readonly AnnotationEntity[];
    excludedIds: ReadonlySet<string>;
    editingId: string | null;
    editingDraft: boolean;
    writerParse: IPdfAnnotationParseResult | null;
    workingCopyPath: string | null;
    currentInput?: IPdfAnnotationRenderInput | undefined;
    acceptedAppearance?: INativeTextBoxAppearance | undefined;
    signature: string;
    signal?: AbortSignal | undefined;
    reserveAppearanceBytes?: ((bytes: number) => void) | undefined;
}): Promise<IPdfAnnotationRenderInput> {
    const { document, page, annotations, entities, writerParse, signal } = options;
    const original = readPdfDocumentOriginalAnnotations(document);
    const excludedIds = new Set(options.excludedIds);
    const loadedIds = new Set(annotations.flatMap((annotation) => normalizePdfAnnotationId(annotation.id) ?? []));
    const originalEntries = getParsedAnnotationIndex(original)?.byPage.get(page.pageNumber - 1) ?? [];
    originalEntries.forEach((entry) => {
        if (entry.kind !== 'text-box' || !entry.readOnly) {
            const ref = parsedEntryRef(entry);
            if (ref !== null) {
                excludedIds.add(ref);
            }
        }
    });
    const originalById = new Map(originalEntries.flatMap((entry) => (entry.name ? [[entry.name, entry] as const] : [])));
    const originalByRef = new Map(
        originalEntries.flatMap((entry) => {
            const ref = parsedEntryRef(entry);
            return ref === null ? [] : [[ref, entry] as const];
        }),
    );
    const entryFor = (entity: AnnotationEntity) => {
        const ref = normalizePdfAnnotationId(entity.identity.pdfRef);
        return originalById.get(entity.identity.id) ?? (ref === null ? undefined : originalByRef.get(ref));
    };
    const sourceId = (entity: AnnotationEntity) => {
        const entry = entryFor(entity);
        const ref = entry ? parsedEntryRef(entry) : null;
        return ref && loadedIds.has(ref) ? ref : null;
    };
    const retained = entities.filter(
        (entity) =>
            entity.kind !== 'note' &&
            sourceId(entity) &&
            !(entity.identity.id === options.editingId && options.editingDraft) &&
            matchesParsed(entity, entryFor(entity)),
    );
    const retainedSet = new Set(retained);
    // Flatten unchanged source siblings with text boxes so PDF order/blending stays in one canvas.
    if (entities.some((entity) => entity.kind === 'text-box')) {
        retained.forEach((entity) => excludedIds.delete(sourceId(entity)!));
    }
    const derived = entities.filter(
        (entity): entity is ITextBoxEntity =>
            entity.kind === 'text-box' && !entity.readOnly && !retainedSet.has(entity) && entity.identity.id !== options.editingId,
    );
    const pageInput = appearancePage(page);
    const history = readPdfTextBoxHistory(document);
    const requests = derived.map((entity) => appearanceRequest(entity, page, writerParse ?? original, true, history));
    const previous = options.currentInput?.nativeAnnotationAppearance?.pdf;
    const previousPdfs = previous instanceof Uint8Array ? [previous] : (previous ?? []);
    const committedByIdAndKey = new Map<string, Map<string, NonNullable<IPdfAnnotationRenderInput['nativeTextBoxInputs']>[number]>>();
    for (const committedInput of options.currentInput?.nativeTextBoxInputs ?? []) {
        let byKey = committedByIdAndKey.get(committedInput.id);
        if (!byKey) {
            byKey = new Map();
            committedByIdAndKey.set(committedInput.id, byKey);
        }
        if (!byKey.has(committedInput.key)) {
            byKey.set(committedInput.key, committedInput);
        }
    }
    // A request the committed render or the accepted text box's fit already answered keeps that appearance.
    const answers = requests.map((request) => {
        const committed = committedByIdAndKey.get(request.id)?.get(request.key);
        const pdf = committed && previousPdfs[committed.appearanceDocument];
        if (committed && pdf) {
            return {
                pdf,
                appearanceIndex: committed.appearanceIndex,
            };
        }
        return options.acceptedAppearance?.key === request.key
            ? {
                  pdf: options.acceptedAppearance.data,
                  appearanceIndex: 0,
              }
            : null;
    });
    const pdfs = [...new Set(answers.flatMap((answer) => answer?.pdf ?? []))];
    const pdfIndexByBytes = new Map<Uint8Array, number>();
    pdfs.forEach((pdf, index) => {
        pdfIndexByBytes.set(pdf, index);
    });
    let outputBytes = pdfs.reduce((sum, pdf) => sum + pdf.byteLength, 0);
    if (outputBytes) {
        options.reserveAppearanceBytes?.(outputBytes);
    }
    interface IIndexedAppearanceRequest {
        request: (typeof requests)[number];
        requestIndex: number;
    }
    const batches: IIndexedAppearanceRequest[][] = [];
    let batch: IIndexedAppearanceRequest[] = [];
    let textBytes = 0;
    let requestBytes = 1024;
    const encoder = new TextEncoder();
    for (let requestIndex = 0; requestIndex < requests.length; requestIndex += 1) {
        if (answers[requestIndex]) {
            continue;
        }
        const request = requests[requestIndex]!;
        const text = encoder.encode(request.input.textBox.text).byteLength;
        const bytes = encoder.encode(JSON.stringify(request.input)).byteLength;
        if (
            batch.length &&
            (batch.length === PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.textBoxes ||
                textBytes + text > PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.totalTextBytes ||
                requestBytes + bytes > PDF_NATIVE_TEXT_BOX_APPEARANCE_LIMITS.requestBytes)
        ) {
            batches.push(batch);
            batch = [];
            textBytes = 0;
            requestBytes = 1024;
        }
        batch.push({
            request,
            requestIndex,
        });
        textBytes += text;
        requestBytes += bytes;
    }
    if (batch.length) {
        batches.push(batch);
    }
    for (const chunk of batches) {
        signal?.throwIfAborted();
        const result = await getPageOpsCapability().renderTextBoxAppearance(
            options.workingCopyPath,
            {
                page: pageInput,
                textBoxes: chunk.map((entry) => entry.request.input),
            },
            signal ? { signal } : {},
        );
        signal?.throwIfAborted();
        if (
            result.textBoxes.length !== chunk.length ||
            result.textBoxes.some((entry, index) => entry.stableKey !== chunk[index]!.request.id)
        ) {
            throw new Error('Native text appearance identities do not match the captured page');
        }
        outputBytes += result.data.byteLength;
        options.reserveAppearanceBytes?.(outputBytes);
        const documentIndex = pdfs.length;
        pdfs.push(result.data);
        if (!pdfIndexByBytes.has(result.data)) {
            pdfIndexByBytes.set(result.data, documentIndex);
        }
        chunk.forEach((entry, appearanceIndex) => {
            answers[entry.requestIndex] = {
                pdf: result.data,
                appearanceIndex,
            };
        });
    }
    const nativeTextBoxInputs = requests.map((request, index) => ({
        id: request.id,
        key: request.key,
        appearanceDocument: pdfIndexByBytes.get(answers[index]!.pdf)!,
        appearanceIndex: answers[index]!.appearanceIndex,
    }));
    const derivedById = new Map<string, ITextBoxEntity>(derived.map((entity) => [entity.identity.id, entity]));
    // Excluded annotations stay out of the raster through the canvas filter's
    // hidden ids. A native delete for them only forced a second operator list
    // that read the same appearance streams as the first and lost their ink.
    const actions = nativeTextBoxInputs.map((input) => ({
        action: sourceId(derivedById.get(input.id)!) ? ('replace' as const) : ('append' as const),
        id: sourceId(derivedById.get(input.id)!) ?? input.id,
        appearanceDocument: input.appearanceDocument,
        appearanceIndex: input.appearanceIndex,
    }));
    actions.forEach((entry) => excludedIds.delete(entry.id));
    let nativeAnnotationAppearance: IPdfAnnotationRenderInput['nativeAnnotationAppearance'];
    if (actions.length) {
        const hash = async (bytes: Uint8Array) =>
            Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', bytes.slice())), (byte) =>
                byte.toString(16).padStart(2, '0'),
            ).join('');
        const pdfDigests: string[] = [];
        for (const pdf of pdfs) {
            pdfDigests.push(await hash(pdf));
        }
        const digest = await hash(
            new TextEncoder().encode(
                JSON.stringify([
                    original?.documentRevisionToken ?? null,
                    page.pageNumber,
                    actions,
                    requests.map((request) => request.key),
                    pdfDigests,
                ]),
            ),
        );
        nativeAnnotationAppearance = Object.freeze({
            digest,
            pdf: pdfs.length ? pdfs : null,
            annotations: Object.freeze(actions),
        });
    }
    signal?.throwIfAborted();
    return Object.freeze({
        document,
        annotations: Object.freeze([...annotations]),
        excludedIds,
        semanticInputs: Object.freeze(
            entities.map((entity) =>
                Object.freeze({
                    id: entity.identity.id,
                    ref: sourceId(entity),
                    fingerprint: semanticEntityFingerprint(entity),
                }),
            ),
        ),
        signature: options.signature,
        nativeTextBoxInputs: Object.freeze([...nativeTextBoxInputs]),
        ...(nativeAnnotationAppearance ? { nativeAnnotationAppearance } : {}),
    });
}

/**
 * Collect the native payload for changed canonical text boxes. Returning
 * `undefined` means this save has no canonical text-box work. Returning null
 * means the work exists but its page geometry could not be collected, so the
 * classifier must fail closed instead of falling back to a legacy note shape.
 */
export async function collectNativeTextBoxMutationsForSave(
    document: IPdfTextBoxPageReader | null,
    plan: ISerializationPlan,
    original?: IPdfAnnotationParseResult | null,
): Promise<IPdfNativeTextBoxMutation[] | null | undefined> {
    const changedTextBoxes = plan.expected.filter(isChangedTextBox);
    if (changedTextBoxes.length === 0) {
        return undefined;
    }
    if (!document) {
        return null;
    }

    const pages = new Map<number, Promise<Pick<IPdfPage, 'rotate' | 'view'> | null>>();
    const getPage = (pageIndex: number) => {
        const cached = pages.get(pageIndex);
        if (cached) {
            return cached;
        }
        const loading = document.getPage(pageIndex + 1).catch(() => null);
        pages.set(pageIndex, loading);
        return loading;
    };

    const mutations: IPdfNativeTextBoxMutation[] = [];
    for (const entity of changedTextBoxes) {
        const page = await getPage(entity.pageIndex);
        const mutation = page && Array.isArray(page.view) ? toNativeTextBox(entity, page.view, normalizePageRotation(page.rotate)) : null;
        if (!mutation) {
            return null;
        }
        const entry = parsedAnnotationForEntity(entity, original ?? null);
        if (!entity.identity.pdfRef && entry?.kind === 'text-box' && entry.source) {
            mutation.source = entry.source;
        }
        if (entry?.kind === 'text-box' && matchesParsed(entity, entry)) {
            mutation.originalAppearance = entry.recoveryData
                ? { recoveryData: entry.recoveryData }
                : { sourceAnnotationId: `${entry.objectNumber} ${entry.generationNumber} R` };
        }
        mutations.push(mutation);
    }
    return mutations;
}
