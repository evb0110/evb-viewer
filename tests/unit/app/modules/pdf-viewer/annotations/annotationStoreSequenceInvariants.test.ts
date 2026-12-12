import { describe, expect, it } from 'vitest';
import { AnnotationStore } from '@app/modules/pdf-viewer/annotations/domain/annotationStore';
import { asAnnotationId, type INoteEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { requirePageIndex } from '@contracts/pageNumbers';

function note(id: string): INoteEntity {
    return {
        identity: { id: asAnnotationId(id) },
        pageIndex: requirePageIndex(0),
        revision: 0,
        persistedRevision: -1,
        deleted: false,
        createdAt: null,
        modifiedAt: null,
        author: null,
        kind: 'note',
        contents: id,
        color: '#ffff00',
        open: false,
        position: {
            left: 0.1,
            top: 0.2,
            width: 0.02,
            height: 0.02,
        },
    };
}

/** The annotations the pending Save plan changes against what the working bytes hold. */
function unwritten(store: AnnotationStore) {
    return store
        .pendingChanges()
        .filter((change) => change.changedFields.length > 0)
        .map((change) => change.entity.identity.id);
}

describe('AnnotationStore interleaved sequence invariants', () => {
    it('distinguishes current working bytes from the last published Save through undo and recovery', () => {
        const store = new AnnotationStore();
        store.replaceFromDocument([], []);
        expect(store.pendingChanges()).toEqual([]);
        const created = store.createNote(note('working-note'));
        expect(unwritten(store)).toEqual(['working-note']);
        store.markPersisted(store.beginSave(), [], null, true);
        expect(store.hasChangesSinceSavedBaseline()).toBe(true);
        expect(store.pendingChanges()).toEqual([]);
        store.updateNote(created.identity.id, { contents: 'edited after the write' });
        expect(unwritten(store)).toEqual(['working-note']);
        store.undo();
        // Back at what the working bytes hold, which the saved file does not.
        expect(store.hasChangesSinceSavedBaseline()).toBe(true);
        expect(unwritten(store)).toEqual([]);
        store.redo();
        expect(unwritten(store)).toEqual(['working-note']);
        store.undo();
        const recovered = new AnnotationStore();
        const persisted = store.get(created.identity.id)!;
        if (persisted.kind !== 'note') {
            throw new Error('Expected the saved note');
        }
        recovered.replaceFromDocument([persisted], []);
        recovered.import({ ...persisted, contents: 'recovered edit', revision: persisted.revision + 1 }, { preserveSavedBaseline: true });
        expect(unwritten(recovered)).toEqual(['working-note']);
        recovered.markPersisted(recovered.beginSave());
        expect(recovered.pendingChanges()).toEqual([]);
        expect(recovered.hasChangesSinceSavedBaseline()).toBe(false);
    });

    it("plans an edit undone to the saved file's state after a write put it in the working bytes", () => {
        const store = new AnnotationStore();
        store.replaceFromDocument([{ ...note('saved'), persistedRevision: 0 }], []);
        store.updateNote(asAnnotationId('saved'), { contents: 'written' });
        store.markPersisted(store.beginSave(), [], null, true);
        expect(store.pendingChanges()).toEqual([]);
        store.undo();

        // Its revision counts as saved, as the file holds it, yet the working bytes Save writes from do not.
        expect(store.dirtyEntities()).toEqual([]);
        expect(store.pendingChanges()).toEqual([
            { entity: expect.objectContaining({ contents: 'saved' }), changedFields: ['contents'], heldFields: { contents: 'written' } },
        ]);
    });

    it('treats a saved deletion as empty through undo-edit and undo-create', () => {
        const store = new AnnotationStore();
        const entity = store.createNote(note('saved'));
        store.updateNote(entity.identity.id, { contents: 'edited' });
        store.markPersisted(store.beginSave(), [
            {
                annotationId: entity.identity.id,
                pdfRef: '4R',
            },
        ]);
        store.delete(entity.identity.id);
        expect(store.hasChangesSinceSavedBaseline()).toBe(true);
        store.markPersisted(store.beginSave());
        store.replaceFromDocument([], []);

        store.undo();
        expect(store.hasChangesSinceSavedBaseline()).toBe(true);
        expect(store.get(entity.identity.id)?.identity.pdfRef).toBeUndefined();
        store.undo();
        store.undo();
        expect(store.list()).toEqual([]);
        expect(store.hasChangesSinceSavedBaseline()).toBe(false);
        store.redo();
        expect(store.hasChangesSinceSavedBaseline()).toBe(true);
        store.redo();
        store.redo();
        expect(store.hasChangesSinceSavedBaseline()).toBe(false);
    });
});
