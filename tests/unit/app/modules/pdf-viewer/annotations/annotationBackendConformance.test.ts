import { describe, expect, it } from 'vitest';
import { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { AnnotationStore } from '@app/modules/pdf-viewer/annotations/domain/annotationStore';
import { buildSerializationPlan } from '@app/modules/pdf-viewer/annotations/persistence/annotationSavePlan';
import { requirePageIndex } from '@contracts/pageNumbers';
import { assertAnnotationBackendSemanticConformance } from '@app/modules/pdf-viewer/annotations/persistence/annotationBackendConformance';

describe('annotation persistence backend conformance', () => {
    it('orders native annotation mutations and preserves note contents and geometry', () => {
        const store = new AnnotationStore();
        const noteId = asAnnotationId('annotation-note');
        const markupId = asAnnotationId('annotation-markup');
        store.createNote({
            kind: 'note',
            identity: {
                id: noteId,
                pdfRef: '12R0',
            },
            pageIndex: requirePageIndex(0),
            revision: 0,
            persistedRevision: -1,
            deleted: false,
            createdAt: null,
            modifiedAt: null,
            author: 'Test',
            contents: 'שלום — semantic note',
            position: {
                left: 0.1,
                top: 0.2,
                width: 0.02,
                height: 0.02,
            },
            color: '#ffcc00',
            open: false,
        });
        store.createTextMarkup({
            kind: 'text-markup',
            identity: {
                id: markupId,
                pdfRef: '13 0 R',
            },
            pageIndex: requirePageIndex(1),
            revision: 0,
            persistedRevision: -1,
            deleted: false,
            createdAt: null,
            modifiedAt: null,
            author: null,
            subtype: 'Squiggly',
            contents: 'overlap',
            quadPoints: [
                {
                    left: 0.3,
                    top: 0.4,
                    width: 0.2,
                    height: 0.03,
                },
            ],
            color: '#336699',
            opacity: 0.42,
        });
        store.delete(markupId);
        const frontier = store.beginSave();
        const plan = buildSerializationPlan(frontier, store.dirtyEntities());
        expect(plan.changedObjectRefs).toEqual(['12 0 R']);

        const mutations = assertAnnotationBackendSemanticConformance(plan);
        expect(mutations.map((mutation) => mutation.operation)).toEqual([
            'prepare-free-text-appearance',
            'delete-annotation',
            'write-free-text-contents',
            'bind-identities',
        ]);
        expect(mutations[2]?.fields).toMatchObject({
            contents: 'שלום — semantic note',
            position: {
                width: 0.02,
                height: 0.02,
            },
        });
    });
});
