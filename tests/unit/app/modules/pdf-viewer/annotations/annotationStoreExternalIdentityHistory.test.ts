import { describe, expect, it } from 'vitest';
import { AnnotationStore } from '@app/modules/pdf-viewer/annotations/domain/annotationStore';
import { ExternalIdentityConflictError } from '@app/modules/pdf-viewer/annotations/domain/externalIdentityIndex';
import { buildSerializationPlan } from '@app/modules/pdf-viewer/annotations/persistence/annotationSavePlan';
import {
    asAnnotationId,
    type INoteEntity,
    type ITextMarkupEntity,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { requirePageIndex } from '@contracts/pageNumbers';
import { requireEpochMs } from '@contracts/timestamps';

const rect = {
    left: 0.1,
    top: 0.2,
    width: 0.3,
    height: 0.04,
};

function identity(id: string, pdfRef?: string) {
    return pdfRef === undefined
        ? { id: asAnnotationId(id) }
        : {
              id: asAnnotationId(id),
              pdfRef,
          };
}

function note(id: string, pdfRef?: string, overrides: Partial<INoteEntity> = {}): INoteEntity {
    return {
        kind: 'note',
        identity: identity(id, pdfRef),
        pageIndex: requirePageIndex(0),
        revision: 0,
        persistedRevision: -1,
        deleted: false,
        createdAt: requireEpochMs(1),
        modifiedAt: requireEpochMs(1),
        author: null,
        contents: '',
        position: rect,
        color: '#ffff00',
        open: false,
        ...overrides,
    };
}

function textMarkup(id: string, pdfRef: string, overrides: Partial<ITextMarkupEntity> = {}): ITextMarkupEntity {
    return {
        kind: 'text-markup',
        identity: identity(id, pdfRef),
        pageIndex: requirePageIndex(0),
        revision: 0,
        persistedRevision: -1,
        deleted: false,
        createdAt: requireEpochMs(1),
        modifiedAt: requireEpochMs(1),
        author: null,
        subtype: 'Highlight',
        contents: '',
        quadPoints: [rect],
        color: '#ffff00',
        opacity: 1,
        ...overrides,
    };
}

function persist(store: AnnotationStore, id: string, pdfRef: string) {
    store.markPersisted(store.beginSave(), [
        {
            annotationId: asAnnotationId(id),
            pdfRef,
        },
    ]);
}

describe('AnnotationStore external identity history', () => {
    it('releases a created PDF identity on undo and restores it on redo', () => {
        const store = new AnnotationStore();
        const entity = note('original-note', '1R');

        store.createNote(entity);
        expect(store.resolveExternal({ pdfRef: '1R' })).toBe(entity.identity.id);

        expect(store.undo()).toBe(true);
        expect(store.resolveExternal({ pdfRef: '1R' })).toBeNull();

        expect(store.redo()).toBe(true);
        expect(store.resolveExternal({ pdfRef: '1R' })).toBe(entity.identity.id);
    });

    it('rolls back a canonical undo that throws after mutating and keeps it retryable', () => {
        const store = new AnnotationStore();
        const entity = note('retryable-note', '2R');
        const replayFailure = new Error('projection listener failed');
        store.createNote(entity);
        let failNextEmission = false;
        store.subscribe(() => {
            if (!failNextEmission) {
                return;
            }
            failNextEmission = false;
            throw replayFailure;
        });

        failNextEmission = true;
        let received: unknown;
        try {
            store.undo();
        } catch (error) {
            received = error;
        }

        expect(received).toBe(replayFailure);
        expect(store.get(entity.identity.id)).toEqual(entity);
        expect(store.resolveExternal({ pdfRef: '2R' })).toBe(entity.identity.id);
        expect(store.canUndo).toBe(true);
        expect(store.canRedo).toBe(false);

        expect(store.undo()).toBe(true);
        expect(store.get(entity.identity.id)).toMatchObject({ deleted: true });
        expect(store.resolveExternal({ pdfRef: '2R' })).toBeNull();
        expect(store.canRedo).toBe(true);
    });

    it('merges connected same-color highlights into one persisted identity with one undo step', () => {
        const store = new AnnotationStore();
        const firstQuad = {
            left: 0.1,
            top: 0.2,
            width: 0.35,
            height: 0.04,
        };
        const secondQuad = {
            left: 0.4,
            top: 0.2,
            width: 0.35,
            height: 0.04,
        };
        const first = store.createTextMarkup(
            textMarkup('first-highlight', '6R', {
                contents: 'authored note',
                quadPoints: [firstQuad],
                selectedText: 'first text',
            }),
        );
        const second = store.createTextMarkup(
            textMarkup('second-highlight', '7R', {
                quadPoints: [secondQuad],
                selectedText: 'second text',
            }),
        );
        store.markPersisted(store.beginSave(), [
            {
                annotationId: first.identity.id,
                pdfRef: '6R',
            },
            {
                annotationId: second.identity.id,
                pdfRef: '7R',
            },
        ]);
        const created: ITextMarkupEntity = textMarkup('new-highlight', 'editor-ref', {
            identity: { id: asAnnotationId('new-highlight') },
            persistedRevision: -1,
            color: 'rgb(255, 255, 0)',
            opacity: 0.65,
            quadPoints: [
                {
                    left: 0.05,
                    top: 0.2,
                    width: 0.8,
                    height: 0.04,
                },
            ],
            selectedText: 'new text',
        });

        const projection = store.applyTextMarkupSelection(created, []);

        expect(projection.created.identity.id).toBe(first.identity.id);
        expect(store.list()).toHaveLength(1);
        expect(store.get(first.identity.id)).toMatchObject({
            identity: {
                id: first.identity.id,
                pdfRef: '6R',
            },
            contents: 'authored note',
            color: 'rgb(255, 255, 0)',
            opacity: 0.65,
            selectedText: 'new text',
            quadPoints: [
                {
                    left: 0.05,
                    top: 0.2,
                    width: 0.8,
                    height: 0.04,
                },
            ],
        });
        expect(store.get(second.identity.id)).toMatchObject({
            deleted: true,
            identity: { pdfRef: '7R' },
        });
        expect(store.get(created.identity.id)).toBeNull();
        expect(store.dirtyEntities().map((entity) => [entity.identity.id, entity.deleted])).toEqual([
            [first.identity.id, false],
            [second.identity.id, true],
        ]);
        const mergePlan = buildSerializationPlan(store.beginSave(), store.dirtyEntities(), store.list({ includeDeleted: true }));
        expect(mergePlan.steps).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    annotationId: first.identity.id,
                    operation: 'write-text-markup',
                }),
                expect.objectContaining({
                    annotationId: second.identity.id,
                    operation: 'delete-annotation',
                    fields: expect.objectContaining({ identity: expect.objectContaining({ pdfRef: '7R' }) }),
                }),
            ]),
        );

        expect(store.undo()).toBe(true);
        expect(store.list()).toHaveLength(2);
        expect(store.get(first.identity.id)).toMatchObject({
            contents: 'authored note',
            quadPoints: [firstQuad],
            opacity: 1,
        });
        expect(store.get(second.identity.id)).toMatchObject({
            deleted: false,
            quadPoints: [secondQuad],
        });
        expect(store.get(created.identity.id)).toBeNull();

        expect(store.redo()).toBe(true);
        expect(store.list()).toHaveLength(1);
        expect(store.get(first.identity.id)).toMatchObject({
            contents: 'authored note',
            opacity: 0.65,
        });
        expect(store.get(second.identity.id)?.deleted).toBe(true);

        store.applyTextMarkupSelection(
            textMarkup('repeat-highlight', 'repeat-editor', {
                identity: { id: asAnnotationId('repeat-highlight') },
                color: '#ffff00',
                opacity: 0.65,
                quadPoints: [
                    {
                        left: 0.05,
                        top: 0.2,
                        width: 0.8,
                        height: 0.04,
                    },
                ],
                selectedText: 'new text',
            }),
            [],
        );
        // An identical gesture does not add a no-op history entry. The next
        // undo still removes the original merge in one step.
        expect(store.undo()).toBe(true);
        expect(store.get(first.identity.id)).toMatchObject({
            quadPoints: [firstQuad],
            opacity: 1,
        });
        expect(store.get(second.identity.id)).toMatchObject({ deleted: false });
    });

    it('merges rounded PDF geometry without producing empty save quads', () => {
        const store = new AnnotationStore();
        const saved = textMarkup('saved-rounded', '40R', {
            persistedRevision: 0,
            quadPoints: [
                {
                    left: 0.285818,
                    top: 0.115957,
                    width: 0.07613403,
                    height: 0.124703,
                },
                {
                    left: 0.285818,
                    top: 0.269771,
                    width: 0.07613403,
                    height: 0.042403,
                },
            ],
        });
        store.replaceFromDocument([saved], []);
        const created = textMarkup('expanded-rounded', '', {
            identity: identity('expanded-rounded'),
            quadPoints: [
                {
                    left: 0.092398,
                    top: 0.115957,
                    width: 0.269554,
                    height: 0.124703,
                },
                {
                    left: 0.092398,
                    top: 0.269771,
                    width: 0.269554,
                    height: 0.042403,
                },
            ],
        });
        const merged = store.applyTextMarkupSelection(created, []).created;
        expect(merged.identity.id).toBe(saved.identity.id);
        expect(merged.quadPoints.every((quad) => quad.width > 0 && quad.height > 0)).toBe(true);
        expect(merged.quadPoints.reduce((area, quad) => area + quad.width * quad.height, 0)).toBeCloseTo(
            0.269554 * (0.124703 + 0.042403),
            8,
        );
    });

    it('keeps saved-baseline semantics independent from live identity bindings', () => {
        const store = new AnnotationStore();
        const entity = note('saved-note');
        store.createNote(entity);
        persist(store, 'saved-note', '6R');
        expect(store.hasChangesSinceSavedBaseline()).toBe(false);

        store.delete(entity.identity.id);
        expect(store.resolveExternal({ pdfRef: '6R' })).toBeNull();
        expect(store.hasChangesSinceSavedBaseline()).toBe(true);

        store.markPersisted(store.beginSave());
        expect(store.hasChangesSinceSavedBaseline()).toBe(false);

        expect(store.undo()).toBe(true);
        // A saved delete retires its PDF object. Undo restores a dirty local
        // entity without resurrecting a ref that the next save may reuse.
        expect(store.resolveExternal({ pdfRef: '6R' })).toBeNull();
        expect(store.hasChangesSinceSavedBaseline()).toBe(true);
    });

    it('tracks live state when a document replacement tombstones and restores an entity', () => {
        const store = new AnnotationStore();
        const entity = note('imported-note', '7R', {
            revision: 7,
            persistedRevision: 7,
        });
        store.replaceFromDocument([entity], []);
        expect(store.resolveExternal({ pdfRef: '7R' })).toBe(entity.identity.id);

        store.replaceFromDocument(
            [
                note('imported-note', '7R', {
                    revision: 8,
                    persistedRevision: 8,
                    deleted: true,
                }),
            ],
            [],
        );
        expect(store.resolveExternal({ pdfRef: '7R' })).toBeNull();

        store.replaceFromDocument(
            [
                note('imported-note', '7R', {
                    revision: 9,
                    persistedRevision: 9,
                }),
            ],
            [],
        );
        expect(store.resolveExternal({ pdfRef: '7R' })).toBe(entity.identity.id);
    });

    it('does not resurrect a deleted binding while forgetting another entity', () => {
        const store = new AnnotationStore();
        const deleted = note('deleted-note', '8R');
        const forgotten = note('forgotten-note', '9R');
        store.createNote(deleted);
        store.delete(deleted.identity.id);
        store.createNote(forgotten);

        store.forget(new Set([forgotten.identity.id]));

        expect(store.resolveExternal({ pdfRef: '8R' })).toBeNull();
        expect(store.resolveExternal({ pdfRef: '9R' })).toBeNull();
    });

    it('prunes history that could recreate a hard-forgotten entity', () => {
        const store = new AnnotationStore();
        const entity = note('forgotten-created-note', '10R');
        store.createNote(entity);
        store.forget(new Set([entity.identity.id]));

        expect(store.get(entity.identity.id)).toBeNull();
        expect(store.resolveExternal({ pdfRef: '10R' })).toBeNull();
        expect(store.canUndo).toBe(false);
        expect(store.canRedo).toBe(false);
        expect(store.undo()).toBe(false);
        expect(store.redo()).toBe(false);
    });

    it.each([false, true])(
        'keeps an unsaved deletion when a page move renames its object in the re-read (saved baseline kept: %s)',
        (preserveSavedBaseline) => {
            const store = new AnnotationStore();
            store.replaceFromDocument([note('first-read-id', '15 0 R', { pageIndex: requirePageIndex(1) })], []);
            store.delete(asAnnotationId('first-read-id'));
            store.remapPages({ previousPageCount: 2, pages: [{ fromPageNumber: 2 }, { fromPageNumber: 1 }] });
            // The re-read bytes still hold the object; the parser names an annotation without /NM by its new page.
            store.replaceFromDocument([note('moved-read-id', '15 0 R')], [], undefined, [], [], preserveSavedBaseline);

            expect(store.list()).toEqual([]);
            expect(store.dirtyEntities()).toEqual([
                expect.objectContaining({
                    identity: identity('first-read-id', '15 0 R'),
                    pageIndex: 0,
                    deleted: true,
                }),
            ]);
        },
    );

    it('atomically swaps materialized refs while acknowledging a save', () => {
        const store = new AnnotationStore();
        const first = note('first-note');
        const second = note('second-note');
        store.createNote(first);
        store.createNote(second);

        store.markPersisted(store.beginSave(), [
            {
                annotationId: first.identity.id,
                pdfRef: '16R',
            },
            {
                annotationId: second.identity.id,
                pdfRef: '17R',
            },
        ]);
        const frontier = store.beginSave();

        store.markPersisted(frontier, [
            {
                annotationId: first.identity.id,
                pdfRef: '17R',
            },
            {
                annotationId: second.identity.id,
                pdfRef: '16R',
            },
        ]);

        expect(store.get(first.identity.id)).toMatchObject({
            identity: { pdfRef: '17R' },
            persistedRevision: 0,
        });
        expect(store.get(second.identity.id)).toMatchObject({
            identity: { pdfRef: '16R' },
            persistedRevision: 0,
        });
        expect(store.resolveExternal({ pdfRef: '17R' })).toBe(first.identity.id);
        expect(store.resolveExternal({ pdfRef: '16R' })).toBe(second.identity.id);
    });

    it('rejects a conflicting redo before changing the live entity or its binding', () => {
        const store = new AnnotationStore();
        const original = note('original-note', '18R');
        const competing = note('competing-note', '18R');
        store.createNote(original);
        store.undo();
        store.replaceFromDocument([competing], []);

        expect(() => store.redo()).toThrow(ExternalIdentityConflictError);
        expect(store.get(original.identity.id)).toMatchObject({ deleted: true });
        expect(store.resolveExternal({ pdfRef: '18R' })).toBe(competing.identity.id);
        expect(store.canRedo).toBe(true);

        store.forget(new Set([competing.identity.id]));
        expect(store.redo()).toBe(true);
        expect(store.resolveExternal({ pdfRef: '18R' })).toBe(original.identity.id);
    });

    it('gives a deletion the working bytes hold no object that reuses its number', () => {
        const store = new AnnotationStore();
        store.replaceFromDocument([note('deleted-note', '15 0 R')], []);
        store.delete(asAnnotationId('deleted-note'));
        store.replaceFromDocument([], [], undefined, [], [], true);
        store.replaceFromDocument([note('new-object', '15 0 R')], [], undefined, [], [], true);

        expect(store.list().map((entity) => entity.identity.id)).toEqual(['new-object']);
        expect(store.get(asAnnotationId('deleted-note'))).toMatchObject({ deleted: true });
    });

    it('keeps distant and differently colored highlights separate', () => {
        const store = new AnnotationStore();
        const existing = store.createTextMarkup(textMarkup('separate-existing', '8R'));
        const distant = textMarkup('separate-distant', 'distant-editor', {
            identity: { id: asAnnotationId('separate-distant') },
            quadPoints: [
                {
                    left: 0.8,
                    top: 0.2,
                    width: 0.1,
                    height: 0.04,
                },
            ],
        });
        const differentColor = textMarkup('separate-color', 'color-editor', {
            identity: { id: asAnnotationId('separate-color') },
            color: '#00ff00',
            quadPoints: [
                {
                    left: 0.1,
                    top: 0.2,
                    width: 0.1,
                    height: 0.04,
                },
            ],
        });

        const distantProjection = store.applyTextMarkupSelection(distant, []);
        const differentColorProjection = store.applyTextMarkupSelection(differentColor, []);

        expect(distantProjection.created.identity.id).toBe(distant.identity.id);
        expect(differentColorProjection.created.identity.id).toBe(differentColor.identity.id);
        expect(store.list().map((entity) => entity.identity.id)).toEqual([
            existing.identity.id,
            distant.identity.id,
            differentColor.identity.id,
        ]);
    });

    it('keeps a newer reply-bearing highlight as parent when merging across highlights and restores both on undo', () => {
        const store = new AnnotationStore();
        const older = textMarkup('older-highlight', '6 0 R', {
            createdAt: requireEpochMs(10),
            persistedRevision: 0,
            contents: 'First',
            quadPoints: [{ left: 0.1, top: 0.2, width: 0.2, height: 0.04 }],
        });
        const newerWithReply = textMarkup('newer-with-reply', '7 0 R', {
            createdAt: requireEpochMs(20),
            persistedRevision: 0,
            contents: 'Second',
            quadPoints: [{ left: 0.4, top: 0.2, width: 0.2, height: 0.04 }],
            replies: [
                {
                    objectNumber: 8,
                    generationNumber: 0,
                    contents: 'Short answer',
                    author: 'Reviewer',
                    createdAt: requireEpochMs(30),
                    modifiedAt: requireEpochMs(30),
                },
            ],
        });
        store.replaceFromDocument([older, newerWithReply], [], undefined, [], [], false, requireDocumentRevisionToken('rev-1'));

        const across = textMarkup('across-highlight', 'editor', {
            identity: { id: asAnnotationId('across-highlight') },
            persistedRevision: -1,
            quadPoints: [{ left: 0.1, top: 0.2, width: 0.5, height: 0.04 }],
        });
        const projection = store.applyTextMarkupSelection(across, []);

        expect(projection.created.identity.id).toBe(newerWithReply.identity.id);
        expect(store.list()).toHaveLength(1);
        expect(store.get(newerWithReply.identity.id)).toMatchObject({
            identity: { id: newerWithReply.identity.id, pdfRef: '7 0 R' },
            contents: 'Second\n\nFirst',
            quadPoints: [{ left: 0.1, top: 0.2, width: 0.5, height: 0.04 }],
            replies: [expect.objectContaining({ contents: 'Short answer' })],
        });
        expect(store.get(older.identity.id)).toMatchObject({ deleted: true });

        expect(store.undo()).toBe(true);
        expect(store.list().map((entity) => entity.identity.id)).toEqual([older.identity.id, newerWithReply.identity.id]);
        expect(store.get(newerWithReply.identity.id)).toMatchObject({
            contents: 'Second',
            quadPoints: [{ left: 0.4, top: 0.2, width: 0.2, height: 0.04 }],
            replies: [expect.objectContaining({ contents: 'Short answer' })],
        });
    });

    it('leaves originals alone and marks only the uncovered area when multiple highlights have replies or delete is protected', () => {
        const makeReply = (objectNumber: number, contents: string) => [
            {
                objectNumber,
                generationNumber: 0,
                contents,
                author: 'Reviewer',
                createdAt: requireEpochMs(30),
                modifiedAt: requireEpochMs(30),
            },
        ];
        const store = new AnnotationStore();
        const first = textMarkup('thread-a', '6 0 R', {
            persistedRevision: 0,
            contents: 'First',
            quadPoints: [{ left: 0.1, top: 0.2, width: 0.2, height: 0.04 }],
            replies: makeReply(8, 'Reply A'),
        });
        const second = textMarkup('thread-b', '7 0 R', {
            persistedRevision: 0,
            contents: 'Second',
            quadPoints: [{ left: 0.4, top: 0.2, width: 0.2, height: 0.04 }],
            replies: makeReply(9, 'Reply B'),
        });
        store.replaceFromDocument([first, second], [], undefined, [], [], false, requireDocumentRevisionToken('rev-1'));

        const across = textMarkup('across-two-threads', 'editor', {
            identity: { id: asAnnotationId('across-two-threads') },
            persistedRevision: -1,
            quadPoints: [{ left: 0.1, top: 0.2, width: 0.5, height: 0.04 }],
        });
        const projection = store.applyTextMarkupSelection(across, []);

        expect(projection.created.identity.id).toBe(across.identity.id);
        expect(projection.created.quadPoints).toEqual([{ left: 0.3, top: 0.2, width: 0.1, height: 0.04 }]);
        expect(store.list().map((entity) => entity.identity.id)).toEqual([first.identity.id, second.identity.id, across.identity.id]);
        expect(store.get(first.identity.id)?.deleted).toBe(false);
        expect(store.get(second.identity.id)?.deleted).toBe(false);

        // Fully covered selection across protected threads creates nothing and pushes no undo step.
        const covered = textMarkup('covered-only', 'editor', {
            identity: { id: asAnnotationId('covered-only') },
            persistedRevision: -1,
            quadPoints: [{ left: 0.12, top: 0.2, width: 0.45, height: 0.04 }],
        });
        const coveredProjection = store.applyTextMarkupSelection(covered, []);
        expect(coveredProjection.created.identity.id).toBe(first.identity.id);
        expect(store.get(covered.identity.id)).toBeNull();

        expect(store.undo()).toBe(true);
        expect(store.list().map((entity) => entity.identity.id)).toEqual([first.identity.id, second.identity.id]);

        // Partial document read protects persisted highlights from deletion in case unread pages hold replies.
        const partialStore = new AnnotationStore();
        const persisted = textMarkup('partial-hl', '10 0 R', {
            persistedRevision: 0,
            quadPoints: [{ left: 0.1, top: 0.2, width: 0.2, height: 0.04 }],
        });
        partialStore.replaceFromDocument([persisted], [], [0], [], [], false, requireDocumentRevisionToken('rev-partial'));
        const partialAcross = textMarkup('partial-new', 'editor', {
            identity: { id: asAnnotationId('partial-new') },
            persistedRevision: -1,
            quadPoints: [{ left: 0.1, top: 0.2, width: 0.3, height: 0.04 }],
        });
        const partialProjection = partialStore.applyTextMarkupSelection(partialAcross, []);
        expect(partialProjection.created.identity.id).toBe(partialAcross.identity.id);
        expect(partialProjection.created.quadPoints).toEqual([{ left: 0.3, top: 0.2, width: 0.1, height: 0.04 }]);
        expect(partialStore.get(persisted.identity.id)?.deleted).toBe(false);
    });
});
