import { describe, expect, it } from 'vitest';
import { asAnnotationId, type INoteEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { requirePageIndex } from '@contracts/pageNumbers';
import { AnnotationStore } from '@app/modules/pdf-viewer/annotations/domain/annotationStore';

function persistedNote(id: string, contents = id): INoteEntity {
    return {
        kind: 'note',
        identity: {
            id: asAnnotationId(id),
            pdfRef: `${id}-ref`,
        },
        pageIndex: requirePageIndex(0),
        revision: 0,
        persistedRevision: 0,
        deleted: false,
        createdAt: null,
        modifiedAt: null,
        author: null,
        contents,
        position: {
            left: 0.1,
            top: 0.2,
            width: 0.1,
            height: 0.1,
        },
        color: '#ffff00',
        open: false,
    };
}

describe('AnnotationStore bulk imports', () => {
    it('keeps a dirty store dirty when persisted entities arrive in bulk', () => {
        const store = new AnnotationStore();
        const savedId = asAnnotationId('saved');
        store.import(persistedNote(savedId));
        store.createNote({
            ...persistedNote('draft'),
            identity: { id: asAnnotationId('draft') },
            persistedRevision: -1,
        });

        store.importMany(() => {
            store.import(persistedNote('new-persisted'));
        });

        expect(store.hasChangesSinceSavedBaseline()).toBe(true);
        expect(store.get(savedId)).toEqual(expect.objectContaining({ persistedRevision: 0 }));
    });

    it('disables the fast path after a generic authored mutation', () => {
        const store = new AnnotationStore();
        const entity = persistedNote('mutated');
        store.import(entity);

        store.importMany(() => {
            store.setNoteText(entity.identity.id, 'edited');
            store.import(persistedNote('arrived-after-edit'));
        });

        expect(store.hasChangesSinceSavedBaseline()).toBe(true);
    });
});
