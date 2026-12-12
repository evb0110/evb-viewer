import type { IAnnotationCommentSummary, IShapeAnnotation, TDrawableShapeType } from '@app/types/annotations';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { IPdfNativeAnnotationIdentityBinding } from '@contracts/electronApiDocuments';
import { requirePageIndex } from '@contracts/pageNumbers';
import { createEpochMs } from '@contracts/timestamps';
import type { AnnotationEntity, AnnotationId, IShapeEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';

import {
    asAnnotationId,
    isReadOnlyAnnotation,
    mintAnnotationId,
    toLegacyShapeAnnotation,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { AnnotationStore, type IAnnotationSaveFrontier } from '@app/modules/pdf-viewer/annotations/domain/annotationStore';
import { annotationCommentSource, buildSerializationPlan } from '@app/modules/pdf-viewer/annotations/persistence/annotationSavePlan';
import { normalizePdfAnnotationId } from '@app/utils/pdfAnnotationRefs';
import { getAllShapePoints } from '@app/modules/pdf-viewer/engine/pdf-shape-strokes/getAllShapePoints';

function normalizedPdfRef(value: string | null | undefined) {
    return normalizePdfAnnotationId(value);
}

const shapeCommentSubtypes: Record<TDrawableShapeType, string> = {
    draw: 'Ink',
    rectangle: 'Square',
    circle: 'Circle',
    line: 'Line',
    arrow: 'Arrow',
};

export interface IAnnotationReadModel {
    readonly annotationId: AnnotationId;
    readonly kind: AnnotationEntity['kind'];
    readonly pageIndex: number;
    readonly text: string;
    readonly deleted: boolean;
}

export interface IAnnotationSaveSession {
    readonly frontier: IAnnotationSaveFrontier;
    readonly plan: ReturnType<typeof buildSerializationPlan>;
    /**
     * Frontier pages, none for a clean store; existing targets need native
     * ownership proof. Null: all pages.
     */
    readonly affectedPageIndices: readonly number[] | null;
}

function shapeToolFromLegacyShape(shape: IShapeAnnotation): TDrawableShapeType {
    if (shape.type === 'polyline') {
        return 'draw';
    }
    if (shape.type === 'arrow') {
        return 'arrow';
    }
    if (shape.type === 'line' && shape.lineEndStyle === 'closedArrow') {
        return 'arrow';
    }
    return shape.type === 'rectangle' || shape.type === 'circle' || shape.type === 'line' ? shape.type : 'draw';
}

export function toCanonicalShapeEntity(shape: IShapeAnnotation, id: AnnotationId = mintAnnotationId()): IShapeEntity {
    const pdfRef = normalizedPdfRef(shape.annotationId);
    const tool = shapeToolFromLegacyShape(shape);
    const linePoints =
        tool === 'line' || tool === 'arrow'
            ? [
                  {
                      x: shape.x,
                      y: shape.y,
                  },
                  {
                      x: shape.x2 ?? shape.x + shape.width,
                      y: shape.y2 ?? shape.y + shape.height,
                  },
              ]
            : null;
    const geometryPoints = shape.points ?? linePoints;
    // A freehand stroke split at a page exit keeps its first path in `points`;
    // its bounds cover every path.
    const allGeometryPoints = shape.points
        ? getAllShapePoints(shape)
        : (geometryPoints ?? shape.strokes?.flatMap((stroke) => stroke) ?? []);
    const hasPointBounds = allGeometryPoints.length > 0;
    const geometryLeft = hasPointBounds ? Math.min(...allGeometryPoints.map((point) => point.x)) : shape.x;
    const geometryTop = hasPointBounds ? Math.min(...allGeometryPoints.map((point) => point.y)) : shape.y;
    const geometryRight = hasPointBounds ? Math.max(...allGeometryPoints.map((point) => point.x)) : null;
    const geometryBottom = hasPointBounds ? Math.max(...allGeometryPoints.map((point) => point.y)) : null;
    return {
        kind: 'shape',
        identity: {
            id,
            ...(pdfRef ? { pdfRef } : {}),
        },
        pageIndex: requirePageIndex(shape.pageIndex),
        revision: 0,
        persistedRevision: pdfRef ? 0 : -1,
        deleted: false,
        createdAt: shape.createdAt === null || shape.createdAt === undefined ? null : createEpochMs(Math.trunc(shape.createdAt)),
        modifiedAt: shape.modifiedAt === null || shape.modifiedAt === undefined ? null : createEpochMs(Math.trunc(shape.modifiedAt)),
        author: shape.author ?? null,
        tool,
        ...(shape.pdfSubtype == null ? {} : { pdfSubtype: shape.pdfSubtype }),
        ...(shape.lineStartStyle === undefined ? {} : { lineStartStyle: shape.lineStartStyle }),
        ...(shape.lineEndStyle === undefined ? {} : { lineEndStyle: shape.lineEndStyle }),
        rect: {
            left: geometryLeft,
            top: geometryTop,
            width: hasPointBounds ? geometryRight! - geometryLeft : shape.width,
            height: hasPointBounds ? geometryBottom! - geometryTop : shape.height,
        },
        ...(geometryPoints === undefined || geometryPoints === null ? {} : { points: structuredClone(geometryPoints) }),
        ...(shape.strokes === undefined ? {} : { strokes: structuredClone(shape.strokes) }),
        strokeColor: shape.color,
        strokeWidth: shape.strokeWidth,
        fill: shape.fillColor ?? null,
        opacity: shape.opacity,
    };
}

/**
 * Production boundary for canonical annotation state: document ingestion calls
 * `parsePdfAnnotations` and reconciles parsed entities into the store, while UI
 * and persistence consumers read through read models, comment summaries, and
 * revision-frontier save sessions.
 */
export class AnnotationApplication {
    readonly documentKey: string;
    readonly store: AnnotationStore;

    constructor(documentKey: string, store = new AnnotationStore()) {
        this.documentKey = documentKey;
        this.store = store;
    }

    listReadModels(): readonly IAnnotationReadModel[] {
        return this.store.list({ includeDeleted: true }).map((entity) => ({
            annotationId: entity.identity.id,
            kind: entity.kind,
            pageIndex: entity.pageIndex,
            text:
                entity.kind === 'text-box'
                    ? entity.text
                    : entity.kind === 'note'
                      ? entity.contents
                      : entity.kind === 'text-markup'
                        ? entity.contents
                        : '',
            deleted: entity.deleted,
        }));
    }

    /**
     * Returns the PDF references of deleted canonical annotations. The
     * suppression set is derived from the store's tombstones, so the UI has no
     * second deletion ledger.
     */
    deletedEmbeddedAnnotationIds(): ReadonlySet<string> {
        const ids = new Set<string>();
        this.store.list({ includeDeleted: true }).forEach((entity) => {
            if (!entity.deleted) {
                return;
            }
            const annotationId = normalizePdfAnnotationId(entity.identity.pdfRef);
            if (annotationId) {
                ids.add(annotationId);
            }
        });
        return ids;
    }

    listCommentSummaries(snapshotIncludingDeleted: readonly AnnotationEntity[] = this.store.list()): readonly IAnnotationCommentSummary[] {
        return snapshotIncludingDeleted.flatMap((entity) => {
            if (entity.deleted) {
                return [];
            }
            const source = annotationCommentSource(entity);
            const externalId = entity.identity.pdfRef ?? entity.identity.id;
            const stableKey: IAnnotationCommentSummary['stableKey'] = entity.identity.pdfRef
                ? `ann:${entity.pageIndex}:${entity.identity.pdfRef}`
                : `ann:${entity.pageIndex}:${entity.identity.id}`;
            const markerRect =
                entity.kind === 'text-box'
                    ? structuredClone(entity.rect)
                    : entity.kind === 'note'
                      ? structuredClone(entity.position)
                      : entity.kind === 'text-markup'
                        ? structuredClone(entity.quadPoints[0] ?? null)
                        : structuredClone(entity.rect);
            const text =
                entity.kind === 'text-box'
                    ? entity.text
                    : entity.kind === 'note'
                      ? entity.contents
                      : entity.kind === 'text-markup'
                        ? entity.contents
                        : '';
            const subtype =
                entity.kind === 'text-markup'
                    ? entity.subtype
                    : entity.kind === 'note'
                      ? 'Text'
                      : entity.kind === 'text-box'
                        ? 'FreeText'
                        : entity.kind === 'shape'
                          ? entity.tool === 'arrow'
                              ? 'Arrow'
                              : (entity.pdfSubtype ?? shapeCommentSubtypes[entity.tool])
                          : 'Stamp';
            return [
                {
                    source,
                    appAnnotationId: entity.identity.id,
                    annotationKind: entity.kind,
                    id: externalId,
                    stableKey,
                    pageIndex: entity.pageIndex,
                    pageNumber: entity.pageIndex + 1,
                    text,
                    ...(entity.kind === 'text-markup' ? { previewText: entity.selectedText ?? null } : {}),
                    subtype,
                    author: entity.author,
                    createdAt: entity.createdAt,
                    modifiedAt: entity.modifiedAt,
                    color:
                        entity.kind === 'text-box' || entity.kind === 'note' || entity.kind === 'text-markup'
                            ? entity.color
                            : entity.kind === 'shape'
                              ? entity.strokeColor
                              : null,
                    ...(entity.kind === 'shape'
                        ? {
                              fillColor: entity.fill,
                              strokeWidth: entity.strokeWidth,
                              opacity: entity.opacity,
                          }
                        : {}),
                    ...(entity.kind === 'text-markup' ? { opacity: entity.opacity } : {}),
                    ...(entity.kind === 'note' ? { open: entity.open } : {}),
                    ...(isReadOnlyAnnotation(entity) ? { readOnly: true } : {}),
                    uid: null,
                    annotationId: entity.identity.pdfRef ?? null,
                    annotationName: null,
                    hasNote: entity.kind === 'note' || (entity.kind === 'text-markup' && text.length > 0),
                    markerRect,
                    ...(entity.replies ? { replies: entity.replies.map((reply) => ({ ...reply })) } : {}),
                    ...(entity.kind === 'text-markup' ? { markupGeometry: structuredClone(entity.quadPoints) } : {}),
                } satisfies IAnnotationCommentSummary,
            ];
        });
    }

    annotationIdForSummary(comment: IAnnotationCommentSummary): AnnotationId | null {
        if (comment.appAnnotationId) {
            const id = asAnnotationId(comment.appAnnotationId);
            if (this.store.get(id)) {
                return id;
            }
        }
        const pdfRef = normalizedPdfRef(comment.annotationId);
        if (!pdfRef) {
            return null;
        }
        return (
            this.store.list({ includeDeleted: true }).find((entity) => normalizedPdfRef(entity.identity.pdfRef) === pdfRef)?.identity.id ??
            null
        );
    }

    annotationIdForShape(shape: Pick<IShapeAnnotation, 'id' | 'annotationId'>): AnnotationId | null {
        const byId = this.store.get(asAnnotationId(shape.id));
        if (byId?.kind === 'shape') {
            return byId.identity.id;
        }
        const pdfRef = normalizedPdfRef(shape.annotationId);
        return pdfRef
            ? (this.store
                  .list({ includeDeleted: true })
                  .find((entity) => entity.kind === 'shape' && normalizedPdfRef(entity.identity.pdfRef) === pdfRef)?.identity.id ?? null)
            : null;
    }

    toLegacyShape(entity: IShapeEntity): IShapeAnnotation {
        return toLegacyShapeAnnotation(entity);
    }

    beginSave(documentRevisionToken: TDocumentRevisionToken | null = null): IAnnotationSaveSession {
        const frontier = this.store.beginSave(documentRevisionToken);
        // The plan crash recovery stores as drafts, and replays as the same pending changes.
        const dirty = this.store.pendingChanges().map((change) => change.entity);
        // Only an objectless note restores its recovery graph.
        const pageLocal = dirty.every(
            (entity) =>
                entity.deleted ||
                Boolean(entity.identity.pdfRef) ||
                (entity.kind === 'note' ? !entity.recoveryData : entity.kind !== 'placed-image' || 'kind' in entity.image),
        );
        return {
            frontier,
            plan: buildSerializationPlan(frontier, dirty, this.store.list({ includeDeleted: true })),
            affectedPageIndices: pageLocal
                ? [...new Set(dirty.map((entity) => entity.pageIndex))].sort((left, right) => left - right)
                : null,
        };
    }

    acknowledgeSave(
        session: IAnnotationSaveSession,
        currentDocumentRevisionToken: TDocumentRevisionToken | null = session.frontier.documentRevisionToken,
        identityBindings: readonly IPdfNativeAnnotationIdentityBinding[] = [],
        preserveSavedBaseline = false,
    ) {
        this.store.markPersisted(session.frontier, identityBindings, currentDocumentRevisionToken, preserveSavedBaseline);
    }

    /** Reports whether this authority still owned the failed save's frontier. */
    rollbackSave(session: IAnnotationSaveSession) {
        return this.store.rollbackToSaveFrontier(session.frontier);
    }

    assertSaveCurrent(
        session: IAnnotationSaveSession,
        currentDocumentRevisionToken: TDocumentRevisionToken | null = session.frontier.documentRevisionToken,
    ) {
        this.store.assertSaveFrontierCurrent(session.frontier, currentDocumentRevisionToken);
    }
}
